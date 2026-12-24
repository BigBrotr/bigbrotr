//! The SQL users and their grants (docs/spec/code.md#roles, docs/spec/security.md), and the user step of `migrate`
//! (docs/spec/deploy.md#secrets).

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::permit::Pool;
use bigbrotr_replay::cases::Cases;
use bigbrotr_store::Store;
use bigbrotr_store::disk::{self, DiskFreeMin};
use bigbrotr_store::governor::{ChainTimes, Governor, Limits};
use bigbrotr_store::metrics::StoreMetrics;
use bigbrotr_store::migrations::users::{USERS, UserError, set_users};
use bigbrotr_store::ops::{OpsCmd, OpsReport};
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::pg::rows::part_snapshot::{self, Part};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::transfer::Received;
use tokio::sync::watch;

use crate::statistics::{BESIDE_QUESTIONS, QUESTIONS, REACH, STATISTICS, V08, V010, WORKING};

/// The engines of `compose.yaml`, as `tools/gate` sets them in `BB_TEST_CLICKHOUSE` and `BB_TEST_POSTGRES`.
const CLICKHOUSE: &str = "http://bigbrotr:bigbrotr@127.0.0.1:18123";
const POSTGRES: &str = "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres";

/// One row for each table of the tests: a few columns; the others take the default of their type.
const ROWS: [(&str, &str); 16] = [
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
    (
        "transitions",
        "(created_at, relay, at, state, session) VALUES (1796774400, 1, now64(3), 'gone', 1)",
    ),
    ("docs", "(body, first_at) VALUES ('{}', now64(3))"),
    ("certs", "(der, not_after) VALUES ('x', now())"),
    (
        "ip_info",
        "(ip, edition, country) VALUES (toIPv6('192.0.2.1'), 'test', 'XX')",
    ),
    (
        "alias_tests",
        "(url, reference, at, verdict) VALUES ('wss://relay.example/x', 1, now64(3), 'alias')",
    ),
    (
        "relay_health_day",
        "(relay, day, rounds, answered) VALUES (1, today(), 1, 1)",
    ),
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

// Property: the user census inserts only into its own tables and the copies, never into the record of collect nor into
// relay_health_day, which maintain writes. Source of truth: the grants of docs/spec/code.md#roles ("census has INSERT
// only on its own tables and the relays, hosts and relay_state_log copies, never on events, sightings, sessions"),
// docs/spec/data.md#samples and #transitions (collect writes both), and docs/spec/data.md#census-derived. The engine
// answers, on the migrated users.
#[tokio::test]
async fn census_cannot_insert_events() {
    grants(
        "census",
        &[
            "events",
            "sightings",
            "sessions",
            "samples",
            "transitions",
            "relay_health_day",
        ],
        &[
            "checks",
            "relay_state_log",
            "rounds",
            "relay_latest",
            "relays",
            "hosts",
            "docs",
            "certs",
            "ip_info",
            "alias_tests",
        ],
    )
    .await;
}

// Property: collect writes its checks rows and the transitions, and never relay state. Source of truth:
// docs/spec/code.md#roles ("collect has INSERT on checks and never on relay_state_log"; it writes transitions).
#[tokio::test]
async fn collect_never_writes_relay_state() {
    grants("collect", &["relay_state_log"], &["checks", "transitions"]).await;
}

// Property: collect writes by_arrival and retention, and both rows read back; census and the reader are refused both,
// and every statistics table, the working tables and imports too, and no row lands. Source of truth:
// docs/spec/code.md#roles and docs/spec/security.md ("census INSERT only on its tables; reader SELECT only"), and the
// count that the test makes itself as the user of the engine URL.
#[tokio::test]
async fn v04_grants() {
    const EPOCH_ROW: &str = "INSERT INTO by_arrival VALUES (12, unhex('0102030405060708'), 1, 1700000000, unhex('0a0b0c0d'))";
    const HORIZON_ROW: &str =
        "INSERT INTO retention VALUES (7, now64(3), 9, 'anon', 1700000000, 1710000000, 3)";
    let db = TempDb::new().await;
    let rows = |table: &'static str| {
        db.clickhouse()
            .query(&format!("SELECT count() FROM {table}"))
            .fetch_one::<u64>()
    };
    let refused = |e: Option<clickhouse::error::Error>, what: String| {
        let e = e.map(|e| e.to_string());
        assert!(
            e.as_deref().is_some_and(|e| e.contains("ACCESS_DENIED")),
            "{what}: {e:?}"
        );
    };
    for user in ["census".to_owned(), db.reader().await] {
        let ch = db.clickhouse_as(&user);
        for row in [EPOCH_ROW, HORIZON_ROW] {
            refused(
                ch.query(row).execute().await.err(),
                format!("{user}: {row}"),
            );
        }
        // The engine checks the grant before it reads: the source needs no row.
        for table in STATISTICS
            .into_iter()
            .chain(WORKING)
            .chain(V08)
            .chain(V010)
            .chain(["imports"])
        {
            let sql = format!("INSERT INTO {table} SELECT * FROM {table}");
            refused(
                ch.query(&sql).execute().await.err(),
                format!("{user}: {sql}"),
            );
        }
    }
    assert_eq!(rows("by_arrival").await.unwrap(), 0);
    assert_eq!(rows("retention").await.unwrap(), 0);

    let collect = db.clickhouse_as("collect");
    for row in [EPOCH_ROW, HORIZON_ROW] {
        collect.query(row).execute().await.unwrap();
    }
    assert_eq!(rows("by_arrival").await.unwrap(), 1);
    assert_eq!(rows("retention").await.unwrap(), 1);
}

// Property: collect, census and the reader are refused an insert into each table of the questions and into
// relay_reach, and no row lands;
// the reader reads every one, a row that the user of the engine URL wrote included. Source of truth:
// docs/spec/security.md (least privilege: maintain, the user of the engine URL, is the one writer of the derived tables
// and of headline_log) and docs/spec/code.md#roles, and the counts that the test makes itself.
#[tokio::test]
async fn v04_question_grants() {
    const SHOWN: &str = "INSERT INTO headline_log VALUES ('2026-12-21', 'events_total', '1970-01-01', 7, 0, 0, 0, now64(3))";
    const SEEN: &str = "INSERT INTO seen_day VALUES (20808, '2026-12-01', 3, 90, 5)";
    let db = TempDb::new().await;
    let reader = db.reader().await;
    let tables = || QUESTIONS.into_iter().chain(BESIDE_QUESTIONS).chain([REACH]);
    let count = async |ch: &clickhouse::Client, table: &str| -> u64 {
        ch.query(&format!("SELECT count() FROM {table}"))
            .fetch_one()
            .await
            .unwrap()
    };
    let kinds = count(db.clickhouse(), "kinds").await;
    assert!(kinds > 0);
    for user in ["collect", "census", &reader] {
        let ch = db.clickhouse_as(user);
        // The engine checks the grant before it reads: the source of a copy needs no row.
        let copies = tables().map(|t| format!("INSERT INTO {t} SELECT * FROM {t}"));
        for sql in [SHOWN.to_owned(), SEEN.to_owned()]
            .into_iter()
            .chain(copies)
        {
            let error = ch.query(&sql).execute().await.err().map(|e| e.to_string());
            assert!(
                error
                    .as_deref()
                    .is_some_and(|e| e.contains("ACCESS_DENIED")),
                "{user}: {sql}: {error:?}"
            );
        }
    }
    for table in tables() {
        let rows = if table == "kinds" { kinds } else { 0 };
        assert_eq!(count(db.clickhouse(), table).await, rows, "{table}");
    }

    for sql in [SHOWN, SEEN] {
        db.clickhouse().query(sql).execute().await.unwrap();
    }
    let ch = db.clickhouse_as(&reader);
    for table in tables() {
        let rows = match table {
            "kinds" => kinds,
            "headline_log" | "seen_day" => 1,
            _ => 0,
        };
        assert_eq!(count(&ch, table).await, rows, "{table}");
    }
}

/// `table: <role> <privilege>` of each grant on a table of the schema `public` to a role that does not own the
/// table, `PUBLIC` included.
async fn pg_grants(db: &TempDb) -> Vec<String> {
    db.postgres()
        .query(
            "SELECT format('%s: %s %s', c.relname, coalesce(r.rolname::text, 'PUBLIC'), x.privilege_type) \
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace, aclexplode(c.relacl) x \
             LEFT JOIN pg_roles r ON r.oid = x.grantee \
             WHERE n.nspname = 'public' AND x.grantee <> c.relowner ORDER BY 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

// Property: the coordination tables are read and written by the one PostgreSQL role only: each table of the schema is
// owned by the role of the engine URL and grants nothing to another role or to PUBLIC, and the ClickHouse users
// collect, census and reader can neither read nor write a PostgreSQL table through the engine. Source of truth:
// docs/spec/code.md#isolation ("PostgreSQL has one role, bigbrotr"; a migration creates no PostgreSQL role) and the
// catalog and the access check of each engine. A planted grant to PUBLIC is found.
#[tokio::test]
async fn coordination_tables_only_bigbrotr() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let owners: Vec<String> = pg
        .query(
            "SELECT DISTINCT pg_get_userbyid(c.relowner)::text FROM pg_class c \
             JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'public'",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    let me: String = pg
        .query_one("SELECT current_user::text", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(owners, [me]);
    assert_eq!(pg_grants(&db).await, Vec::<String>::new());

    pg.batch_execute("GRANT SELECT ON candidate TO PUBLIC")
        .await
        .unwrap();
    assert_eq!(pg_grants(&db).await, ["candidate: PUBLIC SELECT"]);
    pg.batch_execute("REVOKE SELECT ON candidate FROM PUBLIC")
        .await
        .unwrap();

    // The engine checks the grant before it connects: the address and the password are never used.
    let source = format!(
        "postgresql('postgres:5432', '{}', 'candidate', 'bigbrotr', 'unused')",
        db.name()
    );
    // The reader of the test has the grants of reader and query slots of its own (`TempDb::reader`, #1928).
    for user in ["collect".to_owned(), "census".to_owned(), db.reader().await] {
        for sql in [
            format!("SELECT count() FROM {source}"),
            format!("INSERT INTO FUNCTION {source} (url) VALUES ('wss://relay.example')"),
        ] {
            let error = db
                .clickhouse_as(&user)
                .query(&sql)
                .execute()
                .await
                .err()
                .map(|e| e.to_string());
            assert!(
                error
                    .as_deref()
                    .is_some_and(|e| e.contains("ACCESS_DENIED")),
                "{user}: {sql}: {error:?}"
            );
        }
    }
}

/// A folder of its own for the secret files of one test.
fn secrets(db: &TempDb) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("secrets_{}", db.name()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Writes `bytes` as the secret file `name` of `dir` with `mode`. A file of this uid with mode 0600 or 0400 keeps the
/// file rules of docs/spec/security.md#secrets.
fn secret_file(dir: &Path, name: &str, bytes: &[u8], mode: u32) -> PathBuf {
    let file = dir.join(name);
    std::fs::write(&file, bytes).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
    file
}

/// The error of `SELECT 1` as the user of that very name, which the user step sets, with `password`, or `None` when it
/// logs in.
async fn login(db: &TempDb, user: &str, password: &str) -> Option<String> {
    db.clickhouse()
        .clone()
        .with_user(user)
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
    secret_file(
        &dir,
        "ch_collect",
        format!("{}\n", db.clickhouse_password()).as_bytes(),
        0o600,
    );
    let error = set_users(db.store(), &dir, &USERS, None).await.unwrap_err();
    assert_eq!(error.exit_code(), 2);
    assert_eq!(
        error.to_string(),
        format!("secret file {}: missing", dir.join("ch_census").display())
    );
    assert_eq!(login(&db, "collect", db.clickhouse_password()).await, None);

    let user = format!("census_{}", db.name());
    let name = format!("ch_{user}");
    secret_file(&dir, &name, b"first-password\n", 0o600);
    set_users(db.store(), &dir, &[&user], None).await.unwrap();
    assert_eq!(login(&db, &user, "first-password").await, None);

    secret_file(&dir, &name, b"second-password\n", 0o600);
    set_users(db.store(), &dir, &[&user], None).await.unwrap();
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

/// How many of `users` the engine knows.
async fn known(db: &TempDb, users: &[&str]) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM system.users WHERE has(?, name)")
        .bind(users)
        .fetch_one()
        .await
        .unwrap()
}

/// Asserts that the user step over `users` stops at `file` with `rule`, exit 2, before any change: the engine knows
/// none of `users`. The text names the path and the rule, never a byte of the file.
async fn refused_at(db: &TempDb, dir: &Path, users: &[&str], file: &Path, rule: &str) {
    let error = set_users(db.store(), dir, users, None).await.unwrap_err();
    assert!(matches!(error, UserError::Secret { .. }), "{error:?}");
    assert_eq!(error.exit_code(), 2);
    let text = error.to_string();
    assert!(
        text.starts_with(&format!("secret file {}: {rule}", file.display())),
        "{text}"
    );
    assert!(!text.contains("s3cret"), "{text}");
    assert_eq!(known(db, users).await, 0, "{rule}: a user changed");
}

// Property: the user step reads each ch_<user> under the file rules (key_file_rules for the engine secrets): a file
// that is group-readable (0640), a FIFO (hostile: never opened, so the step never blocks; with no writer, an open
// would never return), a file of 4097 bytes, or no file stops the step with exit 2 and `secret file <path>: <rule>`
// before any change, so the user of the valid file beside it is not created either; the same file with mode 0600 sets
// the password. Source of truth: docs/spec/security.md#secrets ("File rules"), system.users and the logins that the
// engine accepts. The users have this test's own names: users are global on the shared engine.
#[tokio::test]
async fn key_file_rules() {
    let db = TempDb::new().await;
    let dir = secrets(&db);
    let (good, census) = (
        format!("collect_{}", db.name()),
        format!("census_{}", db.name()),
    );
    let users = [good.as_str(), census.as_str()];
    secret_file(&dir, &format!("ch_{good}"), b"good-password\n", 0o600);
    let name = format!("ch_{census}");
    let file = dir.join(&name);

    refused_at(&db, &dir, &users, &file, "missing").await;
    secret_file(&dir, &name, b"s3cret-marker\n", 0o640);
    refused_at(&db, &dir, &users, &file, "mode 0640: ").await;
    std::fs::remove_file(&file).unwrap();
    assert!(
        Command::new("mkfifo")
            .arg(&file)
            .status()
            .unwrap()
            .success()
    );
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    refused_at(&db, &dir, &users, &file, "a FIFO, not a regular file").await;
    std::fs::remove_file(&file).unwrap();
    let mut large = b"s3cret-marker".to_vec();
    large.resize(4097, b'x');
    secret_file(&dir, &name, &large, 0o600);
    refused_at(&db, &dir, &users, &file, "more than 4096 bytes").await;

    secret_file(&dir, &name, b"s3cret-marker\n", 0o640);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    set_users(db.store(), &dir, &users, None).await.unwrap();
    let logins = [
        login(&db, &good, "good-password").await,
        login(&db, &census, "s3cret-marker").await,
    ];
    for user in users {
        db.clickhouse()
            .query(&format!("DROP USER `{user}`"))
            .execute()
            .await
            .unwrap();
    }
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(logins, [None, None]);
}

/// A store of the test pair as `TempDb::user(user)`, with the password of the engine URL, as a role connects with its
/// own URL.
async fn store_as(db: &TempDb, user: &str) -> Store {
    let ch = std::env::var("BB_TEST_CLICKHOUSE").unwrap_or_else(|_| CLICKHOUSE.to_owned());
    let pg = std::env::var("BB_TEST_POSTGRES").unwrap_or_else(|_| POSTGRES.to_owned());
    let (scheme, rest) = ch.split_once("://").unwrap();
    let host = rest.split_once('@').unwrap().1.trim_end_matches('/');
    let password = db.clickhouse_password();
    let pg_base = pg.rsplit_once('/').unwrap().0;
    Store::connect(
        &format!(
            "{scheme}://{}:{password}@{host}/{}",
            db.user(user),
            db.name()
        ),
        &format!("{pg_base}/{}", db.name()),
    )
    .await
    .unwrap()
}

// Property: doctor as the user collect, which runs it in the collect container, reads the disk volume and the active
// parts of the record, with and without `--full`, and exits 0 on a migrated database with a record row and the part
// snapshot of it; a snapshot row that no active part holds is found by the same reads. Source of truth: system.disks as
// the admin user gives the size of the disk of the record and derived policies, which does not change while the test
// runs, and system.parts as the admin user the range of the part; without the grants on the system tables the engine
// refuses the reads with ACCESS_DENIED (issue #1180).
#[tokio::test]
async fn collect_runs_doctor() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    ch.query("INSERT INTO config_log (at, config_hash, provenance, levels) VALUES (1, repeat('a', 32), 'all', '{}')")
        .execute()
        .await
        .unwrap();
    let (partition, block): (String, i64) = ch
        .query(
            "SELECT partition_id, min_block_number FROM system.parts \
             WHERE database = currentDatabase() AND table = 'config_log' AND active",
        )
        .fetch_one()
        .await
        .unwrap();
    let part = |block: i64| Part {
        tbl: "config_log".to_owned(),
        partition: partition.clone(),
        min_block: block,
        max_block: block,
        rows: 1,
    };
    let collect = store_as(&db, "collect").await;
    let total: u64 = ch
        .query(
            "SELECT argMin(total_space, free_space) FROM system.disks WHERE name IN \
             (SELECT arrayJoin(disks) FROM system.storage_policies WHERE policy_name IN ('record', 'derived'))",
        )
        .fetch_one()
        .await
        .unwrap();
    for (full, parts, uncovered) in [
        (false, vec![part(block)], 0),
        (true, vec![part(block)], 0),
        (true, vec![part(block), part(block + 1)], 1),
    ] {
        part_snapshot::replace(db.postgres(), SystemTime::now(), &parts)
            .await
            .unwrap();
        let report = OpsCmd::Doctor {
            full,
            strict: false,
            report: false,
            probe: false,
            facts: Default::default(),
        }
        .run(&collect)
        .await
        .unwrap();
        assert_eq!(report.exit_code() == 0, uncovered == 0, "{report:?}");
        let OpsReport::Doctor(doc) = report else {
            panic!("not a doctor document")
        };
        assert!(doc.disk.free_bytes > 0);
        assert_eq!(doc.parts.unwrap().uncovered, uncovered);
        assert_eq!(doc.detached_parts, Some(0));
    }
    assert_eq!(disk::volume(&collect).await.unwrap().total, total);
}

// Property: a governor tick as the user collect, which runs the governor in the collect container, reads every signal
// and writes its row on a migrated database. Source of truth: the number of insert blocks into a table with merges
// stopped (one part each), and the disk `default` in system.disks as the admin user (`TempDb::between_free_reads`).
// A first tick writes no row when a read fails, so a row with P, M and L known proves that every read passed, also
// the bytes of the record in `stages.store`, equal to the sum of the active parts of the `record` tables by SQL as the
// admin user; without its grants the engine refuses system.parts, system.metrics and system.events with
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
        "INSERT INTO config_log (at, config_hash, provenance, levels) VALUES (1, repeat('a', 32), 'all', '{}')"
            .to_owned(),
    ] {
        ch.query(&sql).execute().await.unwrap();
    }
    // No merge from here on, so the active parts of the tick are those read by SQL after it.
    let tables: Vec<String> = ch
        .query("SELECT name FROM system.tables WHERE database = currentDatabase() AND engine LIKE '%MergeTree'")
        .fetch_all()
        .await
        .unwrap();
    for table in tables {
        ch.query(&format!("SYSTEM STOP MERGES `{table}`"))
            .execute()
            .await
            .unwrap();
    }
    let collect = store_as(&db, "collect").await;
    let pool = Pool::new(GB, GB, GB);
    let (_ended, ended_rx) = watch::channel(ChainTimes::default());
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
        watch::channel(serde_json::Value::Null).1,
        StoreMetrics::default(),
    );
    let at = UNIX_EPOCH + Duration::from_secs(1_000);

    let r = db
        .between_free_reads(async || {
            g.tick(&collect, at).await.unwrap();
            let r = row::read(db.postgres())
                .await
                .unwrap()
                .expect("no governor row");
            (u64::try_from(r.disk_free).unwrap(), r)
        })
        .await;
    assert_eq!(r.at, at);
    assert_eq!(r.p, Some(f32::from(BLOCKS)));
    assert!(r.m.is_some() && r.l == Some(0.0), "{:?} {:?}", r.m, r.l);
    // The bytes of the tables, read as collect, are those of the active parts of every table as the admin user reads
    // them, `flood` of the default policy included.
    let bytes: u64 = ch
        .query(
            "SELECT sum(bytes_on_disk) FROM system.parts WHERE database = currentDatabase() AND active",
        )
        .fetch_one()
        .await
        .unwrap();
    assert!(bytes > 0);
    assert_eq!(r.stages["store"]["tables_bytes"], bytes);
}

// Property: collect, which runs doctor in the collect container, reads the parts of its database that were set aside,
// and census and reader, which no migration grants a system table, get the engine's ACCESS_DENIED. Source of truth:
// a part of `checks` detached by the admin user, and system.detached_parts as the admin user; without the grant the
// engine refuses the read as collect too (code 497, issue #1529).
#[tokio::test]
async fn collect_reads_detached_parts() {
    const COUNT: &str =
        "SELECT count() FROM system.detached_parts WHERE database = currentDatabase()";
    let db = TempDb::new().await;
    assert_eq!(insert(&db, "collect", "checks").await, None);
    let ch = db.clickhouse();
    let part: String = ch
        .query("SELECT name FROM system.parts WHERE database = currentDatabase() AND table = 'checks' AND active")
        .fetch_one()
        .await
        .unwrap();
    ch.query(&format!("ALTER TABLE checks DETACH PART '{part}'"))
        .execute()
        .await
        .unwrap();
    let admin: u64 = ch.query(COUNT).fetch_one().await.unwrap();
    assert_eq!(admin, 1);

    let collect: u64 = db
        .clickhouse_as("collect")
        .query(COUNT)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(collect, admin);

    for user in ["census".to_owned(), db.reader().await] {
        let e = db
            .clickhouse_as(&user)
            .query(COUNT)
            .fetch_one::<u64>()
            .await
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("ACCESS_DENIED") && e.contains("system.detached_parts"),
            "{user}: {e}"
        );
    }
}

/// The count of the insert refusals for free disk that the engine kept, as the governor reads it.
const NOT_ENOUGH_SPACE: &str =
    "SELECT sumIf(value, name = 'NOT_ENOUGH_SPACE' AND remote = 0) FROM system.errors";

// Property: collect reads the count of each error code in system.errors, and of that table only the columns name, value
// and remote; no other user reads it (#1946, #1936). Hostile: `SELECT *`, `last_error_message` and `query_id` as
// collect, which can hold the text or the id of a query of another user. Race: the GRANT of the file runs again while
// collect reads, as the user step of an installation runs it at each start. Restricted: census and the
// reader of the test (the grants of reader) get code 497. Sources of truth: an insert that the engine refuses with
// code 243 (NOT_ENOUGH_SPACE) under `min_free_disk_bytes_to_perform_insert` above the free disk, which the count of
// collect follows; the count of the admin user after it; system.grants as the admin user, of every user but those of
// other tests.
#[tokio::test]
async fn collect_reads_error_counts() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    let collect = db.clickhouse_as("collect");
    let before: u64 = collect.query(NOT_ENOUGH_SPACE).fetch_one().await.unwrap();
    ch.query(
        "CREATE TABLE full_disk (x UInt8) ENGINE = MergeTree ORDER BY x \
         SETTINGS min_free_disk_bytes_to_perform_insert = 1000000000000000000",
    )
    .execute()
    .await
    .unwrap();
    for _ in 0..3 {
        let e = ch
            .query("INSERT INTO full_disk VALUES (1)")
            .execute()
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("NOT_ENOUGH_SPACE"), "{e}");
    }
    let after: u64 = collect.query(NOT_ENOUGH_SPACE).fetch_one().await.unwrap();
    assert!(after >= before + 3, "{before} then {after}");
    let admin: u64 = ch.query(NOT_ENOUGH_SPACE).fetch_one().await.unwrap();
    assert!(admin >= after, "admin {admin}, collect {after}");

    let grant =
        bigbrotr_store::migrations::statements(bigbrotr_store::migrations::CLICKHOUSE[0].sql)
            .into_iter()
            .find(|s| s.contains(" ON system.errors TO collect"))
            .unwrap()
            .replace(" TO collect", &format!(" TO {}", db.user("collect")));
    let again = async {
        for _ in 0..20 {
            ch.query_raw(&grant).execute().await.unwrap();
        }
    };
    let reads = async {
        for _ in 0..20 {
            let n: u64 = collect.query(NOT_ENOUGH_SPACE).fetch_one().await.unwrap();
            assert!(n >= after);
        }
    };
    tokio::join!(again, reads);

    let refused = |user: String, sql: &'static str| {
        let db = &db;
        async move {
            let e = db
                .clickhouse_as(&user)
                .query(sql)
                .execute()
                .await
                .err()
                .map(|e| e.to_string());
            assert!(
                e.as_deref()
                    .is_some_and(|e| e.contains("Code: 497") && e.contains("system.errors")),
                "{user}: {sql}: {e:?}"
            );
        }
    };
    for sql in [
        "SELECT * FROM system.errors",
        "SELECT last_error_message FROM system.errors",
        "SELECT query_id FROM system.errors",
        "SELECT last_error_trace FROM system.errors",
        "SELECT last_error_format_string FROM system.errors",
    ] {
        refused("collect".to_owned(), sql).await;
    }
    for user in ["census".to_owned(), db.reader().await] {
        refused(user, "SELECT name, value FROM system.errors").await;
    }
    let granted: Vec<(String, String)> = ch
        .query(
            "SELECT ifNull(user_name, '') AS user, ifNull(column, '') FROM system.grants \
             WHERE database = 'system' AND table = 'errors' AND (startsWith(user, ?) OR NOT startsWith(user, 't_')) \
             ORDER BY user, column",
        )
        .bind(db.name())
        .fetch_all()
        .await
        .unwrap();
    let want: Vec<(String, String)> = ["collect".to_owned(), db.user("collect")]
        .iter()
        .flat_map(|user| ["name", "remote", "value"].map(|c| (user.clone(), c.to_owned())))
        .collect();
    assert_eq!(granted, want);
}

/// A ClickHouse server of its own: a container of the image of compose.yaml, with the storage policies of its
/// `clickhouse-storage` config and the health check of its service, on a free port of 127.0.0.1. SQL users, settings
/// profiles and workloads are global to a server, so a test that breaks the users or writes the reader limits of a
/// machine needs a server of its own (docs/spec/code.md#own-engine). The container and its data volume go when the
/// test ends.
struct OwnClickHouse {
    name: String,
    image: String,
    /// The shell command of the health check of the service, which Compose runs as `sh -c` in the container.
    probe: String,
    storage: PathBuf,
}

impl OwnClickHouse {
    fn start() -> OwnClickHouse {
        let compose = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../compose.yaml"),
        )
        .unwrap();
        // The lines of the service, up to the next service.
        let service: Vec<&str> = compose
            .split("\n  clickhouse:\n")
            .nth(1)
            .unwrap()
            .lines()
            .take_while(|l| l.is_empty() || l.starts_with("    "))
            .collect();
        let image = service
            .iter()
            .find_map(|l| l.trim().strip_prefix("image:"))
            .unwrap()
            .trim()
            .to_owned();
        // `CMD-SHELL` runs the string with `sh -c`; YAML reads `\"` as `"`, and Compose reads `$$` as `$`.
        let probe = service
            .iter()
            .find_map(|l| l.trim().strip_prefix(r#"test: ["CMD-SHELL", ""#))
            .and_then(|l| l.strip_suffix(r#""]"#))
            .unwrap()
            .replace(r#"\""#, "\"")
            .replace("$$", "$");
        let policies: Vec<&str> = compose
            .split("\n  clickhouse-storage:\n    content: |\n")
            .nth(1)
            .unwrap()
            .lines()
            .take_while(|l| l.starts_with("      "))
            .collect();
        // `t_<unix>_` first, as a test database (docs/spec/code.md#own-engine).
        let name = format!("{}_users", bigbrotr_store::testkit::fresh_name());
        let storage =
            PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}_storage.xml"));
        std::fs::write(&storage, policies.join("\n")).unwrap();
        let own = OwnClickHouse {
            name,
            image,
            probe,
            storage,
        };
        let mount = format!(
            "{}:/etc/clickhouse-server/config.d/storage.xml:ro",
            own.storage.display()
        );
        let env = |kv: &str| ["-e".to_owned(), kv.to_owned()];
        let mut args: Vec<String> = [
            "run",
            "-d",
            "--name",
            &own.name,
            "-p",
            "127.0.0.1::8123",
            "--memory",
            "2g",
        ]
        .map(str::to_owned)
        .to_vec();
        for kv in [
            "CLICKHOUSE_USER=bigbrotr",
            "CLICKHOUSE_PASSWORD=bigbrotr",
            "CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT=1",
            "CLICKHOUSE_DB=bigbrotr",
        ] {
            args.extend(env(kv));
        }
        args.extend(["-v".to_owned(), mount, own.image.clone()]);
        own.docker(&args.iter().map(String::as_str).collect::<Vec<_>>());
        own.ready();
        own
    }

    fn docker(&self, args: &[&str]) -> String {
        let out = Command::new("docker").args(args).output().unwrap();
        assert!(
            out.status.success(),
            "docker {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// The address of the server, `http://127.0.0.1:<port>`: the published port changes when the container starts
    /// again.
    fn url(&self) -> String {
        format!("http://{}", self.docker(&["port", &self.name, "8123/tcp"]))
    }

    /// Waits until the server answers on the address of the container, by the health check of the service. At each
    /// start (`CLICKHOUSE_DB`) the entrypoint first runs a server on 127.0.0.1 only, which a probe at `$HOSTNAME` does
    /// not reach. Each probe is a docker command that blocks, so the loop needs no pause; the deadline only ends a
    /// hang. A container that stopped fails at once, with its log.
    fn ready(&self) {
        let deadline = std::time::Instant::now() + Duration::from_secs(300);
        loop {
            let probe = Command::new("docker")
                .args(["exec", &self.name, "sh", "-c", &self.probe])
                .output()
                .unwrap();
            if probe.status.success() {
                return;
            }
            let state = self.docker(&[
                "inspect",
                "-f",
                "{{.State.Running}} {{.State.ExitCode}}",
                &self.name,
            ]);
            if !state.starts_with("true ") {
                let log = Command::new("docker")
                    .args(["logs", &self.name])
                    .output()
                    .unwrap();
                panic!(
                    "{} stopped (running, exit code: {state}): {}\nlog:\n{}{}",
                    self.name,
                    String::from_utf8_lossy(&probe.stderr).trim(),
                    String::from_utf8_lossy(&log.stdout),
                    String::from_utf8_lossy(&log.stderr)
                );
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{} not ready: {}",
                self.name,
                String::from_utf8_lossy(&probe.stderr).trim()
            );
        }
    }

    /// Runs `script` in a shell on the data volume of the stopped server, as root.
    fn on_data(&self, script: &str) {
        self.docker(&[
            "run",
            "--rm",
            "--volumes-from",
            &self.name,
            "--entrypoint",
            "sh",
            &self.image,
            "-c",
            script,
        ]);
    }

    /// Kills the server, as a power loss ends it with no clean stop, runs `damage` on its data and starts it again. The
    /// lists of its users, profiles and roles are written before: the server writes them up to a minute after a change,
    /// and one that is killed before makes them again at its start from the files that it can read. The user of an
    /// emptied file is then gone, where a server that has run for longer keeps it as broken (code 515).
    async fn lose_power(&self, damage: &str) {
        let written = admin(&self.url()).query("SYSTEM RELOAD USERS").execute();
        written.await.unwrap();
        self.docker(&["kill", &self.name]);
        self.on_data(damage);
        self.docker(&["start", &self.name]);
        self.ready();
    }
}

impl Drop for OwnClickHouse {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "-f", "-v", &self.name])
            .output();
        let _ = std::fs::remove_file(&self.storage);
    }
}

/// The names of the objects of one kind that SQL made on the server (`users`, `settings_profiles`), not those of its
/// configuration files.
async fn made_by_sql(ch: &clickhouse::Client, table: &str) -> Vec<String> {
    ch.query(&format!(
        "SELECT name FROM system.{table} WHERE storage = 'local_directory' ORDER BY name"
    ))
    .fetch_all()
    .await
    .unwrap_or_else(|e| panic!("system.{table}: {e}"))
}

/// What the schema file and the user step give the whole server, as the admin user reads it: each SQL user with its
/// profile list and its grants, each settings profile, the CPU resource and the workloads. The names come from the
/// system tables, so an object that an edit of the file adds is in the answer.
async fn access_state(ch: &clickhouse::Client) -> Vec<String> {
    let mut sqls = Vec::new();
    for user in made_by_sql(ch, "users").await {
        sqls.push(format!("SHOW CREATE USER `{user}`"));
        sqls.push(format!("SHOW GRANTS FOR `{user}`"));
    }
    for profile in made_by_sql(ch, "settings_profiles").await {
        sqls.push(format!("SHOW CREATE SETTINGS PROFILE `{profile}`"));
    }
    sqls.push(
        "SELECT concat(name, ' ', assumeNotNull(select_filter), ' ', toString(apply_to_list)) \
         FROM system.row_policies WHERE database = 'bigbrotr' ORDER BY name"
            .to_owned(),
    );
    for table in ["resources", "workloads"] {
        sqls.push(format!(
            "SELECT create_query FROM system.{table} ORDER BY name"
        ));
    }
    let mut out = Vec::new();
    for sql in sqls {
        let rows: Vec<String> = ch
            .query(&sql)
            .fetch_all()
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
        out.extend(rows);
    }
    out
}

/// The admin user of the server at `url`, as the entrypoint of the image makes it.
pub(crate) fn admin(url: &str) -> clickhouse::Client {
    clickhouse::Client::default()
        .with_url(url)
        .with_user("bigbrotr")
        .with_password("bigbrotr")
}

/// The error of `SELECT 1` as `user` with `password` on the server at `url`, or `None` when it logs in.
async fn login_at(url: &str, user: &str, password: &str) -> Option<String> {
    clickhouse::Client::default()
        .with_url(url)
        .with_user(user)
        .with_password(password)
        .query("SELECT 1")
        .execute()
        .await
        .err()
        .map(|e| e.to_string())
}

/// `migrate` and its user step, as `bigbrotr migrate` runs them at a start: the store of the admin user of the server
/// at `url`, its database `bigbrotr`.
async fn migrate_and_users(url: &str, db: &TempDb, dir: &Path) {
    let ch = url.replace("http://", "http://bigbrotr:bigbrotr@") + "/bigbrotr";
    let store = Store::connect(&ch, &db.postgres_url()).await.unwrap();
    bigbrotr_store::migrations::run(&store, &bigbrotr_store::migrations::Options::new())
        .await
        .unwrap();
    set_users(&store, dir, &USERS, None).await.unwrap();
}

/// Gives each object of the whole server another definition, as an earlier content of the schema file could have:
/// each settings profile one other setting, each resource the master thread alone, each workload another weight
/// under its parent, and each user that `state` shows with a profile list the list `default`.
async fn other_definitions(ch: &clickhouse::Client, state: &[String]) {
    let mut sqls = Vec::new();
    for profile in made_by_sql(ch, "settings_profiles").await {
        sqls.push(format!(
            "ALTER SETTINGS PROFILE `{profile}` SETTINGS max_result_rows = 1"
        ));
    }
    let resources: Vec<String> = ch
        .query("SELECT name FROM system.resources ORDER BY name")
        .fetch_all()
        .await
        .unwrap();
    for resource in resources {
        sqls.push(format!(
            "CREATE OR REPLACE RESOURCE `{resource}` (MASTER THREAD)"
        ));
    }
    let workloads: Vec<(String, String)> = ch
        .query("SELECT name, parent FROM system.workloads ORDER BY name")
        .fetch_all()
        .await
        .unwrap();
    for (name, parent) in workloads {
        let within = if parent.is_empty() {
            String::new()
        } else {
            format!(" IN `{parent}`")
        };
        sqls.push(format!(
            "CREATE OR REPLACE WORKLOAD `{name}`{within} SETTINGS weight = 3"
        ));
    }
    let policies: Vec<(String, String)> = ch
        .query("SELECT short_name, table FROM system.row_policies WHERE database = 'bigbrotr'")
        .fetch_all()
        .await
        .unwrap();
    for (policy, table) in policies {
        sqls.push(format!(
            "ALTER ROW POLICY `{policy}` ON bigbrotr.`{table}` USING 1"
        ));
    }
    for user in made_by_sql(ch, "users").await {
        let listed = state
            .iter()
            .any(|l| l.starts_with(&format!("CREATE USER {user} ")) && l.contains(" SETTINGS "));
        if listed {
            sqls.push(format!("ALTER USER `{user}` SETTINGS PROFILE 'default'"));
        }
    }
    for sql in sqls {
        ch.query(&sql)
            .execute()
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

// Property: a server that holds another definition of an object of the whole server holds the one of the schema file
// after `migrate`, by both ways that run the statements of the file: the user step of a start with nothing pending,
// and a new database on that server, as each test database on the shared engines
// (docs/spec/data.md#global-objects); a restore runs the same user step. So an edit of the file reaches a server that an earlier content of it made.
// Hostile: each settings profile set to one other setting, each resource and each workload replaced with another
// definition, each row policy opened to every row, the profile list of each user that has one set to `default`. Source of truth: the users, profiles, resource, workloads and
// grants that the file gave the new server, as the admin user read them before the change (`file`).
async fn other_definitions_take_the_file(url: &str, first: &TempDb, dir: &Path, file: &[String]) {
    let ch = admin(url);
    for kind in [
        "CREATE SETTINGS PROFILE ",
        "CREATE RESOURCE ",
        "CREATE WORKLOAD ",
        " SETTINGS PROFILE ",
        "restricted ON ",
        "closed ON ",
    ] {
        assert!(
            file.iter().any(|l| l.contains(kind)),
            "the file makes no {kind}: {file:?}"
        );
    }

    other_definitions(&ch, file).await;
    let changed = access_state(&ch).await;
    assert_eq!(changed.len(), file.len());
    let same: Vec<&String> = changed
        .iter()
        .zip(file)
        .filter(|(c, f)| {
            c == f
                && (f.contains(" PROFILE ")
                    || f.starts_with("CREATE RESOURCE ")
                    || f.starts_with("CREATE WORKLOAD ")
                    || f.starts_with("restricted ON ")
                    || f.starts_with("closed ON "))
        })
        .map(|(c, _)| c)
        .collect();
    assert!(same.is_empty(), "not changed: {same:?}");
    migrate_and_users(url, first, dir).await;
    assert_eq!(access_state(&ch).await, file, "after the user step");

    other_definitions(&ch, file).await;
    ch.query("CREATE DATABASE second").execute().await.unwrap();
    let second = TempDb::unmigrated().await;
    let store = Store::connect(
        &(url.replace("http://", "http://bigbrotr:bigbrotr@") + "/second"),
        &second.postgres_url(),
    )
    .await
    .unwrap();
    bigbrotr_store::migrations::migrate(&store, bigbrotr_store::migrations::Mode::Apply)
        .await
        .unwrap();
    // The grants on the second database come beside those of the first. A row policy belongs to its table, so those of
    // the first database stay as they are.
    let is_policy = |l: &String| l.starts_with("restricted ON ") || l.starts_with("closed ON ");
    let after = access_state(&ch).await;
    let after = after.into_iter().filter(|l| !l.contains(" ON second."));
    let (policies, after): (Vec<String>, Vec<String>) = after.partition(is_policy);
    let (of_file, file): (Vec<String>, Vec<String>) = file.iter().cloned().partition(is_policy);
    assert_eq!(after, file, "after the migrate of a second database");
    assert_eq!(policies.len(), of_file.len());
    assert!(
        policies.iter().all(|l| !of_file.contains(l)),
        "{policies:?}"
    );
}

// Property: after a power loss at any point of `migrate`, the next start leaves each user of `USERS` with its
// password, grants and profiles, with nothing to type, and a start with nothing to repair changes none of them
// (docs/spec/deploy.md#power-loss, #1969). Hostile, on the stopped server: the file of reader emptied (0 bytes), as
// ClickHouse 26.8 leaves a user that it rewrote with no fsync: every statement on reader then fails with code 515;
// census, collect's grants and the profile bb_reader_modes gone (by SQL before the kill, as a list or a file taken
// back to its state before them); the file of the workload reads_operator gone. Restricted: a new password of census
// and of reader_public in its file at the same start; the old one is refused after it. Sources of truth: the users,
// grants, profiles, resource and workloads as the admin user read them after the first start (`before`), and the logins
// that the engine accepts or refuses.
async fn user_step_repairs_after_a_power_loss(
    own: &OwnClickHouse,
    db: &TempDb,
    dir: &Path,
    before: &[String],
) {
    let url = own.url();
    migrate_and_users(&url, db, dir).await;
    assert_eq!(
        access_state(&admin(&url)).await,
        before,
        "a start with nothing to repair"
    );
    for user in USERS {
        assert_eq!(
            login_at(&url, user, &format!("{user}-1")).await,
            None,
            "{user}"
        );
    }

    for sql in [
        "DROP USER census",
        "REVOKE ALL ON *.* FROM collect",
        "DROP SETTINGS PROFILE bb_reader_modes",
    ] {
        admin(&url).query(sql).execute().await.unwrap();
    }
    own.lose_power(
        "cd /var/lib/clickhouse && : > \"$(grep -l '^ATTACH USER reader ' access/*.sql)\" \
         && rm workload/workload_reads_operator.sql",
    )
    .await;
    secret_file(dir, "ch_census", b"census-2\n", 0o600);
    secret_file(dir, "ch_reader_public", b"reader_public-2\n", 0o600);
    let url = own.url();
    let damaged = login_at(&url, "reader", "reader-1").await;
    assert!(
        damaged.as_ref().is_some_and(|e| e.contains("Code: 515.")),
        "the damage of reader: {damaged:?}"
    );
    migrate_and_users(&url, db, dir).await;
    assert_eq!(access_state(&admin(&url)).await, before);
    for (user, password) in [
        ("collect", "collect-1"),
        ("census", "census-2"),
        ("reader", "reader-1"),
        ("reader_public", "reader_public-2"),
    ] {
        assert_eq!(login_at(&url, user, password).await, None, "{user}");
    }
    for user in ["census", "reader_public"] {
        let old = login_at(&url, user, &format!("{user}-1")).await;
        assert!(
            old.as_ref()
                .is_some_and(|e| e.contains("AUTHENTICATION_FAILED")),
            "the old password of {user}: {old:?}"
        );
    }
}

// Property: the three cases below, each on the objects of the whole server (users, settings profiles, the CPU resource,
// the workloads), which every test of the shared server reads through. They share one server of their own
// (docs/spec/code.md#own-engine, case 1). Each leaves it as the first start made it but the power loss, which comes
// last: it changes a password.
#[tokio::test]
async fn earlier_objects_take_the_file() {
    let own = OwnClickHouse::start();
    let db = TempDb::unmigrated().await;
    let dir = secrets(&db);
    for user in USERS {
        secret_file(
            &dir,
            &format!("ch_{user}"),
            format!("{user}-1\n").as_bytes(),
            0o600,
        );
    }
    let url = own.url();
    migrate_and_users(&url, &db, &dir).await;
    let file = access_state(&admin(&url)).await;

    let mut cases = Cases::default();
    // Boxed: a future of this size is not held by value (clippy::large_futures).
    let other = other_definitions_take_the_file(&url, &db, &dir, &file);
    cases
        .wait("other_definitions_take_the_file", Box::pin(other))
        .await;
    for sql in [
        "DROP DATABASE IF EXISTS second SYNC",
        "REVOKE ALL ON second.* FROM collect, census, reader, reader_public",
    ] {
        admin(&url).query(sql).execute().await.unwrap();
    }
    let limits = crate::reader::limits_follow_the_machine(&url, &db, &dir);
    cases.wait("limits_follow_the_machine", limits).await;
    let loss = user_step_repairs_after_a_power_loss(&own, &db, &dir, &file);
    cases
        .wait("user_step_repairs_after_a_power_loss", loss)
        .await;
}
