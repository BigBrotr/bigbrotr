//! The anonymous reader `reader_public`: its reads, and its budget, which the engine holds with no setting from the
//! client (docs/spec/api.md#sql-limits, docs/spec/api.md#budget).

use bigbrotr_store::migrations::{CLICKHOUSE, statements};
use bigbrotr_store::testkit::TempDb;

use crate::fixture::{self, C1, E1};

/// The rows of the anonymous budget: `max_rows_to_read` of docs/spec/api.md#budget.
const BUDGET: u64 = 20_000_000;

/// The rows of `sql` as `user`, or the error. No setting goes with the statement.
async fn read(db: &TempDb, user: &str, sql: &str) -> Result<Vec<String>, String> {
    db.clickhouse_as(user)
        .query_raw(&fixture::views(db, sql))
        .fetch_all()
        .await
        .map_err(|e| e.to_string())
}

/// The rows that `EXPLAIN ESTIMATE` of `sql` counts as `user`, or the error. No setting goes with the statement.
async fn estimate(db: &TempDb, user: &str, sql: &str) -> Result<u64, String> {
    let sql = format!("EXPLAIN ESTIMATE {}", fixture::views(db, sql));
    db.clickhouse_as(user)
        .query_raw(&sql)
        .fetch_one::<(String, String, u64, u64, u64)>()
        .await
        .map(|(_, _, _, rows, _)| rows)
        .map_err(|e| e.to_string())
}

// Property: an anonymous read of a scan view and of a parametric view gives the rows that `reader` gets, though both
// set a setting in their definition and `readonly = 1` refuses one in the query: `bb.event` with one kind and a
// one-day range, and `bb.sightings_of`, whose URLs come through the relay map. Source of truth: the answer of
// `reader`, and the id and the four copies of the event that the fixture writes on that day.
#[tokio::test]
async fn public_reads_scan_views() {
    let db = TempDb::new().await;
    fixture::write(&db).await;
    let (reader, public) = (db.reader().await, db.reader_public().await);
    let day = C1 - C1 % 86_400;
    let event = format!(
        "SELECT formatRowNoNewline('TSV', *) FROM bb.event \
         WHERE kind = (SELECT any(kind) FROM bb.event_by_id(id = '{E1}')) AND created_at >= {day} \
         AND created_at < {day} + 86400 ORDER BY id"
    );
    let sightings = format!(
        "SELECT formatRowNoNewline('TSV', *) AS r FROM bb.sightings_of(id = '{E1}') ORDER BY r"
    );
    let events = read(&db, &public, &event).await.unwrap();
    assert!(events.iter().any(|r| r.starts_with(E1)), "{events:?}");
    assert_eq!(events, read(&db, &reader, &event).await.unwrap());
    let copies = read(&db, &public, &sightings).await.unwrap();
    assert_eq!(copies.len(), 4, "{copies:?}");
    assert_eq!(copies, read(&db, &reader, &sightings).await.unwrap());
}

// Property: the engine holds the anonymous budget for a statement that carries no setting. A read of exactly 20 M rows
// answers, also two at once: the budget is of a query. One row more fails with TOO_MANY_ROWS, and so does its EXPLAIN
// ESTIMATE; the limit counts the rows of the whole statement, so two subqueries of 15 M rows each fail too. A query
// over 1 GB and one over 5 s fail with the error of the limit. Source of truth: the values of docs/spec/api.md#budget,
// the row counts of the table written here, and the error codes of the engine.
#[tokio::test]
async fn public_budget_is_of_the_engine() {
    let db = TempDb::new().await;
    for sql in [
        "CREATE TABLE wide (part UInt8, n UInt8) ENGINE = MergeTree PARTITION BY part ORDER BY tuple()".to_owned(),
        format!("INSERT INTO wide SELECT number = {BUDGET}, 1 FROM numbers({BUDGET} + 1)"),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let public = db.reader_public().await;
    let at = "SELECT toString(sum(n)) FROM bigbrotr.wide WHERE part = 0";
    let over = "SELECT toString(sum(n)) FROM bigbrotr.wide";
    let (a, b) = tokio::join!(read(&db, &public, at), read(&db, &public, at));
    assert_eq!(
        [a, b],
        [Ok(vec![BUDGET.to_string()]), Ok(vec![BUDGET.to_string()])]
    );
    assert_eq!(estimate(&db, &public, at).await, Ok(BUDGET));
    let error = estimate(&db, &public, over).await;
    assert!(
        error.as_ref().is_err_and(|e| e.contains("TOO_MANY_ROWS")),
        "the estimate: {error:?}"
    );
    let halves = "SELECT toString((SELECT count() FROM numbers(15000000)) + (SELECT count() FROM numbers(15000001)))";
    for (sql, code) in [
        (over, "TOO_MANY_ROWS"),
        (halves, "TOO_MANY_ROWS"),
        // One allocation of 1.2 GB, which the engine refuses before it takes any.
        (
            "SELECT toString(length(range(materialize(toUInt64(150000000)))))",
            "MEMORY_LIMIT_EXCEEDED",
        ),
        // 2.6 s for each block of 65,409 rows: over 5 s after the second.
        (
            "SELECT toString(count()) FROM numbers(1000000) WHERE sleepEachRow(0.00004) = 0",
            "TIMEOUT_EXCEEDED",
        ),
    ] {
        let error = read(&db, &public, sql).await;
        assert!(
            error.as_ref().is_err_and(|e| e.contains(code)),
            "{sql}: {error:?}"
        );
    }
    assert_eq!(
        read(&db, &db.reader().await, over).await,
        Ok(vec![(BUDGET + 1).to_string()]),
        "the operator has no row limit"
    );
}

// Property: the anonymous reads have 8 slots, and none of the operator's. While 8 queries of `reader_public` run (each
// is held by a client that reads one row of a long answer), its ninth fails with TOO_MANY_SIMULTANEOUS_QUERIES, and
// `reader` answers; with a slot free again, `reader_public` answers. Source of truth: the 8 of
// docs/spec/api.md#budget, and system.processes read as the admin user.
#[tokio::test]
async fn public_fills_only_its_slots() {
    let db = TempDb::new().await;
    let (reader, public) = (db.reader().await, db.reader_public().await);
    let mut held = Vec::new();
    for _ in 0..8 {
        let mut rows = db
            .clickhouse_as(&public)
            .query("SELECT repeat('x', 1000) FROM numbers(90000)")
            .fetch::<String>()
            .unwrap();
        assert!(rows.next().await.unwrap().is_some());
        held.push(rows);
    }
    let ninth = read(&db, &public, "SELECT '1'").await;
    assert!(
        ninth
            .as_ref()
            .is_err_and(|e| e.contains("TOO_MANY_SIMULTANEOUS_QUERIES")),
        "{ninth:?}"
    );
    assert_eq!(
        read(&db, &reader, "SELECT '1'").await,
        Ok(vec!["1".to_owned()])
    );
    drop(held);
    loop {
        let running: u64 = db
            .clickhouse()
            .query("SELECT count() FROM system.processes WHERE user = ?")
            .bind(&public)
            .fetch_one()
            .await
            .unwrap();
        if running < 8 {
            break;
        }
    }
    assert_eq!(
        read(&db, &public, "SELECT '1'").await,
        Ok(vec!["1".to_owned()])
    );
}

// Property: the schema file gives `reader_public` the profile, the workload, the login and the grants of the
// specification, word for word but for the password and the CPU share, which `migrate` writes. Source of truth: the
// SQL block of docs/spec/api.md#sql-limits.
#[test]
fn public_reader_is_the_one_of_the_spec() {
    // A statement is one line, with no comment and no space that the engine does not need.
    let plain = |sql: &str| -> String {
        let code: Vec<&str> = sql
            .lines()
            .map(|l| l.split_once("--").map_or(l, |(code, _)| code))
            .flat_map(str::split_whitespace)
            .collect();
        code.join(" ")
    };
    let public = |sql: &str| -> Vec<String> {
        statements(sql)
            .into_iter()
            .map(plain)
            .filter(|s| {
                ["bb_public", "reader_public", "reads_public"]
                    .iter()
                    .any(|n| s.contains(n))
            })
            .map(|s| {
                s.replace("BY {password:String}", "BY '…'")
                    .replace("{public_threads:UInt64}", "7")
            })
            .collect()
    };
    let api = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/spec/api.md");
    let api = std::fs::read_to_string(api).unwrap();
    let block = api
        .split_once("<a id=\"sql-limits\"></a>")
        .and_then(|(_, rest)| rest.split_once("```sql\n"))
        .and_then(|(_, rest)| rest.split_once("```"))
        .map(|(block, _)| block)
        .unwrap();
    let file = public(CLICKHOUSE[0].sql);
    assert_eq!(file.len(), 8, "{file:#?}");
    assert_eq!(file, public(block));
}
