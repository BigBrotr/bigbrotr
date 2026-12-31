//! The SQL users and their grants (docs/spec/code.md#roles, docs/spec/security.md).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::permit::Pool;
use bigbrotr_store::Store;
use bigbrotr_store::disk::{self, DiskFreeMin};
use bigbrotr_store::governor::{ChainTimes, Governor, Limits};
use bigbrotr_store::metrics::StoreMetrics;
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

/// Asserts that `user` may insert into each table of `allowed` and that the engine refuses each table of `denied`, and a
/// new user, with `ACCESS_DENIED`.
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
    let another = format!("CREATE USER {}", db.own("another"));
    let error = db.clickhouse_as(user).query(&another).execute().await;
    let error = error.unwrap_err().to_string();
    assert!(error.contains("ACCESS_DENIED"), "{user}: {error}");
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
    const HORIZON_ROW: &str = "INSERT INTO retention (relay, at, session, access, t_from, t_min, n) \
                               VALUES (7, now64(3), 9, 'anon', 1700000000, 1710000000, 3)";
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
// and of the logs of the closed days) and docs/spec/code.md#roles, and the counts that the test makes itself.
#[tokio::test]
async fn v04_question_grants() {
    const SHOWN: &str = "INSERT INTO headline_log VALUES ('2026-12-21', 'events_total', '1970-01-01', 7, 0, 0, 0, now64(3))";
    const SEEN: &str = "INSERT INTO seen_day VALUES (20808, '2026-12-01', 3, 90, 5)";
    let db = TempDb::new().await;
    let reader = db.reader().await;
    let tables = || {
        let of_core = ["arrival_spread", "counted"];
        let tables = QUESTIONS.into_iter().chain(BESIDE_QUESTIONS);
        tables.chain([REACH]).chain(of_core)
    };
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
    let mut g = Governor::new(
        pool.credit(),
        Limits {
            disk_free_min: DiskFreeMin::Bytes(0),
            transfer_per_month: 0,
        },
        Received::default(),
        ended_rx,
        running_rx,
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
// collect, which can hold the text or the id of a query of another user. Restricted: census and the
// reader of the test (the grants of reader) get code 497. Sources of truth: an insert that the engine refuses with
// code 243 (NOT_ENOUGH_SPACE) under `min_free_disk_bytes_to_perform_insert` above the free disk, which the count of
// collect follows; the count of the admin user after it; system.grants as the admin user, of every user of this
// test.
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
             WHERE database = 'system' AND table = 'errors' AND startsWith(user, ?) ORDER BY user, column",
        )
        .bind(db.own(""))
        .fetch_all()
        .await
        .unwrap();
    let want = ["name", "remote", "value"].map(|c| (db.user("collect"), c.to_owned()));
    assert_eq!(granted, want);
}
