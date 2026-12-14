//! The read-only user `reader`, its profile `bb_reader` and the CPU workloads (docs/spec/api.md#sql-limits,
//! docs/spec/flow.md#reader-limits, docs/spec/security.md).

use bigbrotr_store::testkit::TempDb;

use crate::fixture;

/// The error of `sql` as `reader` in `db`, or `None` when it runs.
async fn as_reader(db: &TempDb, sql: &str) -> Option<String> {
    db.clickhouse_as("reader")
        .query_raw(&fixture::views(db, sql))
        .execute()
        .await
        .err()
        .map(|e| e.to_string())
}

fn refused(error: Option<&str>, code: &str) -> bool {
    error.is_some_and(|e| e.contains(code))
}

// Property: reader changes nothing: INSERT, ALTER, DROP and CREATE fail in both its databases, and the record is
// unchanged after them; it reads the raw tables and the views of its database and no table of another database or of
// the access system. Source of truth: docs/spec/api.md#sql-limits (readonly = 2; SELECT on bigbrotr.* and bb.*; the
// READONLY error of its example) and the row count that the admin user reads before and after.
#[tokio::test]
async fn reader_cannot_write() {
    let db = TempDb::new().await;
    // a database that no migration granted to reader: every migrated test database grants it, as bigbrotr does
    let other = TempDb::unmigrated().await;
    other
        .clickhouse()
        .query("CREATE TABLE events (x UInt8) ENGINE = Memory")
        .execute()
        .await
        .unwrap();
    fixture::write(&db).await;
    let count = || async {
        db.clickhouse()
            .query("SELECT count() FROM events")
            .fetch_one::<u64>()
            .await
            .unwrap()
    };
    let before = count().await;
    for sql in [
        "INSERT INTO bigbrotr.relays (id, url) VALUES (99, 'wss://x.example')",
        "INSERT INTO bigbrotr.events (kind) VALUES (1)",
        "ALTER TABLE bigbrotr.events DELETE WHERE 1",
        "ALTER TABLE bigbrotr.events ADD COLUMN x UInt8",
        "DROP TABLE bigbrotr.events",
        "DROP VIEW bb.event",
        "TRUNCATE TABLE bigbrotr.sightings",
        "CREATE TABLE bigbrotr.x (a UInt8) ENGINE = Memory",
        "CREATE VIEW bb.x AS SELECT 1",
        "CREATE OR REPLACE VIEW bb.event AS SELECT 1 AS id",
        "SYSTEM RELOAD DICTIONARY bigbrotr.canon",
    ] {
        let e = as_reader(&db, sql).await;
        assert!(
            refused(e.as_deref(), "READONLY") || refused(e.as_deref(), "ACCESS_DENIED"),
            "{sql}: {e:?}"
        );
    }
    assert_eq!(count().await, before);
    assert_eq!(
        fixture::rows(&db, "SELECT toString(count()) FROM bb.event").await,
        ["8"]
    );
    assert_eq!(
        fixture::rows(&db, "SELECT toString(count()) FROM bigbrotr.events FINAL").await,
        ["8"]
    );

    for sql in [
        format!("SELECT count() FROM {}.events", other.name()),
        "SELECT count() FROM system.users".to_owned(),
        "SELECT count() FROM system.grants".to_owned(),
        "SHOW GRANTS FOR collect".to_owned(),
    ] {
        let e = as_reader(&db, &sql).await;
        assert!(refused(e.as_deref(), "ACCESS_DENIED"), "{sql}: {e:?}");
    }
}

// Property: reader cannot pass its limits: a SET of memory, threads, result size, workload, the number of its queries
// or the CPU scheduling fails, in the query and in the session; the time may go up to one hour, not beyond and not to
// 0 (no limit); a query that asks for more memory than 4 GB, or runs longer than its time, is stopped by the engine.
// Source of truth: the profile of docs/spec/api.md#sql-limits (max_memory_usage 4000000000 CONST, max_threads 4
// CONST, max_concurrent_queries_for_user 16 CONST, use_concurrency_control 1 CONST, max_execution_time 600 MIN 1
// MAX 3600, workload reads_operator CONST) and the engine's own errors. Before the CONST, a query with
// max_concurrent_queries_for_user = 1000 ran as the 17th to 20th of 20 at once, and one with use_concurrency_control
// = 0 took no CPU slot of the workload (review of #1332). The memory case asks for one 4.8 GB array: the engine
// refuses the second of its two allocations, after about 2 GiB.
#[tokio::test]
async fn reader_cannot_raise_limits() {
    let db = TempDb::new().await;
    let reader = db.clickhouse_as("reader");
    let settings: (u64, u64, u64, u64, u64, String, bool) = reader
        .query(
            "SELECT toUInt64(getSetting('readonly')), toUInt64(getSetting('max_memory_usage')), \
             toUInt64(getSetting('max_threads')), toUInt64(getSetting('max_concurrent_queries_for_user')), \
             toUInt64(getSetting('max_execution_time')), toString(getSetting('workload')), \
             toBool(getSetting('use_concurrency_control'))",
        )
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(
        settings,
        (
            2,
            4_000_000_000,
            4,
            16,
            600,
            "reads_operator".to_owned(),
            true
        )
    );

    for (name, value) in [
        ("max_memory_usage", "8000000000"),
        ("max_memory_usage", "1000"),
        ("max_threads", "16"),
        ("max_result_bytes", "0"),
        ("workload", "'writes'"),
        ("max_concurrent_queries_for_user", "1000"),
        ("max_concurrent_queries_for_user", "0"),
        ("use_concurrency_control", "0"),
        ("max_execution_time", "3601"),
        ("max_execution_time", "0"),
    ] {
        let e = as_reader(&db, &format!("SELECT 1 SETTINGS {name} = {value}")).await;
        assert!(
            refused(e.as_deref(), "SETTING_CONSTRAINT_VIOLATION"),
            "{name}: {e:?}"
        );
        let session = reader
            .clone()
            .with_setting(name, value.trim_matches('\''))
            .query("SELECT 1")
            .execute()
            .await
            .err()
            .map(|e| e.to_string());
        assert!(
            refused(session.as_deref(), "SETTING_CONSTRAINT_VIOLATION"),
            "SET {name}: {session:?}"
        );
    }
    assert_eq!(
        as_reader(&db, "SELECT 1 SETTINGS max_execution_time = 3600").await,
        None
    );
    let hour: u64 = reader
        .clone()
        .with_setting("max_execution_time", "3600")
        .query("SELECT toUInt64(getSetting('max_execution_time'))")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(hour, 3_600);

    let memory = as_reader(
        &db,
        "SELECT length(arrayResize(emptyArrayUInt64(), 600000000))",
    )
    .await;
    assert!(
        refused(memory.as_deref(), "MEMORY_LIMIT_EXCEEDED"),
        "{memory:?}"
    );
    let time = as_reader(
        &db,
        "SELECT count() FROM numbers_mt(1000000000000) SETTINGS max_execution_time = 1",
    )
    .await;
    assert!(refused(time.as_deref(), "TIMEOUT_EXCEEDED"), "{time:?}");
}

// Property: the reads take at most half the cores of the host, and the operator's reads come first among them: the
// workload reads has max_concurrent_threads = half the CPUs and priority below the writes, and reads_operator is in
// it. Source of truth: docs/spec/api.md#sql-limits (the workload tree) and the processors of /proc/cpuinfo of this
// host, where the engine of compose.yaml runs with no CPU limit: not the max_threads default that migrate reads.
#[tokio::test]
async fn workloads_split_the_cores() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    let cpus = std::fs::read_to_string("/proc/cpuinfo")
        .unwrap()
        .lines()
        .filter(|l| l.starts_with("processor"))
        .count();
    let cpus = u64::try_from(cpus).unwrap();
    let tree: Vec<(String, String, String)> = ch
        .query("SELECT name, parent, create_query FROM system.workloads WHERE name IN ('all', 'writes', 'reads', 'reads_operator') ORDER BY name")
        .fetch_all()
        .await
        .unwrap();
    let half = (cpus / 2).max(1);
    assert_eq!(
        tree,
        [
            (
                "all".to_owned(),
                String::new(),
                "CREATE WORKLOAD `all`".to_owned()
            ),
            (
                "reads".to_owned(),
                "all".to_owned(),
                format!(
                    "CREATE WORKLOAD reads IN `all` SETTINGS priority = 1, max_concurrent_threads = {half}"
                )
            ),
            (
                "reads_operator".to_owned(),
                "reads".to_owned(),
                "CREATE WORKLOAD reads_operator IN reads SETTINGS priority = 0".to_owned()
            ),
            (
                "writes".to_owned(),
                "all".to_owned(),
                "CREATE WORKLOAD writes IN `all` SETTINGS priority = 0".to_owned()
            ),
        ]
    );
    let resource: String = ch
        .query("SELECT create_query FROM system.resources WHERE name = 'cpu'")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(
        resource,
        "CREATE RESOURCE cpu (MASTER THREAD, WORKER THREAD)"
    );
}
