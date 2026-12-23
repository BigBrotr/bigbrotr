//! The statistics questions of the query core (docs/spec/api.md#res-stats, #cut). The rows of the derived tables are
//! written by hand, each with the insert day that a job would give it, so every expected number is a sum on paper.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use bigbrotr_core::doc::{CountBy, Period};
use bigbrotr_core::policy::KindPolicy;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::{Kind, Level};
use bigbrotr_query::stats::{
    self, AuthorsAsk, DeletionsAsk, Events30d, EventsAsk, OverlapAsk, Paging, Range, RelayAsk,
    ReplicationAsk, When,
};
use bigbrotr_query::{Budget, Collect, Query, ReadError, Relays, Rest};
use bigbrotr_store::pg::rows::marked_day::{self, Locator};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use common::{ANSWER, database, done, query, query_of, query_storing, run};

/// The insert day 2026-12-09, the newest closed one.
const D: u16 = 20_796;
/// The first insert day, 2026-12-06.
const FIRST: u16 = 20_793;
const DAY: u64 = 86_400;

/// Relays by their registry number: the order of the numbers is not that of the URLs. 4 is an address of 1, 5 is
/// outside the stored set of `overlap`, 6 is known and not collected, 9 is the pseudo relay of an import.
const B: &str = "wss://b.example.com";
const A: &str = "wss://a.example.com";
const C: &str = "wss://c.example.com";
const OLD_B: &str = "wss://old.example.com";
const OUTSIDE: &str = "wss://outside.example.com";
const DORMANT: &str = "wss://dormant.example.com";

/// The tables that the job of an insert day fills, and those of the job of a month.
const DAILY: [&str; 9] = [
    "kind_day",
    "relay_day",
    "relay_kind_month",
    "replication",
    "coverage_month",
    "active_authors",
    "deletion",
    "current",
    "relay_span",
];
const MONTHLY: [&str; 4] = [
    "overlap",
    "replication_month",
    "seen_only_here",
    "author_dist",
];

async fn insert(db: &TempDb, table: &str, columns: &str, rows: &[&str]) {
    let rows: Vec<String> = rows.iter().map(|r| format!("({r})")).collect();
    let rows = rows.join(", ");
    run(
        db,
        &format!("INSERT INTO {table} ({columns}) VALUES {rows}"),
    )
    .await;
}

/// The insert day `day` ends in each of `tables`.
async fn close(db: &TempDb, tables: &[&str], day: u16) {
    for table in tables {
        done(db, table, day, "ok").await;
    }
}

/// Four insert days of a small installation, all closed.
async fn world() -> TempDb {
    let db = database().await;
    let relay = |id: u32, url: &str, network: &str| {
        format!("{id}, '{url}', '{network}', 1, now64(3), 'test'")
    };
    let relays = [
        relay(1, B, "clearnet"),
        relay(2, A, "clearnet"),
        relay(3, C, "clearnet"),
        relay(4, OLD_B, "clearnet"),
        relay(5, OUTSIDE, "clearnet"),
        relay(6, DORMANT, "clearnet"),
        relay(9, "import:one", "import"),
    ];
    insert(
        &db,
        "relays",
        "id, url, network, host, discovered_at, discovered_source",
        &relays.each_ref().map(String::as_str),
    )
    .await;
    insert(
        &db,
        "relay_state_log",
        "relay, at, to_state, alias_of, reason",
        &[
            "1, now64(3), 'active', 0, ''",
            "2, now64(3), 'active', 0, ''",
            "3, now64(3), 'active', 0, ''",
            "4, now64(3), 'alias', 1, ''",
            "5, now64(3), 'active', 0, ''",
            "6, now64(3), 'dormant', 0, 'down-7d'",
        ],
    )
    .await;
    insert(
        &db,
        "relay_canon",
        "relay, canonical, version, at, reason",
        &["4, 1, 7, now64(3), 'alias-test'"],
    )
    .await;
    run(
        &db,
        &format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()),
    )
    .await;

    let at = |day: u16| u64::from(day) * DAY;
    let hash = "ab".repeat(32);
    let config = |day: u16| {
        format!(
            "{}, unhex('{hash}'), 'all', '{{\"default\":\"full\"}}', 0",
            at(day)
        )
    };
    insert(
        &db,
        "config_log",
        "at, config_hash, provenance, levels, since",
        &[&config(FIRST)],
    )
    .await;
    insert(
        &db,
        "imports",
        "id, job, source, format, started, ended",
        &[
            &format!("3, 1, 'jsonl:one', 'jsonl', {0}, {0}", at(FIRST)),
            &format!("7, 2, 'jsonl:two', 'jsonl', {0}, {0}", at(D) + 60),
        ],
    )
    .await;

    // history asked 2026-10 to the cut of 1, 2 and 3; 3 did not cover 2026-11
    let filter = "{\"since\":1790812800,\"until\":1796860799,\"skipped\":[]}";
    for relay in 1..=3 {
        let started = at(FIRST) + 100;
        insert(
            &db,
            "sessions",
            "id, relay, access, method, filter, t_from, t_to, started, ended, status",
            &[&format!(
                "{relay}, {relay}, 'anon', 'req', '{filter}', 1790812800, 1796860800, {started}, {started}, 'ok'"
            )],
        )
        .await;
        for (month, days) in [(202_610, 31), (202_611, 30), (202_612, 9)] {
            let window = days * DAY;
            let covered = if relay == 3 && month == 202_611 {
                0
            } else {
                window
            };
            insert(
                &db,
                "coverage_month",
                "relay, month, access, method, covered_s, window_s, kinds_skipped, as_of",
                &[&format!(
                    "{relay}, {month}, 'anon', 'req', {covered}, {window}, [], {FIRST}"
                )],
            )
            .await;
        }
    }

    // 2026-11-28 is 20785, 2026-11-29 is 20786, 2030-01-01 is 21915
    insert(
        &db,
        "kind_day",
        "day, kind, ins, n, bytes, readded",
        &[
            "20727, 1, 20793, 2, 20, 0",
            "20767, 5, 20793, 3, 0, 0",
            "20767, 62, 20793, 1, 0, 0",
            "20784, 1, 20794, 0, 0, 9",
            "20785, 1, 20793, 10, 100, 0",
            "20785, 1, 20796, 5, 50, 2",
            "20785, 7, 20793, 4, 4, 0",
            "20786, 1, 20795, 6, 60, 0",
            "20790, 1, 20794, 8, 80, 0",
            "20790, 5, 20796, 2, 0, 0",
            "21915, 1, 20793, 1, 10, 0",
        ],
    )
    .await;
    insert(
        &db,
        "replication",
        "month, kind, k, ins, delta",
        &[
            "202610, 1, 1, 20793, 2",
            // four events: on 1, 1, 2 and 3 relays, and until the last day on 1, 1, 1 and 3
            "202611, 1, 1, 20793, 3",
            "202611, 1, 3, 20793, 1",
            "202611, 1, 1, 20796, -1",
            "202611, 1, 2, 20796, 1",
            "202611, 7, 2, 20793, 4",
            "202612, 1, 1, 20794, 8",
        ],
    )
    .await;
    insert(
        &db,
        "active_authors",
        "period, start, n, as_of",
        &[
            "'day', 20727, 1, 20793",
            "'day', 20785, 3, 20796",
            "'day', 20786, 2, 20795",
            "'week', 20784, 4, 20796",
            "'month', 20727, 1, 20793",
            "'month', 20758, 5, 20796",
            "'month', 20788, 2, 20796",
        ],
    )
    .await;
    insert(
        &db,
        "author_dist",
        "metric, b, authors, as_of",
        &["'gift_wrap_keys', 0, 41, 20787", "'events', 0, 6, 20787"],
    )
    .await;
    relay_rows(&db).await;
    monthly_rows(&db).await;
    close(&db, &DAILY, D).await;
    close(&db, &MONTHLY, D).await;
    db
}

/// The daily rows of the relays.
async fn relay_rows(db: &TempDb) {
    insert(
        db,
        "relay_day",
        "relay, day, ins, n, readded",
        &[
            "1, 20727, 20793, 2, 0",
            "1, 20785, 20793, 10, 0",
            "1, 20785, 20796, 5, 1",
            "1, 20790, 20794, 8, 0",
            "2, 20785, 20793, 4, 0",
            // the first and the last of the 30 days, and the days around them
            "3, 20766, 20793, 100, 0",
            "3, 20767, 20793, 7, 0",
            "3, 20796, 20796, 1, 0",
            "3, 20797, 20796, 200, 0",
            "5, 20785, 20793, 3, 0",
            "6, 20785, 20793, 9, 0",
        ],
    )
    .await;
    insert(
        db,
        "relay_kind_month",
        "relay, month, kind, ins, n",
        &[
            "1, 202610, 1, 20793, 2",
            "1, 202611, 1, 20793, 8",
            "1, 202611, 1, 20796, 5",
            "1, 202611, 7, 20793, 2",
            "1, 202612, 1, 20794, 8",
            "2, 202611, 1, 20793, 4",
            "3, 202611, 1, 20793, 7",
            "5, 202611, 1, 20793, 3",
        ],
    )
    .await;
    insert(
        db,
        "relay_span",
        "relay, first_ca, last_ca",
        &[
            "1, 1790812800, 1796256000",
            "1, 1700000000, 1790812800",
            "2, 1795824000, 1795824000",
        ],
    )
    .await;
}

/// The rows of the monthly job: 2026-10 and 2026-11, and the two values that are no month.
async fn monthly_rows(db: &TempDb) {
    let mut overlap = Vec::new();
    let mut pair = |month: u32, a: u32, b: u32, n: u64, as_of: u16| {
        overlap.push(format!("{a}, {month}, {b}, {n}, {as_of}"));
        if a != b {
            overlap.push(format!("{b}, {month}, {a}, {n}, {as_of}"));
        }
    };
    // two slices of 2026-11: 1 holds 100 events, 2 holds 80 and 3 holds 40
    for (relay, first, second) in [(1, 60, 40), (2, 50, 30), (3, 30, 10)] {
        pair(202_611, relay, relay, first, D);
        pair(202_611, relay, relay, second, D);
    }
    pair(202_611, 1, 2, 50, D);
    pair(202_611, 1, 2, 10, D);
    pair(202_611, 1, 3, 40, D);
    pair(202_610, 1, 1, 10, FIRST);
    pair(202_610, 2, 2, 5, FIRST);
    pair(202_610, 1, 2, 5, FIRST);
    pair(0, 1, 1, 900, FIRST);
    pair(1, 1, 1, 900, FIRST);
    let overlap: Vec<&str> = overlap.iter().map(String::as_str).collect();
    insert(db, "overlap", "r1, month, r2, n, as_of", &overlap).await;
    insert(
        db,
        "seen_only_here",
        "relay, month, declared, n, as_of",
        &[
            "1, 0, 'no', 900, 20793",
            "1, 202610, 'unknown', 1, 20793",
            "1, 202611, 'yes', 2, 20796",
            "1, 202611, 'yes', 1, 20796",
            "1, 202611, 'no', 3, 20796",
        ],
    )
    .await;
    insert(
        db,
        "replication_month",
        "month, kind, count_by, k, n, as_of",
        &[
            "0, 1, 'content_groups', 1, 900, 20793",
            "202610, 1, 'content_groups', 1, 2, 20793",
            "202611, 1, 'content_groups', 1, 2, 20796",
            "202611, 1, 'content_groups', 1, 1, 20796",
            "202611, 1, 'content_groups', 2, 1, 20796",
            "202611, 1, 'held_at_last_audit', 1, 77, 20796",
        ],
    )
    .await;
}

fn page(limit: u16, after: Option<&str>) -> Paging<'_> {
    Paging { limit, after }
}

const WHOLE: Paging<'static> = Paging {
    limit: 500,
    after: None,
};

fn url(text: &str) -> RelayUrl {
    canonical(text).unwrap()
}

fn doc<T: serde::Serialize>(doc: Result<T, ReadError>) -> Value {
    serde_json::to_value(doc.unwrap()).unwrap()
}

/// The type of the problem of a refusal, and its document.
fn refused<T>(answer: Result<T, ReadError>) -> (String, Value) {
    let Err(e) = answer else {
        panic!("an answer in place of a refusal");
    };
    let problem = serde_json::to_value(e.problem()).unwrap();
    let kind = problem["type"].as_str().unwrap();
    (
        kind.trim_start_matches("/docs/problems#").to_owned(),
        problem,
    )
}

/// The rows of `doc.items`, each as the values of `fields`.
fn items(doc: &Value, fields: &[&str]) -> Value {
    rows(&doc["items"], fields)
}

fn rows(list: &Value, fields: &[&str]) -> Value {
    let list = list.as_array().unwrap_or_else(|| panic!("no list: {list}"));
    list.iter()
        .map(|i| fields.iter().map(|f| i[f].clone()).collect::<Value>())
        .collect()
}

/// The day number of `YYYY-MM-DD`, by the calendar of ClickHouse.
async fn day(db: &TempDb, text: &str) -> u16 {
    let sql = format!("SELECT toUInt16(toDate('{text}'))");
    db.clickhouse().query(&sql).fetch_one().await.unwrap()
}

/// The answer to the command that ends the line `cite`, read as a shell and the CLI read it (docs/spec/cli.md#stats).
async fn repeat(db: &TempDb, q: &Query, cite: &str, page: Paging<'_>) -> Result<Value, ReadError> {
    let command = cite.rsplit(" · ").next().unwrap();
    let words = std::process::Command::new("sh")
        .args(["-c", &format!("printf '%s\\n' {command}")])
        .output()
        .unwrap();
    let words = String::from_utf8(words.stdout).unwrap();
    let mut words = words.lines().map(str::to_owned);
    assert_eq!(words.next().as_deref(), Some("bigbrotr"));
    assert_eq!(words.next().as_deref(), Some("stats"));
    let question = words.next().unwrap();
    let relay = (question == "relay").then(|| words.next().unwrap());
    let words: Vec<String> = words.collect();
    assert!(words.len().is_multiple_of(2), "{command}");
    let mut flags: BTreeMap<&str, &str> = words
        .chunks(2)
        .map(|pair| (pair[0].as_str(), pair[1].as_str()))
        .collect();

    let mut ends = [None, None];
    for (end, flag) in ends.iter_mut().zip(["--since", "--until"]) {
        if let Some(text) = flags.remove(flag) {
            let month = text.replace('-', "");
            *end = Some(match text.len() {
                7 => When::Month(month.parse().unwrap()),
                _ => When::Day(day(db, text).await),
            });
        }
    }
    let [since, until] = ends;
    let range = match flags.remove("--month") {
        Some(month) => Range::month(month.replace('-', "").parse().unwrap()),
        None => Range { since, until },
    };
    let as_of = match flags.remove("--as-of") {
        Some(text) => Some(day(db, text).await),
        None => None,
    };
    let kinds = flags.remove("--kinds").map_or(Vec::new(), |kinds| {
        kinds.split(',').map(|k| k.parse().unwrap()).collect()
    });
    let period = flags.remove("--period").map(|period| match period {
        "day" => Period::Day,
        "week" => Period::Week,
        "month" => Period::Month,
        other => panic!("{other}"),
    });
    let count_by = match flags.remove("--count-by") {
        None => CountBy::SeenAtAnyTime,
        Some("content_groups") => CountBy::ContentGroups,
        Some(other) => panic!("{other}"),
    };
    let mut relay_of = |flag| flags.remove(flag).map(url);
    let [one, a, b] = ["--relay", "--relay-a", "--relay-b"].map(&mut relay_of);
    let default = OverlapAsk::default();
    let mut overlap = OverlapAsk {
        range,
        relay: one,
        pair: a.zip(b),
        ..default
    };
    if let Some(share) = flags.remove("--group-containment") {
        overlap.group_containment = share.parse().unwrap();
    }
    if let Some(least) = flags.remove("--group-min-shared") {
        overlap.group_min_shared = least.parse().unwrap();
    }
    assert!(flags.is_empty(), "{command}: {flags:?}");
    let json = |doc| serde_json::to_value::<Value>(doc).unwrap();
    Ok(json(match question.as_str() {
        "events" => {
            let ask = EventsAsk {
                range,
                kinds,
                period,
                as_of,
            };
            doc(Ok(stats::events(q, &ask, page, ANSWER).await?))
        }
        "replication" => {
            let ask = ReplicationAsk {
                range,
                kinds,
                count_by,
                as_of,
            };
            doc(Ok(stats::replication(q, &ask, page, ANSWER).await?))
        }
        "authors" => {
            let ask = AuthorsAsk {
                range,
                period,
                as_of,
            };
            doc(Ok(stats::authors(q, &ask, page, ANSWER).await?))
        }
        "deletions" => {
            let ask = DeletionsAsk { range, as_of };
            doc(Ok(stats::deletions(q, &ask, page, ANSWER).await?))
        }
        "overlap" => doc(Ok(stats::overlap(q, &overlap, page, ANSWER).await?)),
        "relay" => {
            let ask = RelayAsk {
                url: url(&relay.unwrap()),
                range,
                as_of,
            };
            doc(Ok(stats::relay(q, &ask, ANSWER).await?))
        }
        other => panic!("{other}"),
    }))
}

/// The answer to `bigbrotr stats <command>`.
async fn ask(db: &TempDb, q: &Query, command: &str, page: Paging<'_>) -> Result<Value, ReadError> {
    repeat(db, q, &format!("bigbrotr stats {command}"), page).await
}

/// The whole answer to `bigbrotr stats <command>`.
async fn whole(db: &TempDb, q: &Query, command: &str) -> Value {
    ask(db, q, command, WHOLE)
        .await
        .unwrap_or_else(|e| panic!("{command}: {e:?}"))
}

/// A command of each question, and of its filters.
const COMMANDS: [&str; 17] = [
    "events --period day --since 2026-11-28 --until 2026-11-30 --kinds 1",
    "events --period month --month 2026-11",
    "events --period day",
    "events --period day --until 2030-01-31 --kinds 1,5,7",
    "replication --month 2026-11 --kinds 1",
    "replication",
    "replication --since 2026-11 --count-by content_groups",
    "authors --period month --since 2026-10 --until 2026-11",
    "authors --period week",
    "deletions --month 2026-11",
    "overlap --month 2026-11",
    "overlap --relay wss://old.example.com --group-containment 0.5 --group-min-shared 30",
    "overlap --month 2026-11 --relay-a wss://a.example.com --relay-b wss://b.example.com",
    "overlap --since 2026-10 --relay wss://outside.example.com",
    "relay wss://b.example.com --since 2026-10 --until 2026-11",
    "relay wss://old.example.com",
    "relay wss://dormant.example.com",
];

// Property: the command at the end of `cite` gives the same document again, whatever the filter, also after one more
// insert day for the questions kept per insert day, whose line carries `--as-of`; the line starts with the source and
// says the insert day of the cut; each document has its `meaning` and its `params`. Source of truth: a shell and the
// grammar of docs/spec/cli.md#stats read the command, not this crate; docs/spec/api.md#cut.
#[tokio::test]
async fn cite_repeats() {
    let db = world().await;
    let q = query(&db).await;
    let source =
        "observatory (npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj) · bigbrotr ";
    let mut answers = Vec::new();
    for command in COMMANDS {
        let answer = whole(&db, &q, command).await;
        let cite = answer["cite"].as_str().unwrap();
        assert!(cite.starts_with(source), "{cite}");
        assert!(cite.contains(
            " · as of insert day 2026-12-09 · map 7 · imports 3 · config abababababab · schema "
        ));
        assert_eq!(answer["cut"]["as_of"], "2026-12-09");
        assert!(answer["meaning"].as_str().unwrap().ends_with('.'));
        assert!(answer["params"].is_object());
        assert_eq!(answer.get("as_of_ms"), None);
        let again = repeat(&db, &q, cite, WHOLE).await.unwrap();
        assert_eq!(again, answer, "{command}");
        let kept = !command.starts_with("authors")
            && !command.starts_with("overlap")
            && !command.contains("--count-by");
        assert_eq!(cite.ends_with(" --as-of 2026-12-09"), kept, "{cite}");
        answers.push((command, kept, answer));
    }

    next_day(&db).await;
    for (command, kept, answer) in answers {
        let cite = answer["cite"].as_str().unwrap();
        let mut again = repeat(&db, &q, cite, WHOLE).await.unwrap();
        if !kept {
            assert_eq!(again["cut"]["as_of"], "2026-12-10", "{command}");
            continue;
        }
        assert_eq!(again["complete_to"], "2026-12-10", "{command}");
        again["complete_to"] = json!("2026-12-09");
        let mut first = answer.clone();
        for part in ["targets", "marked", "seen_on_no_other", "overlap"] {
            if first.get(part).is_some_and(|v| !v.is_null()) {
                assert_eq!(again["missing"][part], "not_kept_per_insert_day");
                assert_eq!(again[part], Value::Null);
                first[part] = Value::Null;
                first["missing"][part] = json!("not_kept_per_insert_day");
            }
        }
        if command.starts_with("relay") {
            // its denominator is that of `seen_on_no_other`
            for doc in [&mut again, &mut first] {
                doc.as_object_mut().unwrap().remove("cite");
            }
        }
        assert_eq!(again, first, "{command}");
    }
}

/// The insert day 2026-12-10 closes, with more events of the days before it.
async fn next_day(db: &TempDb) {
    insert(
        db,
        "kind_day",
        "day, kind, ins, n, bytes",
        &[
            "20785, 1, 20797, 1000, 1",
            "20758, 5, 20797, 1000, 1",
            "20760, 1, 20797, 50, 1",
        ],
    )
    .await;
    insert(
        db,
        "relay_day",
        "relay, day, ins, n",
        &["1, 20785, 20797, 1000"],
    )
    .await;
    insert(
        db,
        "relay_kind_month",
        "relay, month, kind, ins, n",
        &["1, 202611, 1, 20797, 1000"],
    )
    .await;
    insert(
        db,
        "replication",
        "month, kind, k, ins, delta",
        &["202611, 1, 1, 20797, 1000", "202611, 0, 1, 20797, 5"],
    )
    .await;
    close(db, &DAILY, D + 1).await;
    close(db, &MONTHLY, D + 1).await;
}
