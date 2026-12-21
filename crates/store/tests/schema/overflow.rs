//! A query of `reader` that reaches a limit fails with an error, never with a short answer that looks complete: the
//! profile `bb_reader_modes` pins every overflow mode to `'throw'` (docs/spec/api.md#overflow).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bigbrotr_store::testkit::TempDb;

/// The value of `max_memory_usage` in `bb_reader` (docs/spec/api.md#sql-limits): a limit with no mode, which a run
/// of `0006_reader.sql` sets again beside the probes.
const MEMORY: &str = "4000000000";

/// Every overflow mode of the engine: the names of `system.settings` that hold `_overflow_mode`, read as admin.
async fn modes(db: &TempDb) -> Vec<String> {
    db.clickhouse()
        .query(
            "SELECT name FROM system.settings WHERE name LIKE '%\\_overflow\\_mode%' ORDER BY name",
        )
        .fetch_all()
        .await
        .unwrap()
}

/// The value that makes `mode` give a short answer: `'any'` for GROUP BY, `'break'` for the others.
fn short(mode: &str) -> &'static str {
    if mode == "group_by_overflow_mode" {
        "any"
    } else {
        "break"
    }
}

/// The error of `sql` on `client`, or `None` when it runs.
async fn error(client: &clickhouse::Client, sql: &str) -> Option<String> {
    client
        .query(sql)
        .execute()
        .await
        .err()
        .map(|e| e.to_string())
}

/// One probe as `reader`: each wrong answer, as text. For each mode, the short value in a `SETTINGS` clause, in a
/// session `SET`, in an HTTP URL parameter, and in a session `SET` after `SET profile = 'default'`, must fail with
/// `SETTING_CONSTRAINT_VIOLATION`; `'throw'` in a clause and in a parameter must run; and `getSetting` of each mode
/// and of `max_memory_usage` keeps its value, in a plain query and in both sessions.
async fn probe(db: &TempDb, modes: &[String], id: &str) -> Vec<String> {
    let reader = db.clickhouse_as(&db.reader().await);
    let session = reader
        .clone()
        .with_setting("session_id", format!("{id}_set"));
    let default = reader
        .clone()
        .with_setting("session_id", format!("{id}_default"));
    let mut wrong = Vec::new();
    if let Some(e) = error(&default, "SET profile = 'default'").await {
        wrong.push(format!("SET profile = 'default': {e}"));
    }
    let refused = |e: &Option<String>| {
        e.as_deref()
            .is_some_and(|e| e.contains("SETTING_CONSTRAINT_VIOLATION"))
    };
    for mode in modes {
        let value = short(mode);
        let forms = [
            (
                "SETTINGS",
                error(&reader, &format!("SELECT 1 SETTINGS {mode} = '{value}'")).await,
            ),
            (
                "SET",
                error(&session, &format!("SET {mode} = '{value}'")).await,
            ),
            (
                "URL",
                error(&reader.clone().with_setting(mode, value), "SELECT 1").await,
            ),
            (
                "SET after profile default",
                error(&default, &format!("SET {mode} = '{value}'")).await,
            ),
        ];
        for (form, e) in forms {
            if !refused(&e) {
                wrong.push(format!("{form} {mode} = '{value}': {e:?}"));
            }
        }
        for (form, e) in [
            (
                "SETTINGS",
                error(&reader, &format!("SELECT 1 SETTINGS {mode} = 'throw'")).await,
            ),
            (
                "URL",
                error(&reader.clone().with_setting(mode, "throw"), "SELECT 1").await,
            ),
        ] {
            if let Some(e) = e {
                wrong.push(format!("{form} {mode} = 'throw' refused: {e}"));
            }
        }
    }
    let names: Vec<&str> = modes
        .iter()
        .map(String::as_str)
        .chain(["max_memory_usage"])
        .collect();
    let sql = format!(
        "SELECT [{}]",
        names
            .iter()
            .map(|n| format!("toString(getSetting('{n}'))"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let want: Vec<String> = names
        .iter()
        .map(|n| {
            if *n == "max_memory_usage" {
                MEMORY
            } else {
                "throw"
            }
            .to_owned()
        })
        .collect();
    for (form, client) in [
        ("query", &reader),
        ("session", &session),
        ("session after profile default", &default),
    ] {
        match client.query(&sql).fetch_one::<Vec<String>>().await {
            Ok(values) if values == want => {}
            other => wrong.push(format!("getSetting in {form}: {other:?}")),
        }
    }
    wrong
}

/// The rows of `numbers(n)` as `client` under `max_result_rows = limit`, as a stream: the rows taken before the end,
/// and the end, `Ok` when the stream ended clean.
async fn stream(client: &clickhouse::Client, n: u64, limit: u64) -> (Vec<u64>, Result<(), String>) {
    let mut cursor = client
        .clone()
        .with_setting("max_result_rows", limit.to_string())
        .query(&format!("SELECT number FROM numbers({n})"))
        .fetch::<u64>()
        .unwrap();
    let mut rows = Vec::new();
    loop {
        match cursor.next().await {
            Ok(Some(r)) => rows.push(r),
            Ok(None) => return (rows, Ok(())),
            Err(e) => return (rows, Err(e.to_string())),
        }
    }
}

// Property: no setting of reader turns a limit into a short answer. Every overflow mode of the engine is pinned to
// 'throw' with CONST in a profile of reader; a short value ('break', 'any' for GROUP BY) is refused in a SETTINGS
// clause, a session SET, an HTTP URL parameter and a SET after SET profile = 'default', and 'throw' runs; getSetting
// of each mode and of max_memory_usage keeps its value. This holds in every probe while 4 TempDb::new() run beside
// it, each of them running 0006_reader.sql (which sets bb_reader whole) and 0009_reader_modes.sql on this engine
// (docs/spec/code.md#isolation). Then a limit that reader reaches gives an error and no row (`restricted`). Source
// of truth: the engine: the modes from system.settings, the pins from system.settings_profile_elements of the
// profiles of reader, the errors of the engine, and the answer of admin. Measured on 26.8.59 with 4 loops: pins
// added to bb_reader, 1,277 of 5,000 probes ran with 'break'; bb_reader_modes, 0 of 15,000.
#[tokio::test]
async fn reader_limits_never_break() {
    let db = Arc::new(TempDb::new().await);
    let modes = modes(&db).await;
    assert_eq!(modes.len(), 11, "{modes:?}");
    let profiles: Vec<String> = db
        .clickhouse()
        .query(
            "SELECT assumeNotNull(inherit_profile) FROM system.settings_profile_elements \
             WHERE user_name = 'reader' AND inherit_profile IS NOT NULL ORDER BY index",
        )
        .fetch_all()
        .await
        .unwrap();
    let pins: Vec<String> = db
        .clickhouse()
        .query(
            "SELECT assumeNotNull(setting_name) FROM system.settings_profile_elements \
             WHERE profile_name IN ? AND setting_name LIKE '%\\_overflow\\_mode%' \
             AND value = 'throw' AND writability = 'CONST' ORDER BY setting_name",
        )
        .bind(&profiles)
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(pins, modes, "profiles of reader: {profiles:?}");

    let done = Arc::new(AtomicBool::new(false));
    let mut probes = tokio::task::JoinSet::new();
    for task in 0..2 {
        let (db, modes, done) = (db.clone(), modes.clone(), done.clone());
        probes.spawn(async move {
            let (mut rounds, mut wrong) = (0_u32, Vec::new());
            while rounds < 3 || !done.load(Ordering::Relaxed) {
                let id = format!("{}_{task}_{rounds}", db.name());
                wrong.extend(probe(&db, &modes, &id).await);
                rounds += 1;
            }
            (rounds, wrong)
        });
    }
    let mut runs = tokio::task::JoinSet::new();
    for _ in 0..4 {
        runs.spawn(async { drop(TempDb::new().await) });
    }
    runs.join_all().await;
    done.store(true, Ordering::Relaxed);
    let probes = probes.join_all().await;
    let rounds: u32 = probes.iter().map(|p| p.0).sum();
    let wrong: Vec<&String> = probes.iter().flat_map(|p| &p.1).collect();
    assert!(
        wrong.is_empty(),
        "{} wrong answers in {rounds} probes: {:?}",
        wrong.len(),
        &wrong[..wrong.len().min(5)]
    );

    restricted(&db).await;
}

/// A reader query at a limit gives the whole answer or an error, never a part of it. Under max_result_rows = N, N
/// rows return whole and equal to the answer of admin; N + 1 rows end in TOO_MANY_ROWS_OR_BYTES and the call returns
/// no row: in one block (N = 1,000), and after the first block (N = 3,000,000, 46 blocks of 65,409: the rows stream
/// in a 200 response, then the exception block, which the client turns into the end of the stream). A limit that
/// reader may set fails the query: max_rows_to_read and max_bytes_to_read, max_execution_time = 1, and the limits of
/// sort, GROUP BY, DISTINCT, IN and JOIN. Source of truth: the answer of admin, and the error codes of the engine.
async fn restricted(db: &TempDb) {
    let reader = db.clickhouse_as(&db.reader().await);
    for n in [1_000_u64, 3_000_000] {
        let truth: Vec<u64> = db
            .clickhouse()
            .query(&format!("SELECT number FROM numbers({n})"))
            .fetch_all()
            .await
            .unwrap();
        let (rows, end) = stream(&reader, n, n).await;
        assert_eq!(end, Ok(()), "N = {n}");
        assert!(
            rows == truth,
            "N = {n}: {} rows of {}",
            rows.len(),
            truth.len()
        );

        let (rows, end) = stream(&reader, n + 1, n).await;
        assert!(
            end.as_ref()
                .is_err_and(|e| e.contains("TOO_MANY_ROWS_OR_BYTES")),
            "N + 1 = {}: {end:?}",
            n + 1
        );
        // In one block the engine refuses before the first row; after it, rows came and the stream still fails.
        assert_eq!(
            rows.is_empty(),
            n == 1_000,
            "N + 1 = {}: {} rows",
            n + 1,
            rows.len()
        );
        let all = reader
            .clone()
            .with_setting("max_result_rows", n.to_string())
            .query(&format!("SELECT number FROM numbers({})", n + 1))
            .fetch_all::<u64>()
            .await;
        assert!(
            all.as_ref()
                .is_err_and(|e| e.to_string().contains("TOO_MANY_ROWS_OR_BYTES")),
            "fetch_all of N + 1 = {}: {:?}",
            n + 1,
            all.map(|r| r.len())
        );
    }

    for (sql, code) in [
        (
            "SELECT count() FROM numbers(10000000) SETTINGS max_rows_to_read = 1000",
            "TOO_MANY_ROWS",
        ),
        (
            "SELECT count() FROM numbers(10000000) SETTINGS max_rows_to_read_leaf = 1000",
            "TOO_MANY_ROWS",
        ),
        (
            "SELECT count() FROM numbers(10000000) SETTINGS max_bytes_to_read = 8000",
            "TOO_MANY_BYTES",
        ),
        (
            "SELECT count() FROM numbers_mt(1000000000000) SETTINGS max_execution_time = 1",
            "TIMEOUT_EXCEEDED",
        ),
        (
            "SELECT sum(n) FROM (SELECT number n FROM numbers(1000000) ORDER BY n DESC LIMIT 1000000) \
             SETTINGS max_rows_to_sort = 1000",
            "TOO_MANY_ROWS_OR_BYTES",
        ),
        (
            "SELECT count() FROM (SELECT number % 5000 k FROM numbers(1000000) GROUP BY k) \
             SETTINGS max_rows_to_group_by = 1000",
            "TOO_MANY_ROWS",
        ),
        (
            "SELECT count() FROM (SELECT DISTINCT number % 5000 FROM numbers(1000000)) \
             SETTINGS max_rows_in_distinct = 1000",
            "SET_SIZE_LIMIT_EXCEEDED",
        ),
        (
            "SELECT count() FROM numbers(1000000) WHERE number IN (SELECT number FROM numbers(5000)) \
             SETTINGS max_rows_in_set = 1000",
            "SET_SIZE_LIMIT_EXCEEDED",
        ),
        (
            "SELECT count() FROM numbers(10000) a JOIN numbers(5000) b ON a.number = b.number \
             SETTINGS max_rows_in_join = 1000",
            "SET_SIZE_LIMIT_EXCEEDED",
        ),
    ] {
        let e = error(&reader, sql).await;
        // The code in parentheses: TOO_MANY_ROWS is a prefix of TOO_MANY_ROWS_OR_BYTES.
        let code = format!("({code})");
        assert!(
            e.as_deref().is_some_and(|e| e.contains(&code)),
            "{sql}: {e:?}"
        );
    }
}
