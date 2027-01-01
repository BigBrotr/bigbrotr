//! The read-only users `reader` and `reader_public`, what they cannot do, their profiles and the CPU workloads
//! (docs/spec/api.md#sql-limits, docs/spec/flow.md#reader-limits, docs/spec/security.md).

use std::collections::BTreeSet;

use bigbrotr_store::migrations::access::ACCESS;
use bigbrotr_store::testkit::TempDb;

use crate::fixture;
use crate::statistics::STATISTICS;

/// The error of `sql` as `reader` in `db`, or `None` when it runs.
async fn as_reader(db: &TempDb, sql: &str) -> Option<String> {
    run_as(db, &db.reader().await, sql).await
}

/// The error of `sql` as `user` in `db`, or `None` when it runs.
async fn run_as(db: &TempDb, user: &str, sql: &str) -> Option<String> {
    db.clickhouse_as(user)
        .query_raw(&fixture::views(db, sql))
        .execute()
        .await
        .err()
        .map(|e| e.to_string())
}

fn refused(error: Option<&str>, code: &str) -> bool {
    error.is_some_and(|e| e.contains(code))
}

// Property: reader and reader_public change nothing: INSERT, ALTER, DROP and CREATE fail in both their databases, and
// the record is unchanged after them; each reads the raw tables and the views of its database, reader_public those of
// its grants, and no table of another database or of the access system, no query
// of another user and no file; and PostgreSQL has no such user. Source of truth: docs/spec/api.md#sql-limits (readonly = 2
// and 1; the grants; the READONLY error of its example), docs/spec/code.md#isolation (PostgreSQL has the one role of
// the image) and the row count that the admin user reads before and after.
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
    let users = [
        ("reader", db.reader().await),
        ("reader_public", db.reader_public().await),
    ];
    for ((role, user), sql) in users.iter().flat_map(|u| {
        [
            "INSERT INTO bigbrotr.relay_urls (id, url) VALUES (99, 'wss://x.example')",
            "INSERT INTO bigbrotr.events (kind) VALUES (1)",
            "ALTER TABLE bigbrotr.events DELETE WHERE 1",
            "ALTER TABLE bigbrotr.events ADD COLUMN x UInt8",
            "DROP TABLE bigbrotr.events",
            "DROP VIEW bb.events",
            "TRUNCATE TABLE bigbrotr.copy_changes",
            "CREATE TABLE bigbrotr.x (a UInt8) ENGINE = Memory",
            "CREATE VIEW bb.x AS SELECT 1",
            "CREATE OR REPLACE VIEW bb.events AS SELECT 1 AS id",
            "SYSTEM RELOAD DICTIONARY bigbrotr.relay_of_url_now",
        ]
        .map(|sql| (u, sql.to_owned()))
        .into_iter()
        .chain([(
            u,
            format!(
                "ALTER USER {} IDENTIFIED WITH sha256_password BY '{}'",
                u.1,
                db.clickhouse_password()
            ),
        )])
        .chain(STATISTICS.into_iter().chain(["rank"]).map(move |t| {
            (
                u,
                format!("INSERT INTO bigbrotr.{t} SELECT * FROM bigbrotr.{t}"),
            )
        }))
    }) {
        let e = run_as(&db, user, &sql).await;
        assert!(
            refused(e.as_deref(), "READONLY") || refused(e.as_deref(), "ACCESS_DENIED"),
            "{role}: {sql}: {e:?}"
        );
    }
    assert_eq!(count().await, before);

    // Each user gets every event: no kind is hidden. A stranger writes no SQL, and no answer reads `bb.events`: only the
    // reader has it.
    let ids: BTreeSet<&str> = fixture::BODIES.iter().map(|body| body.id).collect();
    let rows = u64::try_from(ids.len()).unwrap();
    for (role, user) in &users {
        for from in ["bigbrotr.events FINAL", "bb.events"] {
            let sql = format!("SELECT count() FROM {from}");
            if (*role, from) == ("reader_public", "bb.events") {
                let e = run_as(&db, user, &sql).await;
                assert!(
                    refused(e.as_deref(), "ACCESS_DENIED"),
                    "{role}: {from}: {e:?}"
                );
                continue;
            }
            let client = db.clickhouse_as(user);
            let events: u64 = client
                .query(&fixture::views(&db, &sql))
                .fetch_one()
                .await
                .unwrap();
            assert_eq!(events, rows, "{role}: {from}");
        }
        for sql in [
            format!("SELECT count() FROM {}.events", other.name()),
            "SELECT count() FROM system.users".to_owned(),
            "SELECT count() FROM system.grants".to_owned(),
            "SELECT count() FROM system.processes".to_owned(),
            "SELECT count() FROM system.query_log".to_owned(),
            "SELECT count() FROM file('x.csv', 'CSV', 'a String')".to_owned(),
            format!("SHOW GRANTS FOR {}", db.user("collect")),
        ] {
            let e = run_as(&db, user, &sql).await;
            assert!(
                refused(e.as_deref(), "ACCESS_DENIED"),
                "{role}: {sql}: {e:?}"
            );
        }
        let mut pg: tokio_postgres::Config = db.postgres_url().parse().unwrap();
        pg.user(*role);
        let Err(e) = pg.connect(tokio_postgres::NoTls).await else {
            panic!("{role} logs in to PostgreSQL")
        };
        assert_eq!(
            e.code(),
            Some(&tokio_postgres::error::SqlState::INVALID_PASSWORD),
            "{role}: {e:?}"
        );
    }
}

// Property: reader cannot pass its limits: a SET of memory, threads, result size, workload, the number of its queries
// or the CPU scheduling fails, in the query and in the session; the time may go up to one hour, not beyond and not to
// 0 (no limit); a query that asks for more memory than 4 GB, or runs longer than its time, is stopped by the engine.
// Source of truth: the profile of docs/spec/api.md#sql-limits (max_memory_usage 4000000000 CONST, max_threads 4 MIN 1
// MAX 4, max_concurrent_queries_for_user 16 CONST, use_concurrency_control 1 CONST, max_execution_time 600 MIN 1
// MAX 3600, workload reads_operator CONST) and the engine's own errors. Without the CONST, a query with
// max_concurrent_queries_for_user = 1000 runs as the 17th to 20th of 20 at once, and one with use_concurrency_control =
// 0 takes no CPU slot of the workload. The memory case asks for one array of 600 M UInt64, 4.8 GB, in one allocation:
// the engine refuses it against the cap of the query, 4000000000 B = 3.73 GiB, before it takes any. So the query holds
// no memory of the shared engine. reader_public has readonly = 1, so every change of a setting is refused, of its
// budget and of any other, with READONLY and in the same three ways, a lower value too; its budget itself:
// public::public_budget_is_of_the_engine.
#[tokio::test]
async fn reader_cannot_raise_limits() {
    let db = TempDb::new().await;
    let reader = db.clickhouse_as(&db.reader().await);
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
        ("workload", "'all'"),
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
        "SELECT length(range(materialize(toUInt64(600000000)))) \
         SETTINGS function_range_max_elements_in_block = 600000000",
    )
    .await;
    assert!(
        refused(memory.as_deref(), "MEMORY_LIMIT_EXCEEDED")
            && refused(memory.as_deref(), "Query memory limit exceeded")
            && refused(memory.as_deref(), "maximum: 3.73 GiB"),
        "{memory:?}"
    );
    let time = as_reader(
        &db,
        "SELECT count() FROM numbers_mt(1000000000000) SETTINGS max_execution_time = 1",
    )
    .await;
    assert!(refused(time.as_deref(), "TIMEOUT_EXCEEDED"), "{time:?}");

    let public = db.reader_public().await;
    for (name, value) in [
        ("max_memory_usage", "8000000000"),
        ("max_threads", "16"),
        ("max_rows_to_read", "0"),
        ("max_rows_to_read", "1000"),
        ("max_execution_time", "600"),
        ("max_result_bytes", "0"),
        ("max_concurrent_queries_for_user", "1000"),
        ("read_overflow_mode", "'break'"),
        ("use_skip_indexes", "0"),
        ("use_concurrency_control", "0"),
        ("http_wait_end_of_query", "0"),
        ("cancel_http_readonly_queries_on_client_close", "0"),
        ("memory_usage_overcommit_max_wait_microseconds", "5000000"),
        ("workload", "'reads_operator'"),
        ("readonly", "2"),
    ] {
        let session = db
            .clickhouse_as(&public)
            .with_setting(name, value.trim_matches('\''))
            .query("SELECT 1")
            .execute()
            .await
            .err()
            .map(|e| e.to_string());
        for (how, e) in [
            (
                "SETTINGS",
                run_as(&db, &public, &format!("SELECT 1 SETTINGS {name} = {value}")).await,
            ),
            (
                "SET",
                run_as(&db, &public, &format!("SET {name} = {value}")).await,
            ),
            ("the HTTP parameter", session),
        ] {
            assert!(
                refused(e.as_deref(), "READONLY"),
                "{how} {name} = {value}: {e:?}"
            );
        }
    }
}

// Property: the reads take at most half the cores of the host, and the anonymous ones at most half of those, with half
// of the operator's weight: the workload reads has max_concurrent_threads = half the CPUs, and in it are
// reads_operator and reads_public. No writer user has a workload, so ClickHouse does not schedule its statements.
// Source of truth: docs/spec/api.md#sql-limits (the workload tree) and the processors of /proc/cpuinfo of this host,
// where the engine of compose.yaml runs with no CPU limit: not the max_threads default that the test kit reads.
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
        .query("SELECT name, parent, create_query FROM system.workloads WHERE name IN ('all', 'reads', 'reads_operator', 'reads_public') ORDER BY name")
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
                "reads_public".to_owned(),
                "reads".to_owned(),
                format!(
                    "CREATE WORKLOAD reads_public IN reads SETTINGS weight = 0.5, max_concurrent_threads = {}",
                    (half / 2).max(1)
                )
            ),
        ]
    );
    for user in ["collect", "census"] {
        let workload: String = db
            .clickhouse_as(user)
            .query("SELECT value FROM system.settings WHERE name = 'workload'")
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(workload, "default", "{user}: no workload has this name");
    }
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

// Property: the newest rows of a list cost `reader` a small part of the CPU that they cost in the blocks of the engine
// itself: its DISTINCT works on a whole block for each `created_at`. Source of truth: the CPU time of
// `system.query_log`, for the same statement with the setting of the profile and with that of the engine.
#[tokio::test]
async fn a_page_of_a_list_works_in_small_blocks() {
    let db = TempDb::new().await;
    let rows = "INSERT INTO lists (name, value, created_at, kind, pk4, id4) SELECT ':', '1', 1700000000 + intDiv(number, 3), \
                1, 'abcd', reinterpretAsFixedString(toUInt32(number)) FROM numbers(300000)";
    db.clickhouse().query(rows).execute().await.unwrap();
    let reader = db.clickhouse_as(&db.reader().await);
    for (n, settings) in ["", ", max_block_size = 65409"].into_iter().enumerate() {
        let sql = format!(
            "SELECT DISTINCT created_at, kind, pk4, id4 FROM bigbrotr.lists WHERE name = ':' AND created_at >= 1700000000 \
             ORDER BY created_at DESC, id4 LIMIT 52 SETTINGS log_comment = 'page of a list {n}'{settings}"
        );
        let sql = fixture::views(&db, &sql);
        reader.query_raw(&sql).execute().await.unwrap();
    }
    let cpu: Vec<u64> = db
        .query_log(
            "SELECT ProfileEvents['OSCPUVirtualTimeMicroseconds'] FROM system.query_log WHERE current_database = ? \
             AND type = 'QueryFinish' AND startsWith(log_comment, 'page of a list ') ORDER BY log_comment",
            2,
        )
        .await;
    assert!(cpu[0] * 3 < cpu[1], "{cpu:?}");
}

// Property: the setting of both reader profiles and of the users of collect and census keeps a statement from the column
// statistics of the parts, which it would read again for all of them after each new part; and the engine still has them by
// itself. A profile is one for the whole server, and a test of another tree can write it, so its value is that of the
// file; the two users are those of this database. Source of truth:
// `LoadedPartStatistics` of `system.query_log`, and the three parts written here.
#[tokio::test]
async fn a_read_opens_no_statistics() {
    let db = TempDb::new().await;
    let run = async |sql: &str| db.clickhouse().query_raw(sql).execute().await.unwrap();
    run("SYSTEM STOP MERGES copy_changes").await;
    for n in 1..=3 {
        let sql = format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, first, kind) \
             SELECT 1700000000, SHA256(toString({n})), 1, 'live', (20000, now64(3), ''), 1"
        );
        run(&sql).await;
    }
    let of = |profile: &str| {
        let start = format!("CREATE SETTINGS PROFILE {profile} SETTINGS");
        let (_, after) = ACCESS.split_once(&start).unwrap();
        let mut lines = after.lines().skip(1).take_while(|l| !l.is_empty());
        let line = lines.find_map(|l| l.trim().strip_prefix("use_statistics = "));
        line.unwrap().chars().next().unwrap()
    };
    let asked = [of("bb_reader"), of("bb_public"), '1'];
    for (n, value) in asked.iter().enumerate() {
        // Two conditions, whose order the engine takes from the statistics; no cache, which it may have filled by now.
        let sql = format!(
            "SELECT id FROM copy_changes WHERE relay_url_id = 1 AND kind = 1 SETTINGS use_statistics = {value}, use_statistics_cache = 0, \
             log_comment = 'statistics {n}'"
        );
        run(&sql).await;
    }
    for role in ["collect", "census"] {
        let sql = format!(
            "SELECT id FROM copy_changes WHERE relay_url_id = 1 AND kind = 1 SETTINGS use_statistics_cache = 0, \
             log_comment = 'statistics {role}'"
        );
        let user = db.clickhouse_as(&db.user(role));
        user.query_raw(&sql).execute().await.unwrap();
    }
    let loaded: Vec<u64> = db
        .query_log(
            "SELECT ProfileEvents['LoadedPartStatistics'] FROM system.query_log WHERE current_database = ? \
             AND type = 'QueryFinish' AND startsWith(log_comment, 'statistics ') ORDER BY log_comment",
            5,
        )
        .await;
    // the two profiles, the default of the engine, census, collect
    assert_eq!(loaded, [0, 0, 3, 0, 0]);
}
