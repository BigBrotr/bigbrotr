//! The SQL users and their grants (docs/spec/code.md#roles, docs/spec/security.md), and the user step of `migrate`
//! (docs/spec/deploy.md#secrets).

use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

use bigbrotr_core::permit::Pool;
use bigbrotr_store::Store;
use bigbrotr_store::disk::{self, DiskFreeMin};
use bigbrotr_store::governor::{Governor, Limits};
use bigbrotr_store::metrics::StoreMetrics;
use bigbrotr_store::migrations::users::{USERS, set_users};
use bigbrotr_store::ops::{OpsCmd, OpsReport};
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::transfer::Received;
use tokio::sync::{mpsc, watch};

/// The engines of `compose.yaml`, as `tools/gate` sets them in `BB_TEST_CLICKHOUSE` and `BB_TEST_POSTGRES`.
const CLICKHOUSE: &str = "http://bigbrotr:bigbrotr@127.0.0.1:18123";
const POSTGRES: &str = "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres";

/// One row for each table of the tests: a few columns; the others take the default of their type.
const ROWS: [(&str, &str); 10] = [
    ("events", "(kind) VALUES (1)"),
    ("sightings", "(created_at, kind) VALUES (1796774400, 1)"),
    ("sessions", "(id) VALUES (1)"),
    ("samples", "(relay, asked_at) VALUES (1, now64(3))"),
    (
        "checks",
        "(type, host, relay, at, status) VALUES ('open', 1, 1, now64(3), 'ok')",
    ),
    (
        "relay_state_log",
        "(relay, at, to_state) VALUES (1, now64(3), 'active')",
    ),
    ("rounds", "(round, started) VALUES (1, now64(3))"),
    (
        "relay_latest",
        "(host, relay, type, at) VALUES (1, 1, 'open', now64(3))",
    ),
    ("relays", "(id, url) VALUES (1, 'wss://relay.example')"),
    ("hosts", "(id, name) VALUES (1, 'relay.example')"),
];

/// `None` when `user` inserted the row of `table` and reads it back, else the error of the insert. Both users read
/// the whole database (docs/spec/code.md#roles).
async fn insert(db: &TempDb, user: &str, table: &str) -> Option<String> {
    let row = ROWS.iter().find(|(t, _)| *t == table).unwrap().1;
    match db
        .clickhouse_as(user)
        .query(&format!("INSERT INTO {table} {row}"))
        .execute()
        .await
    {
        Ok(()) => {
            let rows: u64 = db
                .clickhouse_as(user)
                .query(&format!("SELECT count() FROM {table}"))
                .fetch_one()
                .await
                .unwrap();
            assert_eq!(rows, 1, "{user} into {table}");
            None
        }
        Err(e) => Some(e.to_string()),
    }
}

/// Asserts that `user` may insert into each table of `allowed` and that the engine refuses each table of `denied`
/// with `ACCESS_DENIED`.
async fn grants(user: &str, denied: &[&str], allowed: &[&str]) {
    let db = TempDb::new().await;
    for table in denied {
        let error = insert(&db, user, table).await;
        assert!(
            error
                .as_deref()
                .is_some_and(|e| e.contains("ACCESS_DENIED")),
            "{user} into {table}: {error:?}"
        );
    }
    for table in allowed {
        assert_eq!(insert(&db, user, table).await, None, "{user} into {table}");
    }
}

// Property: the user census inserts only into its own tables and the copies, never into the record of collect.
// Source of truth: the grants of docs/spec/code.md#roles ("census has INSERT only on its own tables and the relays,
// hosts and relay_state_log copies, never on events, sightings, sessions") and docs/spec/data.md#samples (collect
// writes samples). The engine answers, on the migrated users.
#[tokio::test]
async fn census_cannot_insert_events() {
    grants(
        "census",
        &["events", "sightings", "sessions", "samples"],
        &[
            "checks",
            "relay_state_log",
            "rounds",
            "relay_latest",
            "relays",
            "hosts",
        ],
    )
    .await;
}

// Property: collect writes its checks rows and never relay state. Source of truth: docs/spec/code.md#roles ("collect
// has INSERT on checks and never on relay_state_log").
#[tokio::test]
async fn collect_never_writes_relay_state() {
    grants("collect", &["relay_state_log"], &["checks"]).await;
}

/// A folder of its own for the secret files of one test.
fn secrets(db: &TempDb) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("secrets_{}", db.name()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The error of `SELECT 1` as `user` with `password`, or `None` when it logs in.
async fn login(db: &TempDb, user: &str, password: &str) -> Option<String> {
    db.clickhouse_as(user)
        .with_password(password)
        .query("SELECT 1")
        .execute()
        .await
        .err()
        .map(|e| e.to_string())
}

// Property: the user step creates a missing user, sets its password from the file ch_<user> at every run, so a new
// file replaces the old password; a missing file changes no user, exits 2 and names the file. Source of truth:
// docs/spec/deploy.md#secrets (the user step) and the logins that the engine accepts or refuses. Users are global on
// the shared engine (docs/spec/code.md#isolation), so the new password goes to a user of this test's own name: a
// change of the password of census would refuse the logins of every other test at that moment.
#[tokio::test]
async fn user_step_sets_passwords() {
    let db = TempDb::new().await;
    let dir = secrets(&db);

    // Every file but ch_census: the step stops before any change, so collect keeps the password of the engine URL.
    std::fs::write(
        dir.join("ch_collect"),
        format!("{}\n", db.clickhouse_password()),
    )
    .unwrap();
    let error = set_users(db.store(), &dir, &USERS).await.unwrap_err();
    assert_eq!(error.exit_code(), 2);
    assert_eq!(
        error.to_string(),
        format!("secret file {}: missing", dir.join("ch_census").display())
    );
    assert_eq!(login(&db, "collect", db.clickhouse_password()).await, None);

    let user = format!("census_{}", db.name());
    let file = dir.join(format!("ch_{user}"));
    std::fs::write(&file, "first-password\n").unwrap();
    set_users(db.store(), &dir, &[&user]).await.unwrap();
    assert_eq!(login(&db, &user, "first-password").await, None);

    std::fs::write(&file, "second-password\n").unwrap();
    set_users(db.store(), &dir, &[&user]).await.unwrap();
    let old = login(&db, &user, "first-password").await;
    let new = login(&db, &user, "second-password").await;
    db.clickhouse()
        .query(&format!("DROP USER `{user}`"))
        .execute()
        .await
        .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(
        old.as_deref()
            .is_some_and(|e| e.contains("AUTHENTICATION_FAILED")),
        "{old:?}"
    );
    assert_eq!(new, None);
}

/// A store of the test pair as `user`, with the password of the engine URL, as a role connects with its own URL.
async fn store_as(db: &TempDb, user: &str) -> Store {
    let ch = std::env::var("BB_TEST_CLICKHOUSE").unwrap_or_else(|_| CLICKHOUSE.to_owned());
    let pg = std::env::var("BB_TEST_POSTGRES").unwrap_or_else(|_| POSTGRES.to_owned());
    let (scheme, rest) = ch.split_once("://").unwrap();
    let host = rest.split_once('@').unwrap().1.trim_end_matches('/');
    let password = db.clickhouse_password();
    let pg_base = pg.rsplit_once('/').unwrap().0;
    Store::connect(
        &format!("{scheme}://{user}:{password}@{host}/{}", db.name()),
        &format!("{pg_base}/{}", db.name()),
    )
    .await
    .unwrap()
}

// Property: doctor as the user collect, which runs it in the collect container, reads the disk volume and exits 0
// on a migrated database. Source of truth: system.disks as the admin user gives the size of the disk of the record
// and derived policies, which does not change while the test runs; before the grants of 0004_disk_reads.sql the
// engine refused the read with ACCESS_DENIED (issue #1180).
#[tokio::test]
async fn collect_runs_doctor() {
    let db = TempDb::new().await;
    let collect = store_as(&db, "collect").await;

    let report = OpsCmd::Doctor.run(&collect).await.unwrap();
    assert_eq!(report.exit_code(), 0);
    let OpsReport::Doctor(doc) = report else {
        panic!("not a doctor document")
    };
    assert!(doc.disk.free_bytes > 0);

    let total: u64 = db
        .clickhouse()
        .query(
            "SELECT argMin(total_space, free_space) FROM system.disks WHERE name IN \
             (SELECT arrayJoin(disks) FROM system.storage_policies WHERE policy_name IN ('record', 'derived'))",
        )
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(disk::volume(&collect).await.unwrap().total, total);
}

// Property: a governor tick as the user collect, which runs the governor in the collect container, reads every signal
// and writes its row on a migrated database. Source of truth: the number of insert blocks into a table with merges
// stopped (one part each), and system.disks as the admin user, equal within 1 GB as other tests write beside this one.
// The first tick writes no row when a read fails, so a row with P, M and L known proves that every read passed; before
// the grants of 0005_governor_reads.sql the engine refused system.parts, system.metrics and system.events with
// ACCESS_DENIED (issue #1185).
#[tokio::test]
async fn collect_runs_governor() {
    const GB: u64 = 1_000_000_000;
    const BLOCKS: u16 = 20;
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    for sql in [
        "CREATE TABLE flood (x UInt64) ENGINE = MergeTree ORDER BY x PARTITION BY tuple()"
            .to_owned(),
        "SYSTEM STOP MERGES flood".to_owned(),
        format!(
            "INSERT INTO flood SELECT number FROM numbers({BLOCKS}) SETTINGS max_block_size = 1, \
             max_insert_block_size = 1, min_insert_block_size_rows = 1, min_insert_block_size_bytes = 0"
        ),
    ] {
        ch.query(&sql).execute().await.unwrap();
    }
    let collect = store_as(&db, "collect").await;
    let pool = Pool::new(GB, GB, GB);
    let (_ended, ended_rx) = mpsc::channel(1);
    let (_running, running_rx) = watch::channel(None);
    let (epoch_tx, _epoch) = watch::channel(Duration::ZERO);
    let mut g = Governor::new(
        pool.credit(),
        Limits {
            max: GB,
            disk_free_min: DiskFreeMin::Bytes(0),
            transfer_per_month: 0,
        },
        Received::default(),
        ended_rx,
        running_rx,
        epoch_tx,
        StoreMetrics::default(),
    );
    let at = UNIX_EPOCH + Duration::from_secs(1_000);

    g.tick(&collect, at).await.unwrap();

    let r = row::read(db.postgres())
        .await
        .unwrap()
        .expect("no governor row");
    assert_eq!(r.at, at);
    assert_eq!(r.p, Some(f32::from(BLOCKS)));
    assert!(r.m.is_some() && r.l == Some(0.0), "{:?} {:?}", r.m, r.l);
    let free: u64 = ch
        .query(
            "SELECT min(free_space) FROM system.disks WHERE name IN \
             (SELECT arrayJoin(disks) FROM system.storage_policies WHERE policy_name IN ('record', 'derived'))",
        )
        .fetch_one()
        .await
        .unwrap();
    assert!(
        u64::try_from(r.disk_free).unwrap().abs_diff(free) < GB,
        "{} against {free}",
        r.disk_free
    );
}
