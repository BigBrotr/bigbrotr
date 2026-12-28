//! The read-only users `reader` and `reader_public`, what they cannot do, their profiles and the CPU workloads
//! (docs/spec/api.md#sql-limits, docs/spec/flow.md#reader-limits, docs/spec/security.md).

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bigbrotr_core::Kind;
use bigbrotr_store::Store;
use bigbrotr_store::migrations::users::{USERS, set_users};
use bigbrotr_store::migrations::{self, CLICKHOUSE, Machine, Options, Target, statements};
use bigbrotr_store::testkit::TempDb;

use crate::fixture;
use crate::statistics::{REACH, V08, V010};
use crate::users::admin;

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
// its grants and without the rows of a restricted kind, and no table of another database or of the access system, no query
// of another user and no file; and PostgreSQL has no such user. Source of truth: docs/spec/api.md#sql-limits (readonly = 2
// and 1; the grants; the READONLY error of its example), docs/spec/data.md#global-objects (PostgreSQL has the one role of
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
        ]
        .map(|sql| (u, sql.to_owned()))
        // The password that the user has: a run that the engine wrongly allowed would change nothing for other tests.
        .into_iter()
        .chain([(
            u,
            format!(
                "ALTER USER {} IDENTIFIED WITH sha256_password BY '{}'",
                u.0,
                db.clickhouse_password()
            ),
        )])
        .chain(
            V08.into_iter()
                .chain(V010)
                .chain(["absence_pairs", REACH])
                .map(move |t| {
                    (
                        u,
                        format!("INSERT INTO bigbrotr.{t} SELECT * FROM bigbrotr.{t}"),
                    )
                }),
        )
    }) {
        let e = run_as(&db, user, &sql).await;
        assert!(
            refused(e.as_deref(), "READONLY") || refused(e.as_deref(), "ACCESS_DENIED"),
            "{role}: {sql}: {e:?}"
        );
    }
    assert_eq!(count().await, before);

    // The rows of each user: `reader_public` gets no event of a restricted kind (docs/spec/security.md#public-mode), and
    // the fixture has one, of kind 4.
    let bodies = |is_read: fn(&fixture::Body) -> bool| {
        let ids: BTreeSet<&str> = fixture::BODIES
            .iter()
            .filter(|body| is_read(body))
            .map(|body| body.id)
            .collect();
        u64::try_from(ids.len()).unwrap()
    };
    let of_users = [
        bodies(|_| true),
        bodies(|body| !Kind(body.kind).is_restricted()),
    ];
    assert_eq!(of_users, [8, 7]);
    for ((role, user), rows) in users.iter().zip(of_users) {
        for from in ["bb.event", "bigbrotr.events FINAL"] {
            let events: u64 = db
                .clickhouse_as(user)
                .query(&fixture::views(&db, &format!("SELECT count() FROM {from}")))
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
            "SHOW GRANTS FOR collect".to_owned(),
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

/// The statements of the schema file that make the user `reader`, with `user` in place of `reader`. Users are global
/// on the shared engine (docs/spec/code.md#isolation): a test that needs a reader with a wrong password, or that runs these
/// statements many times, does it on a user of its own name, never on the reader of every other test.
fn user_statements(user: &str) -> Vec<String> {
    statements(CLICKHOUSE[0].sql)
        .into_iter()
        .map(|s| {
            let code: Vec<&str> = s
                .lines()
                .filter(|l| !l.trim_start().starts_with("--"))
                .collect();
            code.join("\n").trim().to_owned()
        })
        .filter(|s| {
            ["CREATE USER", "ALTER USER", "DROP USER"]
                .iter()
                .any(|p| s.starts_with(p))
        })
        // the name is a word of its own in each of them, also as the last word; collect and census are other users
        .map(|s| format!("{s} "))
        .filter(|s| s.contains(" reader "))
        .map(|s| s.replace(" reader ", &format!(" {user} ")))
        .collect()
}

/// Runs the user statements of `reader` for `user`, as migrate runs them: with the password of the URL. An
/// error, never a panic: the caller removes its user before it asserts.
async fn make_user(db: &TempDb, user: &str) -> Result<(), String> {
    let sqls = user_statements(user);
    if sqls.is_empty() || sqls.iter().any(|s| !s.contains(user)) {
        return Err(format!("not the user statements of {user}: {sqls:?}"));
    }
    for sql in sqls {
        db.clickhouse()
            .query_raw(&sql)
            .param("password", db.clickhouse_password())
            .execute()
            .await
            .map_err(|e| format!("{sql}: {e}"))?;
    }
    Ok(())
}

/// `max_threads` and `max_result_rows` of a session of `user` with `password`, or the error of the login.
async fn limits_as(db: &TempDb, user: &str, password: &str) -> Result<(u64, u64), String> {
    db.clickhouse_as(user)
        .with_password(password)
        .query(
            "SELECT toUInt64(getSetting('max_threads')), toUInt64(getSetting('max_result_rows'))",
        )
        .fetch_one()
        .await
        .map_err(|e| e.to_string())
}

/// Removes the user and the profile of one test: the shared engine keeps what a test leaves.
async fn remove_user(db: &TempDb, user: &str, profile: Option<&str>) {
    let mut drops = vec![format!("DROP USER IF EXISTS {user}")];
    drops.extend(profile.map(|p| format!("DROP SETTINGS PROFILE IF EXISTS {p}")));
    for sql in drops {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
}

// Property: after the user statements of the schema file ran, the user logs in with the password of the engine URL and
// with no other, also when it was there before with other passwords; and it has the profile list of the file, whole,
// also when it had another: a profile of an earlier list goes, with its limit (docs/spec/data.md#global-objects).
// Source of truth: the logins that the engine accepts or refuses, and system.settings_profile_elements. The user before
// the run is a reader that a hand made on the shared engine with another password, which `CREATE USER IF NOT EXISTS`
// leaves as it is. Here it has two passwords, as `ADD IDENTIFIED` gives, and a second profile that the file does not
// name, with one limit that bb_reader does not set.
#[tokio::test]
async fn stale_reader_takes_the_url_password() {
    let db = TempDb::new().await;
    let url = db.clickhouse_password().to_owned();
    let (user, later) = (db.own("stale"), db.own("later"));
    for sql in [
        format!("CREATE SETTINGS PROFILE {later} SETTINGS max_result_rows = 77 CONST"),
        format!(
            "CREATE USER {user} IDENTIFIED WITH sha256_password BY 'stale one', sha256_password BY 'stale two' \
             SETTINGS PROFILE bb_reader, PROFILE {later}"
        ),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
    let before = [
        limits_as(&db, &user, "stale one").await,
        limits_as(&db, &user, "stale two").await,
        limits_as(&db, &user, &url).await,
    ];

    let made = make_user(&db, &user).await;
    let after = [
        limits_as(&db, &user, "stale one").await,
        limits_as(&db, &user, "stale two").await,
        limits_as(&db, &user, &url).await,
    ];
    let profiles = db
        .clickhouse()
        .query(
            "SELECT assumeNotNull(inherit_profile) FROM system.settings_profile_elements \
             WHERE user_name = ? AND inherit_profile IS NOT NULL ORDER BY index",
        )
        .bind(&user)
        .fetch_all::<String>()
        .await;
    remove_user(&db, &user, Some(&later)).await;

    let refused = |r: &Result<(u64, u64), String>| {
        r.as_ref()
            .is_err_and(|e| e.contains("AUTHENTICATION_FAILED"))
    };
    assert_eq!(before[0], Ok((4, 77)));
    assert_eq!(before[1], Ok((4, 77)));
    assert!(refused(&before[2]), "{:?}", before[2]);
    assert_eq!(made, Ok(()));
    assert!(refused(&after[0]), "{:?}", after[0]);
    assert!(refused(&after[1]), "{:?}", after[1]);
    assert_eq!(after[2], Ok((4, 0)));
    assert_eq!(profiles.unwrap(), ["bb_reader", "bb_reader_modes"]);
}

// Property: a session of the user logs in and has its limits at every moment while the user statements of the schema
// file run again and again beside it, as the migrations of other test databases and other checkouts do on the shared engine: no login
// is refused and no session is without the profile. Source of truth: the engine's answer to each login of two tasks,
// 300 each at least, which log in until two other tasks have run the user statements 100 times each. A form that
// removes the user and makes it again fails here: one of two runs at once finds the user of the other.
#[tokio::test]
async fn reader_logs_in_while_the_file_runs() {
    let db = Arc::new(TempDb::new().await);
    let user = db.own("asked");
    let first = make_user(&db, &user).await;

    let done = Arc::new(AtomicBool::new(false));
    let mut logins = tokio::task::JoinSet::new();
    for _ in 0..2 {
        let (db, user, done) = (db.clone(), user.clone(), done.clone());
        logins.spawn(async move {
            let mut answers = Vec::new();
            while answers.len() < 300 || !done.load(Ordering::Relaxed) {
                answers.push(limits_as(&db, &user, db.clickhouse_password()).await);
            }
            answers
        });
    }
    let mut runs = tokio::task::JoinSet::new();
    for _ in 0..2 {
        let (db, user) = (db.clone(), user.clone());
        runs.spawn(async move {
            for _ in 0..100 {
                make_user(&db, &user).await?;
            }
            Ok::<(), String>(())
        });
    }
    let runs = runs.join_all().await;
    done.store(true, Ordering::Relaxed);
    let answers: Vec<_> = logins.join_all().await.into_iter().flatten().collect();
    remove_user(&db, &user, None).await;

    assert_eq!(first, Ok(()));
    assert_eq!(runs, [Ok(()), Ok(())]);
    let wrong: Vec<_> = answers.iter().filter(|a| **a != Ok((4, 0))).collect();
    assert!(
        wrong.is_empty(),
        "{} of {} logins: {:?}",
        wrong.len(),
        answers.len(),
        wrong.first()
    );
}

// Property: the reads take at most half the cores of the host, and the anonymous ones at most half of those, with half
// of the operator's weight: the workload reads has max_concurrent_threads = half the CPUs, and in it are
// reads_operator and reads_public. No writer user has a workload, so ClickHouse does not schedule its statements.
// Source of truth: docs/spec/api.md#sql-limits (the workload tree) and the processors of /proc/cpuinfo of this host,
// where the engine of compose.yaml runs with no CPU limit: not the max_threads default that migrate reads.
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

// Property: the setting of both reader profiles and of the users of collect and census keeps a statement from the column
// statistics of the parts, which it would read again for all of them after each new part; and the engine still has them by
// itself. A profile is one for the whole server, and a test of another tree can write it, so its value is that of the
// file; the two users are those of this database. Source of truth:
// `LoadedPartStatistics` of `system.query_log`, and the three parts written here.
#[tokio::test]
async fn a_read_opens_no_statistics() {
    let db = TempDb::new().await;
    let run = async |sql: &str| db.clickhouse().query_raw(sql).execute().await.unwrap();
    run("SYSTEM STOP MERGES sightings").await;
    for n in 1..=3 {
        let sql = format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT 1700000000, SHA256(toString({n})), 1, 'live', 0, now64(3), 20000, 1"
        );
        run(&sql).await;
    }
    let file = CLICKHOUSE.iter().map(|m| m.sql).collect::<String>();
    let of = |profile: &str| {
        let start = format!("ALTER SETTINGS PROFILE {profile} SETTINGS");
        let (_, after) = file.split_once(&start).unwrap();
        let mut lines = after.lines().skip(1).take_while(|l| !l.is_empty());
        let line = lines.find_map(|l| l.trim().strip_prefix("use_statistics = "));
        line.unwrap().chars().next().unwrap()
    };
    let asked = [of("bb_reader"), of("bb_public"), '1'];
    for (n, value) in asked.iter().enumerate() {
        // Two conditions, whose order the engine takes from the statistics; no cache, which it may have filled by now.
        let sql = format!(
            "SELECT id FROM sightings WHERE relay = 1 AND kind = 1 SETTINGS use_statistics = {value}, use_statistics_cache = 0, \
             log_comment = 'statistics {n}'"
        );
        run(&sql).await;
    }
    for role in ["collect", "census"] {
        let sql = format!(
            "SELECT id FROM sightings WHERE relay = 1 AND kind = 1 SETTINGS use_statistics_cache = 0, \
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

/// The reader limits as the engine holds them: the memory of one query, of all queries of a user and the concurrency
/// of `bb_reader` and of `bb_public`, each with its writability, then the threads (value and range) and the result
/// size of `bb_reader`, and the workloads `reads` and `reads_public`.
type Held = (Vec<(String, String, String)>, Vec<String>, Vec<String>);

async fn held(ch: &clickhouse::Client) -> Held {
    let profile = ch
        .query(
            "SELECT concat(assumeNotNull(profile_name), ' ', assumeNotNull(setting_name)) AS name, \
             assumeNotNull(value), toString(assumeNotNull(writability)) \
             FROM system.settings_profile_elements \
             WHERE profile_name IN ('bb_reader', 'bb_public') AND setting_name IN \
               ('max_memory_usage', 'max_memory_usage_for_user', 'max_concurrent_queries_for_user') \
             AND writability IS NOT NULL ORDER BY name",
        )
        .fetch_all()
        .await
        .unwrap();
    let size = ch
        .query(
            "SELECT concat(assumeNotNull(setting_name), ' ', assumeNotNull(value), ' ', ifNull(min, '-'), ' ', \
             ifNull(max, '-')) AS size FROM system.settings_profile_elements WHERE profile_name = 'bb_reader' AND \
             setting_name IN ('max_threads', 'max_result_bytes') ORDER BY size",
        )
        .fetch_all()
        .await
        .unwrap();
    let workload = ch
        .query("SELECT create_query FROM system.workloads WHERE name IN ('reads', 'reads_public') ORDER BY name")
        .fetch_all()
        .await
        .unwrap();
    (profile, size, workload)
}

/// `Held` of the values, written here: of `bb_reader` (memory of one query, of all queries, concurrency), of
/// `bb_public` (memory of one query, of all queries), and the CPU shares of reads and of the anonymous ones in it.
fn want(reader: (u64, u64, u64), public: (u64, u64), threads: (u64, u64)) -> Held {
    let row = |name: &str, value: u64| (name.to_owned(), value.to_string(), "CONST".to_owned());
    (
        vec![
            row("bb_public max_memory_usage", public.0),
            row("bb_public max_memory_usage_for_user", public.1),
            row("bb_reader max_concurrent_queries_for_user", reader.2),
            row("bb_reader max_memory_usage", reader.0),
            row("bb_reader max_memory_usage_for_user", reader.1),
        ],
        // A result as large as the memory of its query, and at least the 1 GB of the schema file; half the cores, and at
        // least 4 threads.
        vec![
            format!("max_result_bytes {} - -", reader.0.max(1_000_000_000)),
            format!("max_threads {0} 1 {0}", threads.0.max(4)),
        ],
        vec![
            format!(
                "CREATE WORKLOAD reads IN `all` SETTINGS priority = 1, max_concurrent_threads = {}",
                threads.0
            ),
            format!(
                "CREATE WORKLOAD reads_public IN reads SETTINGS weight = 0.5, max_concurrent_threads = {}",
                threads.1
            ),
        ],
    )
}

/// The limits of one statement of a job as the engine holds them: the settings of `bb_jobs` and the workload `jobs`.
async fn held_by_jobs(ch: &clickhouse::Client) -> (Vec<(String, String)>, String) {
    let profile = ch
        .query(
            "SELECT assumeNotNull(setting_name) AS name, assumeNotNull(value) FROM system.settings_profile_elements \
             WHERE profile_name = 'bb_jobs' ORDER BY name",
        )
        .fetch_all()
        .await
        .unwrap();
    let workload = ch
        .query("SELECT create_query FROM system.workloads WHERE name = 'jobs'")
        .fetch_one()
        .await
        .unwrap();
    (profile, workload)
}

/// `held_by_jobs` of the memory of one statement and the CPU slots, with the spill at half of that memory.
fn want_of_jobs(memory: u64, threads: u64) -> (Vec<(String, String)>, String) {
    let row = |name: &str, value: String| (name.to_owned(), value);
    let spill = (memory / 2).to_string();
    (
        vec![
            row("max_bytes_before_external_group_by", spill.clone()),
            row("max_bytes_before_external_sort", spill),
            row("max_memory_usage", memory.to_string()),
            row("workload", "jobs".to_owned()),
        ],
        format!(
            "CREATE WORKLOAD jobs IN `all` SETTINGS priority = 2, max_concurrent_threads = {threads}"
        ),
    )
}

// Property: the user step of `migrate` writes the reader limits of the machine at each start, after it made the users
// again, and a start with other values replaces them: at ClickHouse parts of 2.39 and 13.55 GB, with 4 and 28 cores,
// `system.settings_profile_elements` holds the memory of one query share / 4, of all queries share / 2 and the
// concurrency all / 256 MiB from 4 to 16, each CONST, its threads max(4, cores / 2) and its result at least 1 GB,
// for the anonymous queries min(1 GB, share / 8) and share / 8, their number share / 8 over 128 MiB from 2 to 8, and
// `system.workloads` the CPU share max(1, cores / 2)
// and half of it for the anonymous reads; the users then run with them. A statement of a job gets share / 3, its spill
// at half of that, and max(1, cores / 4), which is 1 on one core too. A start with no share from the binary leaves the
// profiles and the workloads of the schema file. Source of truth: the formulas of docs/spec/flow.md#reader-limits,
// docs/spec/flow.md#jobs-limits and the shares of docs/spec/config.md#shares, worked by hand, against the system tables
// of the engine and the settings of a reader session. A case of `users::earlier_objects_take_the_file`, on its server
// at `url` with the secret files of `dir`.
pub(crate) async fn limits_follow_the_machine(url: &str, db: &TempDb, dir: &Path) {
    let store = Store::connect(
        &(url.replace("http://", "http://bigbrotr:bigbrotr@") + "/bigbrotr"),
        &db.postgres_url(),
    )
    .await
    .unwrap();
    let start = async |machine: Option<Machine>| {
        migrations::run(&store, &Options::new()).await.unwrap();
        set_users(&store, dir, &USERS, machine).await.unwrap();
    };
    let small = 2_388_560_138;
    let large = 13_548_560_138;
    let small_reader = (597_140_034, 1_194_280_069, 4);
    let large_reader = (3_387_140_034, 6_774_280_069, 16);
    let small_public = (298_570_017, 298_570_017);
    let large_public = (1_000_000_000, 1_693_570_017);
    let small_job = 796_186_712;
    let large_job = 4_516_186_712;
    for (clickhouse_share, cores, values, jobs) in [
        (
            small,
            1,
            want(small_reader, small_public, (1, 1)),
            want_of_jobs(small_job, 1),
        ),
        (
            small,
            4,
            want(small_reader, small_public, (2, 1)),
            want_of_jobs(small_job, 1),
        ),
        (
            small,
            28,
            want(small_reader, small_public, (14, 7)),
            want_of_jobs(small_job, 7),
        ),
        (
            large,
            28,
            want(large_reader, large_public, (14, 7)),
            want_of_jobs(large_job, 7),
        ),
        (
            large,
            4,
            want(large_reader, large_public, (2, 1)),
            want_of_jobs(large_job, 1),
        ),
    ] {
        start(Some(Machine {
            clickhouse_share,
            cores,
        }))
        .await;
        assert_eq!(
            held(&admin(url)).await,
            values,
            "share {clickhouse_share}, cores {cores}"
        );
        assert_eq!(
            held_by_jobs(&admin(url)).await,
            jobs,
            "share {clickhouse_share}, cores {cores}"
        );
    }
    let session = async |user: &str| -> (u64, u64, u64, u64) {
        clickhouse::Client::default()
            .with_url(url)
            .with_user(user)
            .with_password(format!("{user}-1"))
            .query(
                "SELECT toUInt64(getSetting('max_memory_usage')), toUInt64(getSetting('max_memory_usage_for_user')), \
                 toUInt64(getSetting('max_concurrent_queries_for_user')), toUInt64(getSetting('max_rows_to_read'))",
            )
            .fetch_one()
            .await
            .unwrap()
    };
    assert_eq!(
        session("reader").await,
        (3_387_140_034, 6_774_280_069, 16, 0)
    );
    assert_eq!(
        session("reader_public").await,
        (1_000_000_000, 1_693_570_017, 8, 20_000_000),
        "the other settings of bb_public stay"
    );
    start(Some(Machine {
        clickhouse_share: small,
        cores: 4,
    }))
    .await;
    assert_eq!(
        session("reader_public").await,
        (298_570_017, 298_570_017, 2, 20_000_000),
        "as many as 128 MiB go into the memory of them all"
    );

    // No share: the profile of the file, with no memory of all queries, and the workload of the file, with half the
    // cores of the server (docs/spec/data.md#global-objects).
    start(None).await;
    let file = Target::of(store.clickhouse()).await.unwrap().reads_threads;
    let (mut profile, _, workload) = want(
        (4_000_000_000, 0, 16),
        (1_000_000_000, 0),
        (file, (file / 2).max(1)),
    );
    profile.retain(|(name, ..)| !name.ends_with("max_memory_usage_for_user"));
    let size = ["max_result_bytes 1000000000 - -", "max_threads 4 1 4"];
    let size = size.map(str::to_owned).to_vec();
    assert_eq!(held(&admin(url)).await, (profile, size, workload));
    let jobs = want_of_jobs(5_333_333_333, (file / 2).max(1));
    assert_eq!(held_by_jobs(&admin(url)).await, jobs);
}
