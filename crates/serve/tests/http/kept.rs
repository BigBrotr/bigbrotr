//! The answers that serve gives a second time (docs/spec/api.md#kept), over a socket.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bigbrotr_serve::http::{self, App, Pages};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use crate::api::answer;
use crate::common::{HOUR, access, app, installation, query, start};
use crate::recorded::{D, world};

/// A serve that keeps answers, and looks at the state of the tables for each question.
async fn keeping(db: &TempDb) -> SocketAddr {
    let reader = db.reader().await;
    let core = async || {
        let core = Box::pin(query(db, &reader)).await;
        core.keeping(Duration::ZERO)
    };
    let installation = installation(&db.postgres_url()).await;
    let app = App::public(access(), core().await, core().await, installation);
    start(Arc::new(app.limited(HOUR)), http::api(), Pages::default()).await
}

/// The document of `target`, without what its read cost and the time of its data.
async fn document(addr: SocketAddr, target: &str) -> Value {
    let answer = answer(addr, target).await;
    assert_eq!(answer.status, 200, "{target}: {}", answer.text());
    let mut doc: Value = serde_json::from_str(answer.text()).unwrap();
    for volatile in ["cost", "as_of_ms"] {
        doc.as_object_mut().unwrap().remove(volatile);
    }
    doc
}

// Property (`http::equal_questions_are_one_read`): four equal questions at one time and one after them send the
// statements of one, beside the look at the state of the tables and the time of the data; each gets the same document,
// and the last one says that it read no row but those of the look. Source of truth: the statements that ClickHouse logged
// for the same question to a serve that keeps nothing.
#[tokio::test]
async fn equal_questions_are_one_read() {
    let db = world().await;
    let plain = start(app(&db).await, http::api(), Pages::default()).await;
    let kept = keeping(&db).await;
    let targets = [
        "/v1/stats/events?month=2026-11&by=family&period=month",
        "/v1/stats/summary",
        "/v1/stats/relays/wss://r1.example?month=2026-11",
        "/v1/stats/relay-reach",
        "/v1/coverage?by=month",
        "/v1/coverage?limit=1",
    ];
    let mark = "SELECT 'the next serve'";
    let next = async || db.clickhouse().query(mark).execute().await.unwrap();
    for target in targets {
        next().await;
        let one = document(plain, target).await;
        next().await;
        let asked = || document(kept, target);
        let four = tokio::join!(asked(), asked(), asked(), asked());
        let after = asked().await;
        for doc in [four.0, four.1, four.2, four.3, after] {
            assert_eq!(doc, one, "{target}");
        }
    }
    next().await;
    let sent: Vec<String> = db
        .query_log(
            "SELECT query FROM system.query_log WHERE type != 'QueryStart' AND current_database = ? \
             AND query_kind = 'Select' AND query NOT LIKE '%query_log%' ORDER BY query_start_time_microseconds",
            targets.len() * 4 + 1,
        )
        .await;
    let of_the_answer = |sql: &&String| !sql.contains("sipHash64");
    let runs: Vec<BTreeMap<&String, usize>> = sent
        .split(|sql| sql.starts_with(mark))
        .skip(1)
        .map(|sent| {
            let mut times = BTreeMap::new();
            for sql in sent.iter().filter(of_the_answer) {
                *times.entry(sql).or_default() += 1;
            }
            times
        })
        .collect();
    let (pairs, _) = runs.as_chunks::<2>();
    assert_eq!(pairs.len(), targets.len());
    for (target, [plain, kept]) in targets.iter().zip(pairs) {
        assert!(!plain.is_empty(), "{target}");
        assert_eq!(kept, plain, "{target}");
    }
}

// Property (`http::a_new_state_is_read`): an answer stands while the state of the tables stands, and the first question
// after the job wrote a new one is read again. An answer that is a problem is kept for nobody. Source of truth: the rows
// written here, and docs/spec/statistics.md#checkpoint (the state is written after the rows).
#[tokio::test]
async fn a_new_state_is_read() {
    let db = world().await;
    let addr = keeping(&db).await;
    let run = async |sql: String| db.clickhouse().query(&sql).execute().await.unwrap();
    let target = "/v1/stats/events?month=2026-11&kinds=1&period=month";
    let events = async || document(addr, target).await["items"][0]["events"].clone();
    assert_eq!(events().await, json!(10));
    run(format!(
        "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) VALUES (20786, 1, {D}, 7, 70, 0)"
    ))
    .await;
    assert_eq!(events().await, json!(10));
    run("INSERT INTO derived_state SELECT * REPLACE (updated + 1 AS updated) FROM derived_state FINAL \
         WHERE tbl = 'kind_day'"
        .to_owned())
    .await;
    assert_eq!(events().await, json!(17));

    run("INSERT INTO derived_state SELECT * REPLACE (0 AS done_ins, updated + 2 AS updated) \
         FROM derived_state FINAL WHERE tbl = 'cited_day'"
        .to_owned())
    .await;
    let cited = async || answer(addr, "/v1/stats/cited").await.status;
    assert_eq!(cited().await, 503);
    // the state of before again, with the same time: only what was kept could still be a problem
    run(format!(
        "INSERT INTO derived_state SELECT * REPLACE ({D} AS done_ins, updated + 1 AS updated) FROM derived_state FINAL \
         WHERE tbl = 'cited_day'"
    ))
    .await;
    assert_eq!(cited().await, 200);
}
