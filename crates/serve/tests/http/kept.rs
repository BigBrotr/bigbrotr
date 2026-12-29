//! The answers that serve gives a second time (docs/spec/api.md#kept), over a socket.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::ops::RangeInclusive;
use std::time::Duration;

use bigbrotr_serve::http::{self, Pages};
use bigbrotr_store::chain::{Clock, Wall};
use bigbrotr_store::pg::rows::governor;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::testkit::ranking::{Ranked, Ranking};
use serde_json::{Value, json};

use crate::api::answer;
use crate::common::{self, app, start};
use crate::recorded::{D, id, world};

/// A serve that keeps answers, and looks at the state of the tables for each question.
async fn keeping(db: &TempDb) -> SocketAddr {
    let app = common::keeping(db, Duration::ZERO).await;
    start(app, http::api(), Pages::default()).await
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

/// The text of a statement of a read in the seconds `during`, with `now` in the place of such a second: an open session
/// has no end, so its statement has the time of the read.
fn at_now(sql: &str, during: &RangeInclusive<i64>) -> String {
    let seconds = during.clone();
    seconds.fold(sql.to_owned(), |sql, at| {
        sql.replace(&at.to_string(), "now")
    })
}

// Property (`http::equal_questions_are_one_read`): four equal questions at one time and one after them send the
// statements of one, beside the look at the state of the tables, and each gets the same document. Source of truth: the
// statements that ClickHouse logged for the same question to a serve that keeps nothing, and its document.
#[tokio::test]
async fn equal_questions_are_one_read() {
    let db = world().await;
    let plain = start(app(&db).await, http::api(), Pages::default()).await;
    let targets = [
        "/v1/stats/events?month=2026-11&by=family&period=month",
        "/v1/stats/summary",
        "/v1/stats/relays/wss://r1.example?month=2026-11",
        "/v1/stats/relay-reach",
        "/v1/stats/relay-census?by=software",
        "/v1/stats/one-group",
        "/v1/stats",
        "/v1/coverage?by=month",
        "/v1/coverage?limit=1",
    ];
    // two of them read the coverage of one month: each has a memory of its own
    let mut serves = Vec::new();
    for _ in targets {
        serves.push(keeping(&db).await);
    }
    let mark = "SELECT 'the next serve'";
    let next = async || db.clickhouse().query(mark).execute().await.unwrap();
    let second = || Wall.now_ms() / 1_000;
    let mut spans = Vec::new();
    for (target, kept) in targets.into_iter().zip(serves) {
        let from = second();
        next().await;
        let one = document(plain, target).await;
        next().await;
        let asked = || document(kept, target);
        let four = tokio::join!(asked(), asked(), asked(), asked());
        let after = asked().await;
        for doc in [four.0, four.1, four.2, four.3, after] {
            assert_eq!(doc, one, "{target}");
        }
        spans.push(from..=second());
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
    let runs: Vec<&[String]> = sent.split(|sql| sql.starts_with(mark)).skip(1).collect();
    let (pairs, _) = runs.as_chunks::<2>();
    assert_eq!(pairs.len(), targets.len());
    for ((target, during), pair) in targets.iter().zip(&spans).zip(pairs) {
        let [plain, kept] = pair.map(|sent| {
            let mut times: BTreeMap<String, usize> = BTreeMap::new();
            for sql in sent.iter().filter(of_the_answer) {
                *times.entry(at_now(sql, during)).or_default() += 1;
            }
            times
        });
        assert!(!plain.is_empty(), "{target}");
        assert_eq!(kept, plain, "{target}");
    }
}

// Property (`http::questions_share_their_coverage`): three questions about one month, which are three answers, read what says
// how much of that month the relays gave once, and each has it as a serve that keeps nothing gives it. Source of truth: the
// statements that ClickHouse logged, those that read the weights of the relays, and the documents of the other serve.
#[tokio::test]
async fn questions_share_their_coverage() {
    let db = world().await;
    let plain = start(app(&db).await, http::api(), Pages::default()).await;
    let kept = keeping(&db).await;
    let targets = [
        "/v1/stats/events?month=2026-11&by=family&period=month",
        "/v1/stats/events?month=2026-11&by=kind&period=month",
        "/v1/stats/events?month=2026-11&by=all&period=month",
    ];
    let mark = "SELECT 'the next serve'";
    for addr in [plain, kept] {
        db.clickhouse().query(mark).execute().await.unwrap();
        for target in targets {
            let doc = document(addr, target).await;
            assert_eq!(doc["coverage"][0]["month"], "2026-11", "{target}: {doc}");
            assert_eq!(doc, document(plain, target).await, "{target}");
        }
    }
    let sent: Vec<String> = db
        .query_log(
            "SELECT query FROM system.query_log WHERE type != 'QueryStart' AND current_database = ? \
             AND query_kind = 'Select' AND query NOT LIKE '%query_log%' ORDER BY query_start_time_microseconds",
            targets.len() * 2 + 2,
        )
        .await;
    let reads: Vec<usize> = sent
        .split(|sql| sql.starts_with(mark))
        .skip(1)
        .map(|sent| {
            sent.iter()
                .filter(|sql| sql.contains("weights_from"))
                .count()
        })
        .collect();
    // each document of the first half was asked twice of the serve that keeps nothing, and those of the second one once
    assert_eq!(reads, [6, 3 + 1]);
}

// Property (`http::history_is_read_once_a_tick`): between two ticks of collect the sessions of one relay are read once for
// its page and for the coverage, and those of every relay once for the list, whoever asks and one after the other. A new
// tick is read again, and so is the end of the ticks, so nobody reads "asking" of a collect that stopped. Source of truth:
// docs/spec/api.md#kept, the statements that ClickHouse logged, and the rows written here.
#[tokio::test]
async fn history_is_read_once_a_tick() {
    let db = world().await;
    let addr = keeping(&db).await;
    let asking = "INSERT INTO relay_status (relay, at, socket, attempts, history) \
                  VALUES (1, now(), 'connected', 0, 'asking') \
                  ON CONFLICT (relay) DO UPDATE SET history = EXCLUDED.history";
    assert_eq!(db.postgres().execute(asking, &[]).await.unwrap(), 1);
    let targets = [
        ("/v1/coverage?limit=1", "/items/0/history"),
        ("/v1/relays/wss/r1.example", "/collection/history"),
        ("/v1/relays?relay=wss://r1.example", "/items/0/history"),
    ];
    let mark = "SELECT 'the next tick'";
    // a tick later than now does not grow old while the test runs
    let later = Wall.now_ms() + 3_600_000;
    let ticks = [(0, false), (10_000, false), (10_000, true)];
    for (after, stopped) in ticks {
        let at_ms = later + after;
        let mut row = common::tick();
        row.stages = json!({ "collect": { "at_ms": at_ms, "stopped": stopped } });
        governor::upsert(db.postgres(), &row).await.unwrap();
        db.clickhouse().query(mark).execute().await.unwrap();
        for (target, at) in [targets, targets].concat() {
            let doc = document(addr, target).await;
            let Some(history) = doc.pointer(at) else {
                panic!("{target} has no {at}: {doc}");
            };
            let state = if stopped { "stopped" } else { "asking" };
            assert_eq!(
                (&history["state"], &history["state_ms"]),
                (&json!(state), &json!(at_ms)),
                "{target}"
            );
        }
    }
    let sent: Vec<String> = db
        .query_log(
            "SELECT query FROM system.query_log WHERE type != 'QueryStart' AND current_database = ? \
             AND (query LIKE '% AS audited %.sessions FINAL%' OR query LIKE 'SELECT \\'the next tick%') \
             AND query NOT LIKE '%query_log%' ORDER BY query_start_time_microseconds",
            ticks.len() * 3,
        )
        .await;
    let reads = sent.split(|sql| sql.starts_with(mark)).skip(1);
    assert_eq!(reads.map(<[String]>::len).collect::<Vec<_>>(), [2, 2, 2]);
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

    run(
        "INSERT INTO derived_state SELECT * REPLACE (0 AS done_ins, updated + 2 AS updated) \
         FROM derived_state FINAL WHERE tbl = 'id_checks'"
            .to_owned(),
    )
    .await;
    let checks = async || answer(addr, "/v1/stats/spot-checks").await.status;
    assert_eq!(checks().await, 503);
    // the state of before again, with the same time: only what was kept could still be a problem
    run(format!(
        "INSERT INTO derived_state SELECT * REPLACE ({D} AS done_ins, updated + 1 AS updated) FROM derived_state FINAL \
         WHERE tbl = 'id_checks'"
    ))
    .await;
    assert_eq!(checks().await, 200);
}

// Property (`http::the_answers_stay_without_the_turns`): while PostgreSQL does not give the turns of the headlines, an
// answer that needs none of them stands as before, and goes with a new state of the tables. Source of truth: the rows
// written here, and docs/spec/api.md#kept.
#[tokio::test]
async fn the_answers_stay_without_the_turns() {
    let db = world().await;
    let addr = keeping(&db).await;
    let run = async |sql: String| db.clickhouse().query(&sql).execute().await.unwrap();
    let gone = "ALTER TABLE job RENAME TO job_gone";
    db.postgres().batch_execute(gone).await.unwrap();
    assert_eq!(answer(addr, "/v1/stats/summary").await.status, 503);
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
}

// Property (`http::a_removed_event_is_gone`): no reader gets an event, or the key of a person, from memory after its
// removal, though no state of a table changes with it; an author whom a `prune --author` takes is in no answer from the
// start of the action on, not among the authors and not in their number. Source of truth: the event 1 and the author of
// the world, docs/spec/data.md#prune (its rows are hidden at once) and #stays-removed.
#[tokio::test]
async fn a_removed_event_is_gone() {
    let db = world().await;
    let addr = keeping(&db).await;
    let event = async || {
        let doc = document(addr, "/v1/stats/cited?reference=reply").await;
        doc["items"][0]["event"].clone()
    };
    assert!(event().await.is_object());
    let authors = async || {
        let doc = document(addr, "/v1/stats/selective-absence").await;
        let items = doc["items"].as_array().unwrap().iter();
        let told = items.map(|item| item["authors_standing_out"].as_u64().unwrap());
        (doc["authors"].as_array().unwrap().clone(), told.sum())
    };
    let (cells, told): (Vec<Value>, u64) = authors().await;
    assert_eq!((cells.len(), told), (1, 1));
    let receivers = async || {
        let doc = document(addr, "/v1/stats/zaps?target_type=p").await;
        // the month stays for its receipts without their tags, with no target
        let items = doc["items"].as_array().unwrap().iter();
        items.filter(|item| item["target"].is_string()).count()
    };
    assert_eq!(receivers().await, 1);
    for gone in [
        format!("DELETE FROM events WHERE id = unhex('{}')", id(1)),
        format!(
            "INSERT INTO prune_log VALUES (1, now64(3), 'author', '{}', ['events'], 'running', 0, 0, now64(3))",
            cells[0]["author"]
        ),
        "DELETE FROM zap_month WHERE true".to_owned(),
    ] {
        db.clickhouse().query(&gone).execute().await.unwrap();
    }
    assert_eq!(event().await, Value::Null);
    assert_eq!(authors().await, (Vec::new(), 0));
    assert_eq!(receivers().await, 0);
}

// Property (`http::a_new_headline_is_read`): an answer that came between the last table of a day and the turn of a
// headline goes with that turn: with its first row of the day, with a second one, and with a turn that gave no row,
// after which the name is missing no more. Source of truth: docs/spec/statistics.md#headline-log, the rows and the
// marks written here.
#[tokio::test]
async fn a_new_headline_is_read() {
    let db = world().await;
    let addr = keeping(&db).await;
    let run = async |sql: String| db.clickhouse().query(&sql).execute().await.unwrap();
    let summary = async || document(addr, "/v1/stats/summary").await;
    // the job marks a name after its rows
    let turn = async |written: &[&str]| {
        let mark = json!({ "day": D + 1, "written": written });
        let sql = format!(
            "DELETE FROM job WHERE name = 'headline'; INSERT INTO job (name, state, checkpoint) \
             VALUES ('headline', 'running', '{mark}')"
        );
        db.postgres().batch_execute(&sql).await.unwrap();
    };
    let headline = async |name: &str| {
        run(format!(
            "INSERT INTO headline_log (insert_day, name, start, value, relays_covered, relays_collected, low_coverage, at) \
             VALUES ({D} + 1, '{name}', {D} + 1, 5, 0, 0, 0, now64(3))"
        ))
        .await;
    };
    run(format!(
        "INSERT INTO derived_state SELECT * REPLACE ({D} + 1 AS done_ins, updated + 1 AS updated) FROM derived_state FINAL"
    ))
    .await;
    assert_eq!(summary().await["complete_to"], json!("2026-12-09"));
    headline("events_day").await;
    turn(&["events_day"]).await;
    let first = summary().await;
    assert_eq!(first["complete_to"], json!("2026-12-10"));
    assert_eq!(first["missing"]["authors_day"], json!("not_yet"));
    headline("authors_day").await;
    turn(&["events_day", "authors_day"]).await;
    let second = summary().await;
    assert_eq!(second["missing"]["authors_day"], Value::Null);
    assert_eq!(second["missing"]["authors_note_month"], json!("not_yet"));
    turn(&["events_day", "authors_day", "authors_note_month"]).await;
    assert_eq!(
        summary().await["missing"]["authors_note_month"],
        Value::Null
    );
}

// Property: counts of several filters that are asked at one time are each the length of the list of its own filter, also
// where two callers share one read. Source of truth: `matching` of the list of the same filter, and the checks of the write
// probe written here: two relays took the event, and one refused it.
#[tokio::test]
async fn the_count_of_each_filter_is_its_list_at_one_time() {
    let db = world().await;
    let addr = keeping(&db).await;
    let probes = "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, reason, probe_event) \
                  SELECT 'write', number, number, now64(3) - toIntervalMinute(5), 1, 1, 1, \
                         if(number = 3, 'fail', 'ok'), if(number = 3, 'blocked', ''), SHA256('probe') FROM numbers(1, 3)";
    db.clickhouse().query(probes).execute().await.unwrap();
    let count = async |filter: &str| {
        let doc = document(addr, &format!("/v1/relays/count?scope=known&{filter}")).await;
        doc["total"].as_u64().unwrap()
    };
    let list = async |filter: &str| {
        let doc = document(addr, &format!("/v1/relays?scope=known&{filter}")).await;
        doc["matching"].as_u64().unwrap()
    };
    let (took, refused) = ("writes=accepted", "writes=refused");
    let (both, one) = ("writes=accepted,refused", "network=clearnet");
    let counts = tokio::join!(
        count(took),
        count(refused),
        count(both),
        count(one),
        count(took),
        count(refused)
    );
    assert_eq!((counts.0, counts.1, counts.2), (2, 1, 3));
    assert_eq!((counts.4, counts.5), (counts.0, counts.1));
    assert!(counts.3 > 3);
    for (filter, count) in [
        (took, counts.0),
        (refused, counts.1),
        (both, counts.2),
        (one, counts.3),
    ] {
        assert_eq!(list(filter).await, count, "{filter}");
    }
}

// Property (`http::the_answers_stay_without_postgres`): with PostgreSQL gone, as while its container restarts, a question
// whose numbers are in ClickHouse alone is answered as before, but for `failed`: nobody can say then whether a run failed,
// so the key is absent, and never `null`. The summary, which needs the turns of the headlines, is not answered. Source of
// truth: the answers of before, docs/spec/api.md#res-stats.
#[tokio::test]
async fn the_answers_stay_without_postgres() {
    let db = world().await;
    let addr = start(app(&db).await, http::api(), Pages::default()).await;
    let targets = [
        "/v1/stats/events?month=2026-11&kinds=1&period=month",
        "/v1/stats/overlap",
        "/v1/stats/replication",
        "/v1/stats/authors",
        "/v1/stats",
        "/v1/rank",
    ];
    let key = |n| Ranked {
        pubkey: [n; 32],
        score: 0.3,
        rank: 100,
    };
    let run = Ranking::of(1, vec![key(1), key(2)], vec![([1; 32], [2; 32])]);
    run.write(&db).await;
    let maintain = "INSERT INTO role_status (role, at, state, since, fields) \
                    VALUES ('maintain', now(), 'running', now(), '{\"failed\": []}')";
    db.postgres().batch_execute(maintain).await.unwrap();
    let mut before = Vec::new();
    for target in targets {
        before.push(document(addr, target).await);
    }
    let name = db.name();
    let gone = format!(
        "UPDATE pg_database SET datallowconn = false WHERE datname = '{name}'; \
         SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{name}' AND pid != pg_backend_pid()"
    );
    db.postgres().batch_execute(&gone).await.unwrap();
    assert_eq!(answer(addr, "/v1/stats/summary").await.status, 503);
    for (target, mut before) in targets.into_iter().zip(before) {
        let failed = before.as_object_mut().unwrap().remove("failed");
        assert_eq!(
            failed,
            (target != "/v1/stats").then_some(Value::Null),
            "{target}"
        );
        assert_eq!(document(addr, target).await, before, "{target}");
    }
}
