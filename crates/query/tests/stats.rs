//! The statistics questions of the query core (docs/spec/api.md#res-stats, #cut). The rows of the derived tables are
//! written by hand, each with the insert day that a job would give it, so every expected number is a sum on paper.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;
#[path = "stats/rules.rs"]
mod rules;
#[path = "stats/absence.rs"]
mod stats_absence;
#[path = "stats/analytics.rs"]
mod stats_analytics;
#[path = "stats/index.rs"]
mod stats_index;
#[path = "stats/reach.rs"]
mod stats_reach;
#[path = "stats/relays.rs"]
mod stats_relays;
#[path = "stats/summary.rs"]
mod stats_summary;
#[path = "stats/zaps.rs"]
mod stats_zaps;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::{By, Compare, CountBy, Headline, Only, Period, Reference};
use bigbrotr_core::kinds::Family;
use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::{Kind, Level, unix_ms};
use bigbrotr_query::stats::{
    self, ArrivalSpreadAsk, AuthorVolumeAsk, AuthorsAsk, CitedAsk, DelayAsk, DeletionComplianceAsk,
    DeletionsAsk, EventsAsk, GroupsAsk, NoHolderLeftAsk, OneGroupAsk, OverlapAsk, Paging, Range,
    RelayAsk, RelayCensusAsk, RelayReachAsk, ReplicationAsk, SelectiveAbsenceAsk, Since, Sort,
    SpotChecksAsk, SummaryAsk, When, Zapped, ZapsAsk,
};
use bigbrotr_query::{Budget, By as CoverageBy, Collect, CoverageFilter, Query, ReadError, Relays};
use bigbrotr_store::locator::Locator;
use bigbrotr_store::migrations::Target;
use bigbrotr_store::ops::prune::{self, Action};
use bigbrotr_store::testkit::ranking::{Ranked, Ranking};
use bigbrotr_store::testkit::{self, TempDb};
use futures_util::future::join_all;
use serde_json::{Value, json};

use common::{ANSWER, anonymous, database, done, query, query_of, query_storing, run};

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

/// The tables that the job of an insert day fills, `relay_reach` and `relay_census_day` by the days of the census, and
/// those of the job of a month.
const DAILY: [&str; 21] = [
    "kind_day",
    "cited_day",
    "seen_day",
    "relay_day",
    "relay_kind_month",
    "replication",
    "coverage_month",
    "active_authors",
    "deletion",
    "deletion_log",
    "current",
    "relay_span",
    "delay_first",
    "relay_lag",
    "relay_removal_month",
    "arrival_spread",
    "id_checks",
    "relay_reach",
    "relay_census_day",
    "zap_month",
    "zap_signer_month",
];
const MONTHLY: [&str; 11] = [
    "holder_month",
    "overlap",
    "replication_month",
    "seen_only_here",
    "author_dist",
    "author_volume_month",
    "deletion_compliance",
    "no_holder_left",
    "selective_absence",
    "selective_absence_author",
    "author_cohort",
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

/// The headlines of the day `D` that had their turn, as the job marks them.
async fn turns(db: &TempDb, names: &[Headline]) {
    let names = names.iter().map(|name| name.as_str());
    let mark = json!({ "day": D, "written": names.collect::<Vec<_>>() });
    let sql =
        "INSERT INTO job (name, state, checkpoint) VALUES ('headline', 'done', $1::text::jsonb)";
    let written = db.postgres().execute(sql, &[&mark.to_string()]).await;
    assert_eq!(written.unwrap(), 1);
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
        // a run writes `meta_kinds` with its row, `[]` while it has stored no event at `meta`
        "id, job, source, format, started, ended, meta_kinds",
        &[
            &format!("3, 1, 'jsonl:one', 'jsonl', {0}, {0}, []", at(FIRST)),
            &format!("7, 2, 'jsonl:two', 'jsonl', {0}, {0}, []", at(D + 1) + 60),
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

    let cited = |ins: u16, reference: &str, id: &str, n: &str| {
        format!("{ins}, '{reference}', unhex(repeat('{id}', 32)), {n}")
    };
    insert(
        &db,
        "cited_day",
        "ins, ref, target, authors, replies, quotes, reactions, reposts, zaps",
        &[
            &cited(D, "any", "c1", "5, 5, 1, 0, 0, 0"),
            &cited(D, "any", "c2", "9, 2, 0, 8, 1, 0"),
            &cited(D, "any", "c3", "5, 0, 0, 0, 0, 5"),
            &cited(D, "reply", "c1", "5, 5, 1, 0, 0, 0"),
            &cited(D, "reply", "c2", "2, 2, 0, 8, 1, 0"),
            &cited(D - 1, "any", "c1", "1, 0, 0, 1, 0, 0"),
        ],
    )
    .await;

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
    // the same events by insert day and month
    insert(
        &db,
        "seen_day",
        "ins, month, events",
        &[
            "20793, 20727, 2",
            "20793, 20758, 18",
            "20793, 21915, 1",
            "20794, 20788, 8",
            "20795, 20758, 6",
            "20796, 20758, 5",
            "20796, 20788, 2",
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
        &["'one_time_keys', 0, 41, 20787", "'events', 0, 6, 20787"],
    )
    .await;
    insert(
        &db,
        "author_cohort",
        "class, month, key, authors, as_of",
        &[
            "'days', '2026-11-01', '1', 2, 20787",
            "'days', '2026-11-01', '2-3', 2, 20787",
            "'days', '2026-11-01', '16+', 1, 20787",
            "'flow', '2026-11-01', 'new', 5, 20787",
        ],
    )
    .await;
    relay_rows(&db).await;
    monthly_rows(&db).await;
    delay_rows(&db).await;
    volume_rows(&db).await;
    stats_analytics::fill(&db).await;
    stats_reach::fill(&db).await;
    stats_relays::fill(&db).await;
    stats_absence::fill(&db).await;
    stats_zaps::fill(&db).await;
    insert(
        &db,
        "deletion_log",
        "insert_day, at",
        &["20796, '2026-12-10 00:20:00.000'"],
    )
    .await;
    close(&db, &DAILY, D).await;
    close(&db, &MONTHLY, D).await;
    db
}

/// The daily rows of the relays.
/// The first live arrivals of 14 of the 21 kind 1 events of 2026-11, two of its kind 7 events, and all of 2026-12.
async fn delay_rows(db: &TempDb) {
    insert(
        db,
        "delay_first",
        "month, kind, b, late, ins, n",
        &[
            "202611, 1, -1, 'no', 20793, 1",
            "202611, 1, 0, 'no', 20793, 3",
            "202611, 1, 1, 'no', 20795, 4",
            "202611, 1, 13, 'sync', 20796, 5",
            "202611, 1, 13, 'unclassified', 20796, 1",
            "202611, 7, 3, 'no', 20793, 2",
            "202612, 1, 2, 'no', 20794, 8",
        ],
    )
    .await;
}

/// The authors of 2026-10 and of 2026-11. In 2026-11 one signed three notes of kind 1 and one of kind 30023, one a note
/// and two reactions, one a reaction. The job wrote the group `all` in two slices of the authors.
async fn volume_rows(db: &TempDb) {
    insert(
        db,
        "author_volume_month",
        "month, scope, kind, label, b, authors, events, in_no_other, top, as_of",
        &[
            "'2026-10-01', 'all', 0, '', 0, 1, 2, 1, [2], 20793",
            "'2026-10-01', 'all', 0, '', 2, 1, 2, 1, [], 20793",
            "'2026-10-01', 'family', 0, 'note', 0, 1, 2, 1, [2], 20793",
            "'2026-10-01', 'family', 0, 'note', 2, 1, 2, 1, [], 20793",
            "'2026-11-01', 'all', 0, '', 0, 2, 7, 2, [4, 3], 20796",
            "'2026-11-01', 'all', 0, '', 0, 1, 1, 1, [1], 20796",
            "'2026-11-01', 'all', 0, '', 3, 1, 4, 1, [], 20796",
            "'2026-11-01', 'all', 0, '', 2, 1, 3, 1, [], 20796",
            "'2026-11-01', 'all', 0, '', 1, 1, 1, 1, [], 20796",
            "'2026-11-01', 'family', 0, 'note', 0, 2, 5, 1, [4, 1], 20796",
            "'2026-11-01', 'family', 0, 'note', 1, 1, 1, 0, [], 20796",
            "'2026-11-01', 'family', 0, 'note', 3, 1, 4, 1, [], 20796",
            "'2026-11-01', 'family', 0, 'reaction', 0, 2, 3, 1, [2, 1], 20796",
            "'2026-11-01', 'family', 0, 'reaction', 1, 1, 1, 1, [], 20796",
            "'2026-11-01', 'family', 0, 'reaction', 2, 1, 2, 0, [], 20796",
            "'2026-11-01', 'nip', 0, '10', 0, 2, 4, 0, [3, 1], 20796",
            "'2026-11-01', 'nip', 0, '10', 1, 1, 1, 0, [], 20796",
            "'2026-11-01', 'nip', 0, '10', 2, 1, 3, 0, [], 20796",
            "'2026-11-01', 'kind', 1, '', 0, 2, 4, 0, [3, 1], 20796",
            "'2026-11-01', 'kind', 1, '', 1, 1, 1, 0, [], 20796",
            "'2026-11-01', 'kind', 1, '', 2, 1, 3, 0, [], 20796",
            "'2026-11-01', 'kind', 30023, '', 0, 1, 1, 0, [1], 20796",
            "'2026-11-01', 'kind', 30023, '', 1, 1, 1, 0, [], 20796",
            "'2026-11-01', 'kind', 7, '', 0, 2, 3, 1, [2, 1], 20796",
            "'2026-11-01', 'kind', 7, '', 1, 1, 1, 1, [], 20796",
            "'2026-11-01', 'kind', 7, '', 2, 1, 2, 0, [], 20796",
        ],
    )
    .await;
}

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

fn doc_of<T: serde::Serialize>(answer: Result<T, ReadError>) -> Value {
    without_cost(serde_json::to_value(answer.unwrap()).unwrap())
}

/// `testkit::without_cost` for a document with a path of its own; the index has none.
fn without_cost(doc: Value) -> Value {
    if doc.get("plan").is_some() {
        return testkit::without_cost(doc);
    }
    assert_eq!(doc.get("cost"), None, "{doc}");
    doc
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

    let is_all = flags.get("--since") == Some(&"all");
    if is_all {
        flags.remove("--since");
    }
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
    let since = match since {
        Some(since) => Since::At(since),
        None if is_all => Since::All,
        None => Since::Recent,
    };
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
    // the facts of the relays, which are no groups of kinds
    let of_relays = matches!(question.as_str(), "relay-census" | "one-group");
    let fact = of_relays.then(|| flags.remove("--by")).flatten();
    let scope = flags.remove("--scope");
    let by = flags.remove("--by").map_or(By::Kind, |by| {
        serde_json::from_value(json!(by)).unwrap_or_else(|e| panic!("{by}: {e}"))
    });
    let families = flags.remove("--family").map_or(Vec::new(), |words| {
        let family = |word: &str| -> Family { serde_json::from_value(json!(word)).unwrap() };
        words.split(',').map(family).collect()
    });
    let order = flags.remove("--sort");
    let compare = flags.remove("--compare");
    let compare: Option<Compare> = compare.map(|word| serde_json::from_value(json!(word)).unwrap());
    let sort = match order {
        Some("events") => Sort::Events,
        _ => Sort::Start,
    };
    let groups = GroupsAsk {
        by,
        kinds: kinds.clone(),
        families,
    };
    let only = flags.remove("--only").map(|word| {
        assert_eq!(word, "stored");
        Only::Stored
    });
    let reference = flags.remove("--reference").unwrap_or("any");
    let reference: Reference = serde_json::from_value(json!(reference)).unwrap();
    let count_by = match flags.remove("--count-by") {
        None => CountBy::SeenAtAnyTime,
        Some("content_groups") => CountBy::ContentGroups,
        Some("held_at_last_audit") => CountBy::HeldAtLastAudit,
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
    overlap.sort = sort;
    overlap.largest = flags.remove("--largest").map(|n| n.parse().unwrap());
    if let Some(share) = flags.remove("--group-containment") {
        overlap.group_containment = share.parse().unwrap();
    }
    if let Some(least) = flags.remove("--group-min-shared") {
        overlap.group_min_shared = least.parse().unwrap();
    }
    let share = |text: &str| text.parse::<f64>().unwrap();
    let [author_share, relay_share] =
        ["--author-share", "--relay-share"].map(|flag| flags.remove(flag).map(share));
    let count = |text: &str| text.parse::<u64>().unwrap();
    let [min_answers, days, min_checks] =
        ["--min-answers", "--days", "--min-checks"].map(|flag| flags.remove(flag).map(count));
    let network = flags
        .remove("--network")
        .map(|word| serde_json::from_value(json!(word)).unwrap());
    let target_type = flags
        .remove("--target-type")
        .map(|word| serde_json::from_value(json!(word)).unwrap());
    let target = flags.remove("--target").map(|t| Zapped::parse(t).unwrap());
    assert!(flags.is_empty(), "{command}: {flags:?}");
    let answer = match question.as_str() {
        "events" => {
            let ask = EventsAsk {
                range,
                groups,
                sort,
                period,
                compare,
                as_of,
                without_disk: false,
            };
            serde_json::to_value(stats::events(q, &ask, page, ANSWER).await?)
        }
        "author-volume" => {
            let ask = AuthorVolumeAsk {
                range,
                groups,
                sort,
                compare,
                as_of,
            };
            serde_json::to_value(stats::author_volume(q, &ask, page, ANSWER).await?)
        }
        "delay" => {
            let ask = DelayAsk {
                range,
                kinds,
                sort,
                as_of,
            };
            serde_json::to_value(stats::delay(q, &ask, page, ANSWER).await?)
        }
        "replication" => {
            let ask = ReplicationAsk {
                range,
                kinds,
                count_by,
                sort,
                compare,
                as_of,
            };
            serde_json::to_value(stats::replication(q, &ask, page, ANSWER).await?)
        }
        "authors" => {
            let ask = AuthorsAsk {
                range,
                period,
                compare,
                as_of,
            };
            serde_json::to_value(stats::authors(q, &ask, page, ANSWER).await?)
        }
        "cited" => {
            let ask = CitedAsk {
                reference,
                only,
                as_of,
            };
            serde_json::to_value(stats::cited(q, &ask, page, ANSWER).await?)
        }
        "deletions" => {
            let ask = DeletionsAsk {
                range,
                compare,
                as_of,
            };
            serde_json::to_value(stats::deletions(q, &ask, page, ANSWER).await?)
        }
        "arrival-spread" => {
            let ask = ArrivalSpreadAsk {
                range,
                kinds,
                sort,
                as_of,
            };
            serde_json::to_value(stats::arrival_spread(q, &ask, page, ANSWER).await?)
        }
        "spot-checks" => {
            let start = SpotChecksAsk::default();
            let sort = order.map(|word| serde_json::from_value(json!(word)).unwrap());
            let ask = SpotChecksAsk {
                range,
                relay: overlap.relay,
                min_answers: min_answers.unwrap_or(start.min_answers),
                sort: sort.unwrap_or_default(),
                as_of,
            };
            serde_json::to_value(stats::spot_checks(q, &ask, page, ANSWER).await?)
        }
        "deletion-compliance" => {
            let ask = DeletionComplianceAsk {
                range,
                relay: overlap.relay,
                kinds,
                sort,
                as_of,
            };
            serde_json::to_value(stats::deletion_compliance(q, &ask, page, ANSWER).await?)
        }
        "no-holder-left" => {
            let ask = NoHolderLeftAsk {
                range,
                kinds,
                sort,
                as_of,
            };
            serde_json::to_value(stats::no_holder_left(q, &ask, page, ANSWER).await?)
        }
        "selective-absence" => {
            let start = SelectiveAbsenceAsk::default();
            let ask = SelectiveAbsenceAsk {
                range,
                relay: overlap.relay,
                kinds,
                author_share: author_share.unwrap_or(start.author_share),
                relay_share: relay_share.unwrap_or(start.relay_share),
                sort,
                as_of,
            };
            serde_json::to_value(stats::selective_absence(q, &ask, page, ANSWER).await?)
        }
        "relay-reach" => {
            let start = RelayReachAsk::default();
            let ask = RelayReachAsk {
                days: days.unwrap_or(start.days),
                min_checks: min_checks.unwrap_or(start.min_checks),
                network,
                relay: overlap.relay,
                as_of,
            };
            serde_json::to_value(stats::relay_reach(q, &ask, page, ANSWER).await?)
        }
        "relay-census" => {
            let ask = RelayCensusAsk {
                range,
                by: fact.map_or_else(Default::default, |word| {
                    serde_json::from_value(json!(word)).unwrap()
                }),
                scope: scope.map_or_else(Default::default, |word| {
                    serde_json::from_value(json!(word)).unwrap()
                }),
                as_of,
            };
            serde_json::to_value(stats::relay_census(q, &ask, page, ANSWER).await?)
        }
        "one-group" => {
            let by = fact.map(|word| serde_json::from_value(json!(word)).unwrap());
            let ask = OneGroupAsk { range, by, as_of };
            serde_json::to_value(stats::one_group(q, &ask, page, ANSWER).await?)
        }
        "zaps" => {
            let ask = ZapsAsk {
                range,
                target_type,
                target,
                as_of,
            };
            serde_json::to_value(stats::zaps(q, &ask, page, ANSWER).await?)
        }
        "overlap" => {
            overlap.as_of = as_of;
            serde_json::to_value(stats::overlap(q, &overlap, page, ANSWER).await?)
        }
        "relay" => {
            let url = url(&relay.unwrap());
            let ask = RelayAsk { url, range, as_of };
            serde_json::to_value(stats::relay(q, &ask, ANSWER).await?)
        }
        other => panic!("{other}"),
    };
    Ok(without_cost(answer.unwrap()))
}

/// The answer to `bigbrotr stats <command>`.
async fn ask(db: &TempDb, q: &Query, command: &str, page: Paging<'_>) -> Result<Value, ReadError> {
    let answer = repeat(db, q, &format!("bigbrotr stats {command}"), page).await;
    answer.as_ref().ok().into_iter().for_each(rules::hold);
    answer
}

/// The whole answer to `bigbrotr stats <command>`.
async fn whole(db: &TempDb, q: &Query, command: &str) -> Value {
    ask(db, q, command, WHOLE)
        .await
        .unwrap_or_else(|e| panic!("{command}: {e:?}"))
}

/// A command of each question, and of its filters.
const COMMANDS: [&str; 62] = [
    "events --period day --since 2026-11-28 --until 2026-11-30 --kinds 1",
    "events --period month --month 2026-11",
    "events --period day",
    "events --period day --until 2030-01-31 --kinds 1,5,7",
    "events --period month --month 2026-11 --family note,reaction --sort events",
    "events --period month --by nip",
    "events --period day --by family --until 2026-12-31",
    "author-volume --month 2026-11 --kinds 1,7 --sort events",
    "author-volume --by family",
    "author-volume --month 2026-11 --by all",
    "delay --month 2026-11 --kinds 1",
    "delay",
    "delay --month 2026-11 --sort events",
    "replication --month 2026-11 --kinds 1",
    "replication --month 2026-11 --count-by content_groups --sort events",
    "replication",
    "replication --since 2026-11 --count-by content_groups",
    "replication --count-by held_at_last_audit",
    "authors --period month --since 2026-10 --until 2026-11",
    "authors --period week",
    "cited",
    "cited --reference reply",
    "deletions --month 2026-11",
    "events --period month --month 2026-11 --compare previous",
    "authors --period day --since 2026-11-28 --compare year",
    "replication --month 2026-11 --count-by content_groups --compare previous",
    "deletions --month 2026-11 --compare previous",
    "overlap --month 2026-11",
    "overlap --relay wss://old.example.com --group-containment 0.5 --group-min-shared 30",
    "overlap --month 2026-11 --relay-a wss://a.example.com --relay-b wss://b.example.com",
    "overlap --relay-a wss://a.example.com --relay-b wss://b.example.com",
    "overlap --since 2026-10 --relay wss://outside.example.com",
    "overlap --month 2026-11 --largest 2 --sort events",
    "relay wss://b.example.com --since 2026-10 --until 2026-11",
    "relay wss://old.example.com",
    "relay wss://dormant.example.com",
    "arrival-spread",
    "arrival-spread --month 2026-11 --kinds 1",
    "arrival-spread --month 2026-11 --sort events",
    "spot-checks",
    "spot-checks --month 2026-11 --relay wss://old.example.com --min-answers 21 --sort served_share",
    "spot-checks --sort relay",
    "deletion-compliance",
    "deletion-compliance --month 2026-11 --relay wss://a.example.com --kinds 1",
    "deletion-compliance --month 2026-11 --sort events",
    "no-holder-left",
    "no-holder-left --month 2026-11 --kinds 1",
    "no-holder-left --month 2026-11 --sort events",
    "selective-absence",
    "selective-absence --month 2026-11 --relay wss://b.example.com --kinds 1 --author-share 0.8 --relay-share 0.2",
    "selective-absence --month 2026-11 --sort events",
    "relay-reach",
    "relay-reach --days 2 --min-checks 3 --relay wss://old.example.com",
    "relay-reach --network clearnet",
    "relay-census",
    "relay-census --since 2026-12-08 --until 2026-12-08 --by software",
    "relay-census --by software --scope known",
    "one-group",
    "one-group --month 2026-11 --by country",
    "zaps",
    "zaps --month 2026-11 --target-type p",
    "zaps --since 2026-10 --target npub1kxcmrvd3kxcmrvd3kxcmrvd3kxcmrvd3kxcmrvd3kxcmrvd3kxcs8xte2t",
];

/// The first command of `COMMANDS` of the questions on what the relays give and keep.
const FIRST_ANALYTICS: usize = 34;

/// Whether the tables of the question of `command` keep every insert day.
fn is_kept(command: &str) -> bool {
    let last_state = [
        "author",
        "overlap",
        "deletion-compliance",
        "no-holder-left",
        "selective-absence",
        "relay-reach",
        "relay-census",
        "one-group",
    ];
    !last_state.iter().any(|q| command.starts_with(q)) && !command.contains("--count-by")
}

// Property: the command at the end of `cite` gives the same document again, whatever the filter, also after one more
// insert day for the questions kept per insert day, whose line carries `--as-of`, and for those of the monthly job
// while no month is counted again; the line starts with the source and says the insert day of the cut, or the first and
// the last day of its months; each document has its `meaning` and its `params`. Source of truth: a shell and the
// grammar of docs/spec/cli.md#stats read the command, not this crate; docs/spec/api.md#cut.
#[tokio::test]
async fn cite_repeats() {
    Box::pin(cites(&COMMANDS[..FIRST_ANALYTICS])).await;
}

#[tokio::test]
async fn cite_repeats_analytics() {
    Box::pin(cites(&COMMANDS[FIRST_ANALYTICS..])).await;
}

async fn cites(commands: &[&str]) {
    let db = world().await;
    let q = query(&db).await;
    let source =
        "observatory (npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj) · bigbrotr ";
    let mut answers = Vec::new();
    for command in commands {
        let answer = whole(&db, &q, command).await;
        let cite = answer["cite"].as_str().unwrap();
        assert!(cite.starts_with(source), "{cite}");
        let has_two_runs = command.starts_with("overlap --relay")
            || command.starts_with("overlap --since 2026-10")
            || command.ends_with("content_groups --compare previous")
            || [
                "author-volume --by family",
                "deletion-compliance",
                "no-holder-left",
                "selective-absence",
                "one-group",
                "replication --count-by held_at_last_audit",
            ]
            .contains(command);
        let days = if has_two_runs {
            "days 2026-12-06 to 2026-12-09"
        } else {
            "day 2026-12-09"
        };
        let cut =
            format!(" · as of insert {days} · map 7 · imports 3 · config abababababab · schema ");
        assert!(cite.contains(&cut), "{cite}");
        assert_eq!(answer["cut"]["as_of"], "2026-12-09");
        assert!(answer["meaning"].as_str().unwrap().ends_with('.'));
        assert!(answer["params"].is_object());
        assert_eq!(answer.get("as_of_ms"), None);
        let again = repeat(&db, &q, cite, WHOLE).await.unwrap();
        assert_eq!(
            narrow(&again, &answer),
            narrow(&answer, &answer),
            "{command}"
        );
        let kept = is_kept(command);
        assert_eq!(cite.ends_with(" --as-of 2026-12-09"), kept, "{cite}");
        answers.push((command, kept, answer));
    }

    next_day(&db).await;
    for (command, kept, answer) in answers {
        let cite = answer["cite"].as_str().unwrap();
        let mut again = repeat(&db, &q, cite, WHOLE).await.unwrap();
        let of_one_day = ["authors", "relay-reach", "relay-census"];
        if of_one_day.iter().any(|q| command.starts_with(q)) {
            assert_eq!(again["cut"]["as_of"], "2026-12-10", "{command}");
            continue;
        }
        assert_eq!(again["complete_to"], "2026-12-10", "{command}");
        again["complete_to"] = json!("2026-12-09");
        let mut first = answer.clone();
        let parts = ["since", "seen_on_no_other", "overlap", "reach"];
        for part in parts {
            if kept && first.get(part).is_some() {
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
        assert_eq!(narrow(&again, &first), narrow(&first, &first), "{command}");
    }
}

/// `doc`, which is `answer` or repeats it. The line to cite names the start of the periods where the request named none:
/// what it gives has no wider answer, and its link that start.
fn narrow(doc: &Value, answer: &Value) -> Value {
    let mut doc = doc.clone();
    if answer["range"]["wider"].is_string() {
        doc["range"]["wider"] = Value::Null;
        doc["links"]["self"] = Value::Null;
    }
    doc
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

/// The monthly job counts 2026-10 again on the insert day `day`: the same pairs and one event more.
async fn run_again(db: &TempDb, day: u16) {
    for table in ["overlap", "replication_month", "seen_only_here"] {
        run(db, &format!("ALTER TABLE {table} DROP PARTITION 202610")).await;
        close(db, &[table], day).await;
    }
    stats_analytics::run_again(db, day).await;
    stats_relays::run_again(db, day).await;
    let pairs = ["1, 1, 11", "2, 2, 5", "1, 2, 5", "2, 1, 5"];
    let pairs = pairs.map(|pair| format!("202610, {pair}, {day}"));
    let pairs = pairs.each_ref().map(String::as_str);
    insert(db, "overlap", "month, r1, r2, n, as_of", &pairs).await;
    insert(
        db,
        "replication_month",
        "month, kind, count_by, k, n, as_of",
        &[&format!("202610, 1, 'content_groups', 1, 3, {day}")],
    )
    .await;
    insert(
        db,
        "seen_only_here",
        "relay, month, declared, n, as_of",
        &[&format!("1, 202610, 'unknown', 2, {day}")],
    )
    .await;
}

/// The pages of `command`, each of `limit` items, up to the last one.
async fn walk(db: &TempDb, q: &Query, command: &str, limit: u16) -> Vec<Value> {
    let mut pages: Vec<Value> = Vec::new();
    loop {
        let next = pages.last().map(|p| p["next"].as_str().unwrap().to_owned());
        let doc = ask(db, q, command, page(limit, next.as_deref()))
            .await
            .unwrap();
        let is_last = doc["next"].is_null();
        pages.push(doc);
        if is_last {
            return pages;
        }
        assert!(pages.len() < 50, "{command}");
    }
}

// Property: the pages of a walk hold each item of the whole answer once, in its order, under one cut and one `cite`
// line, for each page size from one item to exactly all of them; the last page has no `next`. When an insert day closes
// between two pages, a question kept per insert day goes on at the cut of its first page, and one of the monthly job
// goes on until one of its months is counted again, also on the day of the newest run; one that keeps only its last
// state refuses the cursor. Source of truth: the answer in one page; docs/spec/api.md#pagination.
#[tokio::test]
async fn pages_have_one_cut() {
    let refusals = one_cut(&[
        "events --period day --since 2026-10 --until 2030-01-31",
        "events --period month --kinds 1,5",
        "replication",
        "replication --count-by content_groups",
        "authors --period day",
        "cited",
        "deletions",
        "overlap",
        "overlap --relay wss://b.example.com",
        "overlap --relay-a wss://a.example.com --relay-b wss://b.example.com",
    ]);
    assert_eq!(Box::pin(refusals).await, 5);
}

#[tokio::test]
async fn pages_have_one_cut_analytics() {
    let refusals = one_cut(&[
        "arrival-spread",
        "spot-checks",
        "spot-checks --sort served_share",
        "spot-checks --sort relay",
        "deletion-compliance",
        "no-holder-left",
        "selective-absence --author-share 0.8 --relay-share 0.2",
        "relay-reach",
        "relay-census --by software",
        "one-group",
        "one-group --by country",
    ]);
    assert_eq!(Box::pin(refusals).await, 7);
}

/// Walks each of `paged`, and gives the number of those whose cursor is refused at the end.
async fn one_cut(paged: &[&str]) -> usize {
    let db = world().await;
    let q = query(&db).await;
    let mut first_pages = Vec::new();
    for command in paged {
        let all = whole(&db, &q, command).await;
        assert_eq!(all["next"], Value::Null);
        let items = all["items"].as_array().unwrap();
        assert!(items.len() > 1, "{command}");
        for limit in 1..=u16::try_from(items.len()).unwrap() {
            let pages = walk(&db, &q, command, limit).await;
            assert_eq!(pages.len(), items.len().div_ceil(limit.into()), "{command}");
            let of_pages = |field: &str| -> Vec<Value> {
                let list = |p: &Value| p[field].as_array().unwrap().clone();
                pages.iter().flat_map(list).collect()
            };
            assert_eq!(&of_pages("items"), items, "{command} by {limit}");
            for list in ["not_stored", "authors"] {
                if all.get(list).is_some() {
                    assert_eq!(json!(of_pages(list)), all[list], "{command} by {limit}");
                }
            }
            for page in &pages {
                assert_eq!((&page["cut"], &page["cite"]), (&all["cut"], &all["cite"]));
            }
        }
        let first = ask(&db, &q, command, page(1, None)).await.unwrap();
        first_pages.push((command, all, first));
    }

    next_day(&db).await;
    for (command, all, first) in &first_pages {
        let next = first["next"].as_str().unwrap();
        let second = ask(&db, &q, command, page(500, Some(next))).await;
        let of_one_day = ["authors", "relay-reach", "relay-census"];
        if !of_one_day.iter().any(|q| command.starts_with(q)) {
            let second = second.unwrap();
            assert_eq!(
                (&second["cut"], &second["cite"]),
                (&all["cut"], &all["cite"])
            );
            let rest = &all["items"].as_array().unwrap()[1..];
            assert_eq!(second["items"].as_array().unwrap(), rest, "{command}");
            assert_eq!(second["complete_to"], "2026-12-10");
        } else {
            let (kind, _) = refused(second);
            assert_eq!(kind, "cursor-filter-mismatch", "{command}");
        }
    }
    // the newest run of the months stays that of 2026-11
    run_again(&db, D).await;
    let mut refusals = 0;
    for (command, _, first) in &first_pages {
        let next = first["next"].as_str().unwrap();
        let second = ask(&db, &q, command, page(500, Some(next))).await;
        if !is_kept(command) {
            assert_eq!(refused(second).0, "cursor-filter-mismatch", "{command}");
            refusals += 1;
        }
    }
    refusals
}

// Property: a number of the monthly job is cited at the insert day of the run that counted its month, whatever month was
// counted after it: `cut.as_of`, the `cite` line and the item have that day, and an answer over months of two runs has
// both days in its line; `stats relay`, whose cut is that of its daily tables, says the day in the item. After a new run
// each has the new one. Source of truth: the `as_of` that `monthly_rows` gives the rows of each month.
#[tokio::test]
async fn month_has_the_day_of_its_run() {
    let db = world().await;
    let q = query(&db).await;
    let october = async |day: &str| {
        for command in [
            "overlap --month 2026-10",
            "overlap --month 2026-10 --relay wss://b.example.com",
            "overlap --month 2026-10 --relay-a wss://a.example.com --relay-b wss://b.example.com",
            "replication --count-by content_groups --month 2026-10",
        ] {
            let doc = whole(&db, &q, command).await;
            assert_eq!(items(&doc, &["month", "as_of"]), json!([["2026-10", day]]));
            assert_eq!(doc["cut"]["as_of"], day, "{command}");
            let cite = doc["cite"].as_str().unwrap();
            assert!(
                cite.contains(&format!(" · as of insert day {day} · ")),
                "{cite}"
            );
            assert_eq!(doc["complete_to"], "2026-12-09");
        }
        for command in ["overlap", "replication --count-by content_groups"] {
            let doc = whole(&db, &q, command).await;
            for item in doc["items"].as_array().unwrap() {
                let of_month = if item["month"] == "2026-10" {
                    day
                } else {
                    "2026-12-09"
                };
                assert_eq!(item["as_of"], of_month, "{command}");
            }
            assert_eq!(doc["cut"]["as_of"], "2026-12-09");
        }
        let doc = whole(&db, &q, "relay wss://b.example.com --until 2026-11").await;
        let runs = json!([["2026-10", day], ["2026-11", "2026-12-09"]]);
        assert_eq!(rows(&doc["seen_on_no_other"], &["month", "as_of"]), runs);
        assert_eq!(rows(&doc["overlap"], &["month", "as_of"])[0], runs[0]);
    };
    october("2026-12-06").await;
    let cite = |doc: &Value| doc["cite"].as_str().unwrap().to_owned();
    let both = cite(&whole(&db, &q, "overlap").await);
    let days = " · as of insert days 2026-12-06 to 2026-12-09 · ";
    assert!(both.contains(days), "{both}");
    // a cut kept per insert day is the day of each of its months
    let seen = whole(&db, &q, "replication --as-of 2026-12-08").await;
    for item in seen["items"].as_array().unwrap() {
        assert_eq!(item["as_of"], "2026-12-08");
    }
    run_again(&db, D - 1).await;
    close(&db, &MONTHLY, D).await;
    october("2026-12-08").await;
}

/// Provenance `all` until 2026-12-08, and `off` from 2026-12-09 on.
async fn provenance_off(db: &TempDb) {
    let off = format!(
        "{}, 'off', '{{\"default\":\"full\"}}', 0",
        u64::from(D) * DAY
    );
    insert(db, "config_log", "at, provenance, levels, since", &[&off]).await;
}

// Property: a month with an event that was written on a day without provenance has no number of sightings: it is in
// `not_recorded`, no item is of it, and an answer that has no other month is null with `not_recorded`; the months that
// were recorded keep their numbers. A cut before that day, a run before it, and the questions that count events have all
// of them. Every month before 2020 is recorded or none. While `seen_day` has no day the months are not known. Source of
// truth: the insert days of `world` by hand, and rule 7 of docs/spec/statistics.md#rules.
#[tokio::test]
async fn months_not_recorded() {
    let db = world().await;
    let q = query(&db).await;
    let commands = [
        "replication",
        "replication --count-by content_groups",
        "overlap",
        "overlap --relay wss://b.example.com",
        "overlap --relay-a wss://a.example.com --relay-b wss://b.example.com",
    ];
    let mut recorded = Vec::new();
    for command in commands {
        let doc = whole(&db, &q, command).await;
        assert_eq!(doc["not_recorded"], json!([]), "{command}");
        recorded.push(doc);
    }
    provenance_off(&db).await;
    let lost = json!(["2026-11", "2026-12"]);
    for (command, before) in commands.iter().zip(&recorded) {
        let doc = whole(&db, &q, command).await;
        assert_eq!(doc["not_recorded"], lost, "{command}");
        assert_eq!(doc["missing"], json!({}));
        let mut october = before["items"].as_array().unwrap().clone();
        october.retain(|item| item["month"] == "2026-10");
        assert_eq!(october.len(), 1, "{command}");
        assert_eq!(doc["items"], json!(october), "{command}");
        // of the last 12 months those before the first run have no pair, and no lost one is among them
        for month in doc["not_stored"].as_array().into_iter().flatten() {
            assert!(month["month"].as_str() < Some("2026-10"), "{command}");
        }
        for month in ["2026-11", "2026-12"] {
            let doc = whole(&db, &q, &format!("{command} --month {month}")).await;
            assert_eq!(doc["items"], Value::Null, "{command}");
            assert_eq!(doc["missing"], json!({"items": "not_recorded"}));
            assert_eq!(doc["not_recorded"], json!([month]));
        }
    }
    let relay = whole(&db, &q, "relay wss://b.example.com --since all").await;
    assert_eq!(relay["not_recorded"], lost);
    assert_eq!(relay["days"], json!([{"day": "2026-10-01", "events": 2}]));
    for part in ["kinds", "seen_on_no_other", "overlap"] {
        assert_eq!(
            rows(&relay[part], &["month"]),
            json!([["2026-10"]]),
            "{part}"
        );
    }
    let events = whole(&db, &q, "events --since all").await;
    assert_eq!(events.get("not_recorded"), None);
    assert_eq!(events["items"].as_array().unwrap().len(), 8);

    // up to the day before, all was recorded
    let earlier = whole(&db, &q, "replication --as-of 2026-12-08").await;
    assert_eq!(earlier["not_recorded"], json!([]));
    assert_eq!(earlier["items"].as_array().unwrap().len(), 4);
    let october = &whole(&db, &q, "overlap --month 2026-10").await;
    assert_eq!(october["not_recorded"], json!([]));
    run(
        &db,
        "ALTER TABLE overlap UPDATE as_of = 20795 WHERE month = 202611 SETTINGS mutations_sync = 2",
    )
    .await;
    let run_before = whole(&db, &q, "overlap").await;
    assert_eq!(run_before["not_recorded"], json!(["2026-12"]));
    assert_eq!(run_before["items"].as_array().unwrap().len(), 3);

    // 2019-04-14 is 18000 and 2019-05-24 is 18040
    let old = ["18000, 1, 20793, 1", "18040, 1, 20793, 1"];
    insert(&db, "kind_day", "day, kind, ins, n", &old).await;
    insert(&db, "seen_day", "ins, month, events", &["20793, 0, 2"]).await;
    let of_all = "replication --since all";
    assert_eq!(whole(&db, &q, of_all).await["not_recorded"], lost);
    insert(&db, "seen_day", "ins, month, events", &["20796, 0, 1"]).await;
    let pooled = json!(["2019-04", "2019-05", "2026-11", "2026-12"]);
    assert_eq!(whole(&db, &q, of_all).await["not_recorded"], pooled);

    done(&db, "seen_day", 0, "rebuilding").await;
    for command in ["replication", "overlap", "relay wss://b.example.com"] {
        let (kind, _) = refused(ask(&db, &q, command, WHOLE).await);
        assert_eq!(kind, "statistics-unavailable", "{command}");
    }
    whole(&db, &q, "events").await;
}

// recent_by_default. Property: on a record of three years an answer with no start has the last 30 days, or the last 12
// months, in the order of time; it names them, and the command that it gives for all of them gives every period. Source of
// truth: docs/spec/api.md#res-stats, "Which periods an answer holds"; the periods by the calendar.
#[tokio::test]
async fn recent_by_default() {
    let db = world().await;
    let q = query(&db).await;
    run(&db, "TRUNCATE TABLE kind_day").await;
    // one event of kind 1 on each day of the three years up to the cut, 2026-12-09
    let days = "INSERT INTO kind_day (day, kind, ins, n, bytes) \
                SELECT toDate('2026-12-09') - number, 1, toUInt16(toDate('2026-12-09')), 1, 10 FROM numbers(1096)";
    run(&db, days).await;
    let starts = |doc: &Value| -> Vec<String> {
        let items = doc["items"].as_array().unwrap().iter();
        let start = |i: &Value| i["start"].as_str().unwrap().to_owned();
        items.map(start).collect()
    };
    for (command, count, ends, every) in [
        ("events", 30, ["2026-11-10", "2026-12-09"], 1_096),
        ("events --period month", 12, ["2026-01", "2026-12"], 37),
    ] {
        let doc = whole(&db, &q, command).await;
        let of = starts(&doc);
        assert_eq!(of.len(), count, "{command}");
        assert!(of.is_sorted() && of[0].starts_with(ends[0]), "{of:?}");
        assert_eq!(doc["range"]["since"], ends[0]);
        assert_eq!(doc["range"]["until"], ends[1]);
        let wider = doc["range"]["wider"].as_str().unwrap();
        let wider = wider.strip_prefix("bigbrotr stats ").unwrap();
        let mut all = Vec::new();
        for page in walk(&db, &q, wider, 500).await {
            let range = json!({"since": null, "until": ends[1], "wider": null});
            assert_eq!(page["range"], range);
            all.extend(starts(&page));
        }
        assert_eq!(all.len(), every, "{command}");
        assert!(all.ends_with(&of), "{command}");
    }
}

// Property: a page of `overlap` ends after 12 months, as it computes the content groups of each, and `next` goes on: the
// walk of every period has every month once, for two relays, for one and for all. Source of truth: 14 months with
// the same three rows, beside those of `world`.
#[tokio::test]
async fn overlap_page_holds_a_year() {
    let db = world().await;
    let q = query(&db).await;
    let months = (202_501..=202_512).chain([202_601, 202_602]);
    let rows: Vec<String> = months
        .flat_map(|m| [(1, 1, 9), (2, 2, 6), (1, 2, 3), (2, 1, 3)].map(|p| (m, p)))
        .map(|(m, (a, b, n))| format!("{m}, {a}, {b}, {n}, {FIRST}"))
        .collect();
    let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
    insert(&db, "overlap", "month, r1, r2, n, as_of", &rows).await;
    for (command, items) in [
        (
            "overlap --since all --relay-a wss://a.example.com --relay-b wss://b.example.com",
            16,
        ),
        ("overlap --since all --relay wss://a.example.com", 16),
        ("overlap --since all", 17),
    ] {
        let pages = walk(&db, &q, command, 500).await;
        assert_eq!(pages.len(), 2, "{command}");
        let of = |list: &str| -> Vec<Value> {
            let of_page = |p: &Value| match list {
                "groups" => p["groups"]["months"].as_array().unwrap().clone(),
                _ => p[list].as_array().unwrap().clone(),
            };
            pages.iter().flat_map(of_page).collect()
        };
        assert_eq!(pages[0]["groups"]["months"].as_array().unwrap().len(), 12);
        assert_eq!((of("items").len(), of("groups").len()), (items, 16));
        let mut seen: Vec<String> = of("items").iter().map(|i| i["month"].to_string()).collect();
        assert!(seen.is_sorted(), "{command}");
        seen.dedup();
        assert_eq!(seen.len(), 16);
        if command.contains("--relay-a") {
            let not_stored = of("not_stored");
            // 2026-03 to 2026-09, and 2026-12
            assert_eq!(not_stored.len(), 8);
            assert_eq!(pages[0]["not_stored"], json!([]));
        }
        assert_eq!(pages[0]["cite"], pages[1]["cite"]);
    }
}

// Property: each number is the sum by hand of the rows up to the cut: a day that got more rows on a later insert day
// has them only from that day on, a row that only says "read again" is no item, a period dated after the cut comes only
// when `until` asks for it, and an answer names the coverage of its months and no other. Source of truth: the rows of
// `world`, and docs/spec/api.md#res-stats.
#[tokio::test]
async fn sums_by_hand() {
    let db = world().await;
    let q = query(&db).await;
    let of = ["start", "kind", "events", "received_bytes"];
    let doc = whole(&db, &q, "events --since all").await;
    assert_eq!(doc["params"], json!({"by": "kind", "period": "day"}));
    let days = json!([
        ["2026-10-01", 1, 2, 20],
        ["2026-11-10", 5, 3, 0],
        ["2026-11-10", 62, 1, 0],
        ["2026-11-28", 1, 15, 150],
        ["2026-11-28", 7, 4, 4],
        ["2026-11-29", 1, 6, 60],
        ["2026-12-03", 1, 8, 80],
        ["2026-12-03", 5, 2, 0]
    ]);
    assert_eq!(items(&doc, &of), days);
    // the first event of 2 and of 3 is of 2026-11, so they held nothing of 2026-10; 3 did not cover 2026-11
    let covered = [
        "month",
        "relays_covered",
        "relays_collected",
        "low_coverage",
    ];
    assert_eq!(
        rows(&doc["coverage"], &covered),
        json!([
            ["2026-10", 1, 3, true],
            ["2026-11", 2, 3, true],
            ["2026-12", 3, 3, false]
        ])
    );
    let doc = whole(
        &db,
        &q,
        "events --period month --as-of 2026-12-07 --since all --until 2030-01",
    )
    .await;
    let months = json!([
        ["2026-10-01", 1, 2, 20],
        ["2026-11-01", 1, 10, 100],
        ["2026-11-01", 5, 3, 0],
        ["2026-11-01", 7, 4, 4],
        ["2026-11-01", 62, 1, 0],
        ["2026-12-01", 1, 8, 80],
        ["2030-01-01", 1, 1, 10]
    ]);
    assert_eq!(items(&doc, &of), months);
    assert_eq!(
        (&doc["cut"]["as_of"], &doc["complete_to"]),
        (&json!("2026-12-07"), &json!("2026-12-09"))
    );

    let doc = whole(&db, &q, "authors --period month --since 2026-11").await;
    assert_eq!(
        items(&doc, &["start", "authors", "two_days"]),
        json!([["2026-11-01", 5, 3], ["2026-12-01", 2, null]])
    );
    assert_eq!(doc["one_time_keys"], 41);
    let doc = whole(&db, &q, "authors --period week").await;
    assert_eq!(
        items(&doc, &["start", "authors", "two_days"]),
        json!([["2026-11-27", 4, null]])
    );

    let doc = whole(&db, &q, "relay wss://old.example.com").await;
    let days = json!([["2026-11-28", 15], ["2026-12-03", 8]]);
    assert_eq!(rows(&doc["days"], &["day", "events"]), days, "the last 30");
    let doc = whole(&db, &q, "relay wss://old.example.com --since all").await;
    assert_eq!(
        (&doc["relay"], &doc["since"]),
        (&json!(B), &json!("2023-11"))
    );
    assert_eq!(
        rows(&doc["days"], &["day", "events"]),
        json!([["2026-10-01", 2], ["2026-11-28", 15], ["2026-12-03", 8]])
    );
    assert_eq!(
        rows(&doc["kinds"], &["month", "kind", "events"]),
        json!([
            ["2026-10", 1, 2],
            ["2026-11", 1, 13],
            ["2026-11", 7, 2],
            ["2026-12", 1, 8]
        ])
    );
    // 1 of 2 events of 2026-10 by its run, 6 of 15 of 2026-11
    let alone = [
        "month",
        "events",
        "share",
        "declared",
        "relays_covered",
        "relays_collected",
    ];
    let declared =
        |yes: u64, no: u64, unknown: u64| json!({"yes": yes, "no": no, "unknown": unknown});
    assert_eq!(
        rows(&doc["seen_on_no_other"], &alone),
        json!([
            ["2026-10", 1, 0.5, declared(0, 0, 1), 1, 3],
            ["2026-11", 6, 0.4, declared(3, 3, 0), 2, 3]
        ])
    );
    let with = [
        "month", "relay", "shared", "jaccard", "a_in_b", "b_in_a", "form",
    ];
    assert_eq!(
        rows(&doc["overlap"], &with),
        json!([
            ["2026-10", A, 5, 0.5, 0.5, 1.0, "table"],
            ["2026-11", A, 60, 0.5, 0.6, 0.75, "table"],
            ["2026-11", C, 40, 0.4, 0.4, 1.0, "table"]
        ])
    );
    // 90,000 s of the 100,000 s that were judged
    assert_eq!(doc["reach"]["reachable_share"], 0.9);
}

// Property: an item of `replication` is one month and kind with its whole histogram: the buckets add up to `events`,
// `one_relay_share` is the share of the first bucket, `relays_p50` the nearest-rank median; a page of one item holds
// one whole histogram; the counts by content groups come from their own table and no other count of it. Source of
// truth: four events on 1, 1, 2 and 3 relays, their second value; docs/spec/api.md#res-stats.
#[tokio::test]
async fn replication_item_is_a_month_and_kind() {
    let db = world().await;
    let q = query(&db).await;
    let of = [
        "month",
        "kind",
        "events",
        "one_relay_share",
        "relays_p50",
        "buckets",
    ];
    let bucket = |k: u32, events: u64| json!({"relays_min": k, "relays_max": k, "events": events});
    let doc = whole(&db, &q, "replication --month 2026-11").await;
    let one = json!([
        "2026-11",
        1,
        4,
        0.5,
        1,
        [bucket(1, 2), bucket(2, 1), bucket(3, 1)]
    ]);
    let seven = json!(["2026-11", 7, 4, 0.0, 2, [bucket(2, 4)]]);
    assert_eq!(items(&doc, &of), json!([one, seven]));
    assert_eq!(doc["count_by"], "seen_at_any_time");
    let pages = walk(&db, &q, "replication --month 2026-11", 1).await;
    assert_eq!(items(&pages[0], &of), json!([one]));
    // before the second copy of the last day, three of the four are on one relay
    let doc = whole(
        &db,
        &q,
        "replication --month 2026-11 --kinds 1 --as-of 2026-12-08",
    )
    .await;
    let before = json!(["2026-11", 1, 4, 0.75, 1, [bucket(1, 3), bucket(3, 1)]]);
    assert_eq!(items(&doc, &of), json!([before]));
    let doc = whole(
        &db,
        &q,
        "replication --month 2026-11 --count-by content_groups",
    )
    .await;
    let events = doc["items"][0]["events"].as_u64().unwrap();
    assert_eq!((events, doc["items"].as_array().unwrap().len()), (4, 1));
    assert_eq!(doc["items"][0]["one_relay_share"], 0.75);
}

// Property: with `compare` each item has the values of the item with the same key in the other period, as the question
// gives them of that period alone, or none; the relative change of the field that stands for the question; and, by the
// coverage of the two months, whether that can be the collector's. A month that has not ended has no change. Both
// periods are at one cut, a walk of small pages gives the same items, and the other months are not in the list. Source
// of truth: the answers to the two periods, the changes by hand, and docs/spec/api.md#res-stats, "As a file, and
// against another period".
#[tokio::test]
async fn compare_has_both_values() {
    let group = |key: &str| ["kind", "name", "nip", "family"].contains(&key);
    let db = world().await;
    // 2026-10-04 is 20730 and 2025-11-08 is 20400
    let kind_day = "day, kind, ins, n, bytes, readded";
    let more = ["20730, 5, 20793, 2, 0, 0", "20400, 1, 20793, 42, 420, 0"];
    insert(&db, "kind_day", kind_day, &more).await;
    let q = query(&db).await;
    let volume = "author-volume";
    for (question, by, other, want) in [
        (
            "events --period month",
            "previous",
            "2026-10",
            json!([9.5, 0.5, null, null]),
        ),
        (
            "events --period month",
            "year",
            "2025-11",
            json!([-0.5, null, null, null]),
        ),
        ("replication", "previous", "2026-10", json!([-0.5, null])),
        (
            "replication --count-by content_groups",
            "previous",
            "2026-10",
            json!([-0.25]),
        ),
        (
            "authors --period month",
            "previous",
            "2026-10",
            json!([4.0]),
        ),
        (
            &*format!("{volume} --by all"),
            "previous",
            "2026-10",
            json!([2.0]),
        ),
        (
            &*format!("{volume} --by family"),
            "previous",
            "2026-10",
            json!([1.0, null]),
        ),
        ("deletions", "previous", "2026-10", json!([0.5, null])),
    ] {
        let command = format!("{question} --month 2026-11 --compare {by}");
        let with = whole(&db, &q, &command).await;
        assert_eq!(with["params"]["compare"], by, "{command}");
        let alone = whole(&db, &q, &format!("{question} --month 2026-11")).await;
        let then = whole(&db, &q, &format!("{question} --month {other}")).await;
        let mut changes = Vec::new();
        let mut items = with["items"].as_array().unwrap().clone();
        for item in &mut items {
            let item = item.as_object_mut().unwrap();
            let mut others = then["items"].as_array().unwrap().iter();
            let is_same = |then: &&Value| {
                item.iter()
                    .filter(|(key, _)| group(key))
                    .all(|(key, value)| then[key] == *value)
            };
            let mut same = others.find(is_same).cloned().unwrap_or_default();
            if let Some(same) = same.as_object_mut() {
                same.retain(|key, _| !group(key));
            }
            assert_eq!(item.remove("compared"), Some(same), "{command}");
            changes.push(item.remove("change").unwrap());
            // 1 of 3 relays covered 2026-10, 2 of 3 2026-11, and nobody asked for 2025
            assert_eq!(item.remove("coverage_changed"), Some(json!(true)));
        }
        assert_eq!(json!(changes), want, "{command}");
        assert_eq!(json!(items), alone["items"], "{command}");
        let months = with["coverage"].as_array().unwrap();
        let covered = |month: &str| {
            let of_month = months.iter().find(|c| c["month"] == month);
            of_month.map(|c| c["relays_covered"].as_u64().unwrap())
        };
        let of_other = if by == "previous" { 1 } else { 0 };
        assert_eq!(covered("2026-11"), Some(2), "{command}");
        assert_eq!(covered(other), Some(of_other), "{command}");
        let pages = walk(&db, &q, &command, 1).await;
        let walked: Vec<Value> = pages
            .iter()
            .flat_map(|page| page["items"].as_array().unwrap().clone())
            .collect();
        assert_eq!(json!(walked), with["items"], "{command}");
    }

    let fields = ["start", "compared", "change", "coverage_changed"];
    let one = |start: &str, compared: Value, change: Value, is_other: bool| {
        json!([[start, compared, change, is_other]])
    };
    // 2026-12 has not ended on its ninth day
    let doc = whole(
        &db,
        &q,
        "events --period month --month 2026-12 --kinds 1 --compare previous",
    )
    .await;
    let november =
        json!({"start": "2026-11-01", "events": 21, "received_bytes": 210, "disk_bytes": 0});
    let want = one("2026-12-01", november, Value::Null, true);
    assert_eq!(items(&doc, &fields), want);
    // a day before with no event, in a month that every relay covered
    let day = "events --since 2026-12-03 --until 2026-12-03 --kinds 1 --compare previous";
    let want = one("2026-12-03", Value::Null, Value::Null, false);
    assert_eq!(items(&whole(&db, &q, day).await, &fields), want);
    // both months as they stood three days after: 10 and 2 events
    let cut =
        "events --period month --month 2026-11 --kinds 1 --compare previous --as-of 2026-12-07";
    assert_eq!(whole(&db, &q, cut).await["items"][0]["change"], 4.0);

    // An event of 2027-01 was recorded, and one of the month before came on a day without provenance: 2027-01-01 is 20819.
    insert(&db, "kind_day", kind_day, &["20819, 1, 20793, 1, 0, 0"]).await;
    insert(&db, "seen_day", "ins, month, events", &["20793, 20819, 1"]).await;
    let row = ["202701, 1, 1, 20793, 1"];
    insert(&db, "replication", "month, kind, k, ins, delta", &row).await;
    provenance_off(&db).await;
    let january = "replication --month 2027-01 --compare previous";
    let doc = whole(&db, &q, january).await;
    assert_eq!(
        items(&doc, &["month", "compared"]),
        json!([["2027-01", null]])
    );
    assert_eq!(doc["not_recorded"], json!(["2026-12"]));
    let none = whole(&db, &q, &format!("{january} --kinds 9")).await;
    assert_eq!((&none["items"], &none["missing"]), (&json!([]), &json!({})));
}

// Property: an item of `delay` is a month and kind with every event of it, those with a live arrival, the buckets that
// hold the median and the 95th percentile, and its histogram whole; a kind with no live arrival has its events and no
// percentile; an earlier cut has the arrivals up to it; two pages of one item add up to one page of two. Source of
// truth: the numbers by hand from `delay_rows`, and the view `bb.delay_summary`, which another statement computes.
#[tokio::test]
async fn delay_item_is_a_month_and_kind() {
    let db = world().await;
    let q = query(&db).await;
    let of = ["month", "kind", "events", "events_live", "p50_s", "p95_s"];
    let bounds = |from: Option<u64>, to: u64| json!({"from_s": from, "to_s": to});
    let doc = whole(&db, &q, "delay --month 2026-11").await;
    let want = json!([
        [
            "2026-11",
            1,
            21,
            14,
            bounds(Some(1), 2),
            bounds(Some(4096), 8192)
        ],
        ["2026-11", 5, 3, 0, null, null],
        ["2026-11", 7, 4, 2, bounds(Some(4), 8), bounds(Some(4), 8)],
        ["2026-11", 62, 1, 0, null, null],
    ]);
    assert_eq!(items(&doc, &of), want);
    let bucket = |from: Option<u64>, to: u64, late: &str, events: u64| json!({"from_s": from, "to_s": to, "late": late, "events": events});
    let buckets = json!([
        bucket(None, 0, "no", 1),
        bucket(Some(0), 1, "no", 3),
        bucket(Some(1), 2, "no", 4),
        bucket(Some(4096), 8192, "unclassified", 1),
        bucket(Some(4096), 8192, "sync", 5),
    ]);
    assert_eq!(doc["items"][0]["buckets"], buckets);
    assert_eq!(doc["items"][1]["buckets"], json!([]));

    let pages = walk(&db, &q, "delay --month 2026-11", 1).await;
    let one_by_one: Vec<Value> = pages.iter().map(|p| p["items"][0].clone()).collect();
    assert_eq!(json!(one_by_one), doc["items"]);
    let before = whole(
        &db,
        &q,
        "delay --month 2026-11 --kinds 1 --as-of 2026-12-08",
    )
    .await;
    let want = json!([["2026-11", 1, 16, 8, bounds(Some(0), 1), bounds(Some(1), 2)]]);
    assert_eq!(items(&before, &of), want);

    let rows = db
        .store()
        .clickhouse()
        .query(
            "SELECT formatDateTime(month, '%Y-%m'), kind, events, events_live, p50_from_s, p50_to_s, p95_from_s, \
                    p95_to_s FROM bb_delay_summary WHERE month <= '2026-12-01' ORDER BY month, kind",
        )
        .fetch_all::<DelayRow>()
        .await
        .unwrap();
    let doc = whole(&db, &q, "delay").await;
    let percentile = |from: Option<u64>, to: Option<u64>| to.map(|to| bounds(from, to));
    let view: Vec<Value> = rows
        .into_iter()
        .map(|(month, kind, events, live, a, b, c, d)| {
            json!([
                month,
                kind,
                events,
                live,
                percentile(a, b),
                percentile(c, d)
            ])
        })
        .collect();
    assert_eq!(items(&doc, &of), json!(view));
}

type DelayRow = (
    String,
    u16,
    u64,
    u64,
    Option<u64>,
    Option<u64>,
    Option<u64>,
    Option<u64>,
);

/// A kind of each sort: two of one family and two NIPs, one of a range of the registry, one that no line names.
async fn kinds_rows(db: &TempDb) {
    insert(
        db,
        "kind_day",
        "day, kind, ins, n, bytes",
        &[
            "20700, 1, 20793, 40, 1",
            "20700, 30023, 20793, 2, 2",
            "20701, 7, 20793, 40, 3",
            "20701, 5001, 20794, 3, 4",
            "20701, 5002, 20796, 1, 5",
            "20702, 65000, 20793, 9, 6",
        ],
    )
    .await;
}

mod stats_by {
    use super::*;

    // Property: for each `by`, `events` equals the sum of the kinds of the group, with the keys of the group and no
    // other; the families add up to `all`; `family` keeps the kinds of its families; `sort=events` has the most events
    // first and the smaller group first among equals, on one page and over pages. Source of truth: the numbers by hand
    // with the lines of config/kinds.tsv, and a GROUP BY over `bb.kind_day`, which joins the registry by itself.
    #[tokio::test]
    async fn events_by_key() {
        let db = world().await;
        kinds_rows(&db).await;
        let q = query(&db).await;
        // 20700 is 2026-09-04
        let of = |by: &str| format!("events --period month --month 2026-09 {by}");
        let kinds = whole(&db, &q, &of("--sort events")).await;
        assert_eq!(kinds["params"], json!({"by": "kind", "period": "month"}));
        let want = json!([
            [1, "short text note", "10", "note", 40, 1],
            [7, "reaction", "25", "reaction", 40, 3],
            [65000, null, null, "other", 9, 6],
            [5001, "job request", "90", "machine", 3, 4],
            [30023, "long-form content", "23", "note", 2, 2],
            [5002, "job request", "90", "machine", 1, 5],
        ]);
        let fields = ["kind", "name", "nip", "family", "events", "received_bytes"];
        assert_eq!(items(&kinds, &fields), want);
        let pages = walk(&db, &q, &of("--sort events"), 1).await;
        let one_by_one: Vec<Value> = pages.iter().map(|p| p["items"][0].clone()).collect();
        assert_eq!(json!(one_by_one), kinds["items"]);

        let item = |keys: Value, events: u64, bytes: u64| {
            let mut item = json!({"start": "2026-09-01", "events": events, "received_bytes": bytes, "disk_bytes": 0});
            let keys = keys.as_object().unwrap().clone();
            item.as_object_mut().unwrap().extend(keys);
            item
        };
        let by_nip = json!([
            item(json!({"nip": null}), 9, 6),
            item(json!({"nip": "10"}), 40, 1),
            item(json!({"nip": "23"}), 2, 2),
            item(json!({"nip": "25"}), 40, 3),
            item(json!({"nip": "90"}), 4, 9),
        ]);
        assert_eq!(whole(&db, &q, &of("--by nip")).await["items"], by_nip);
        let by_family = whole(&db, &q, &of("--by family")).await;
        let want = json!([
            item(json!({"family": "machine"}), 4, 9),
            item(json!({"family": "note"}), 42, 3),
            item(json!({"family": "other"}), 9, 6),
            item(json!({"family": "reaction"}), 40, 3),
        ]);
        assert_eq!(by_family["items"], want);
        let all = whole(&db, &q, &of("--by all")).await;
        assert_eq!(all["items"], json!([item(json!({}), 95, 21)]));

        let kept = whole(&db, &q, &of("--family machine,other")).await;
        let want = json!([[5001, 3], [5002, 1], [65000, 9]]);
        assert_eq!(items(&kept, &["kind", "events"]), want);
        assert!(
            kept["cite"]
                .as_str()
                .unwrap()
                .contains("family machine, other")
        );

        let together = whole(&db, &q, &of("--by all --family machine,other")).await;
        assert_eq!(together["items"], json!([item(json!({}), 13, 15)]));

        // every period and group of the world, against the view
        for (by, key) in [
            ("kind", "kind"),
            ("nip", "nip"),
            ("family", "family"),
            ("all", "0"),
        ] {
            let sql = format!(
                "SELECT toString(toStartOfMonth(day)) AS start, ifNull(toString({key}), '') AS k, \
                        toUInt64(sum(events)) AS n FROM bb_kind_day WHERE day <= '2026-12-09' \
                 GROUP BY start, k ORDER BY start, k"
            );
            let direct: Vec<(String, String, u64)> = db
                .store()
                .clickhouse()
                .query(&sql)
                .fetch_all()
                .await
                .unwrap();
            let doc = whole(&db, &q, &format!("events --period month --by {by}")).await;
            let mut found: Vec<(String, String, u64)> = doc["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| {
                    let k = match &i[key] {
                        Value::String(word) => word.clone(),
                        Value::Number(kind) => kind.to_string(),
                        _ if by == "all" => "0".to_owned(),
                        _ => String::new(),
                    };
                    (
                        i["start"].as_str().unwrap().to_owned(),
                        k,
                        i["events"].as_u64().unwrap(),
                    )
                })
                .collect();
            found.sort();
            assert_eq!(found, direct, "{by}");
        }
    }

    // Property: `disk_bytes` of a month and kind is the bytes that its events take in the parts of `events`, of a compact
    // part and of a wide one alike, whatever the daily job has read; `null` for a month that shares its partition, and no
    // key for a day. Source of truth: `system.parts`, where each of these parts has one kind.
    #[tokio::test]
    async fn disk_bytes_are_the_parts() {
        let db = world().await;
        kinds_rows(&db).await;
        // 2019-04-14
        insert(
            &db,
            "kind_day",
            "day, kind, ins, n, bytes",
            &["18000, 1, 20793, 5, 9"],
        )
        .await;
        // 20700 is 2026-09-04
        let of = |kind: u16, n: u32| {
            let author = "SHA256(toString(number % 90))".to_owned();
            let content = "hex(SHA256(toString(number)))";
            format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 SELECT {kind}, {author}, 20700 * 86400 + number, SHA256(concat('{kind}', toString(number))), \
                 unhex(repeat('00', 64)), [], {content}, 64, 'full', 20793 FROM numbers({n})"
            )
        };
        run(&db, "SYSTEM STOP MERGES events").await;
        run(&db, &of(1, 5_000)).await;
        run(
            &db,
            "ALTER TABLE events MODIFY SETTING min_bytes_for_wide_part = 0",
        )
        .await;
        run(&db, &of(7, 40_000)).await;
        let mut parts: Vec<(String, u64)> = db
            .store()
            .clickhouse()
            .query(
                "SELECT toString(part_type), data_compressed_bytes FROM system.parts \
                 WHERE database = currentDatabase() AND table = 'events' AND active ORDER BY rows",
            )
            .fetch_all()
            .await
            .unwrap();
        let (wide, compact) = (parts.pop().unwrap(), parts.pop().unwrap());
        assert_eq!((&*compact.0, &*wide.0), ("Compact", "Wide"));
        for q in [query(&db).await, anonymous(&db).await] {
            let doc = whole(&db, &q, "events --period month --month 2026-09").await;
            let of = |kind: u16| {
                let item = |i: &&Value| i["kind"] == kind;
                let mut found = doc["items"].as_array().unwrap().iter().filter(item);
                found.next().unwrap()["disk_bytes"].as_u64()
            };
            // the index of a sparse column has a file with no marks of its own
            for (kind, bytes) in [(1, compact.1), (7, wide.1)] {
                let (low, high) = (bytes - bytes / 50, bytes);
                let of = of(kind).unwrap();
                assert!((low..=high).contains(&of), "{kind}: {of} of {bytes}");
            }
            // no block of a part starts with an event of it
            assert_eq!(of(30023), None);
            assert_eq!(doc["missing"]["items.disk_bytes"], "not_measured");
            let old = whole(&db, &q, "events --period month --month 2019-04").await;
            assert_eq!(
                items(&old, &["kind", "events", "disk_bytes"]),
                json!([[1, 5, null]])
            );
            assert_eq!(old["missing"]["items.disk_bytes"], "not_measured");
        }
        let q = query(&db).await;
        let days = whole(&db, &q, "events --period day --month 2026-09").await;
        assert!(!days["items"].as_array().unwrap().is_empty());
        assert!(!days.to_string().contains("disk_bytes"));
    }

    // Property: an author with events of two kinds of one family is one author of the family and one of each kind; an
    // author is in `in_no_other` of the one group that has its every event; the shares are of the most active authors
    // and the buckets hold every author once; the slices of a group are one item. Source of truth: the three authors of
    // `volume_rows` by hand, and the view `bb.author_volume_month`.
    #[tokio::test]
    async fn author_volume_counts_once() {
        let db = world().await;
        let q = query(&db).await;
        let of = [
            "authors",
            "events",
            "in_no_other",
            "top10_share",
            "top1000_share",
        ];
        let november = |by: &str| format!("author-volume --month 2026-11 {by}");
        let family = whole(&db, &q, &november("--by family")).await;
        assert_eq!(family["params"], json!({"by": "family"}));
        assert_eq!(items(&family, &["family"]), json!([["note"], ["reaction"]]));
        assert_eq!(
            items(&family, &of),
            json!([[2, 5, 1, 1.0, 1.0], [2, 3, 1, 1.0, 1.0]])
        );
        let kinds = whole(&db, &q, &november("")).await;
        assert_eq!(
            items(&kinds, &["kind", "name"]),
            json!([
                [1, "short text note"],
                [7, "reaction"],
                [30023, "long-form content"]
            ])
        );
        assert_eq!(
            items(&kinds, &["authors", "events"]),
            json!([[2, 4], [2, 3], [1, 1]])
        );
        let all = whole(&db, &q, &november("--by all")).await;
        assert_eq!(items(&all, &of), json!([[3, 8, 3, 1.0, 1.0]]));
        let bucket = |min: u64, max: u64, authors: u64, events: u64| json!({"events_min": min, "events_max": max, "authors": authors, "events": events});
        let buckets = json!([bucket(1, 1, 1, 1), bucket(2, 3, 1, 3), bucket(4, 7, 1, 4)]);
        assert_eq!(all["items"][0]["buckets"], buckets);
        assert_eq!(all["items"][0]["as_of"], "2026-12-09");

        let most = whole(&db, &q, &november("--sort events")).await;
        assert_eq!(items(&most, &["kind"]), json!([[1], [7], [30023]]));
        let notes = whole(&db, &q, &november("--family note")).await;
        assert_eq!(items(&notes, &["kind"]), json!([[1], [30023]]));
        let years = whole(&db, &q, "author-volume --by all").await;
        assert_eq!(
            items(&years, &["month", "authors"]),
            json!([["2026-10", 1], ["2026-11", 3]])
        );

        let sql = "SELECT events_min, events_max, authors, events FROM bb_author_volume_month \
                   WHERE scope = 'nip' AND nip = '10' AND events_min IS NOT NULL ORDER BY events_min";
        let direct: Vec<(Option<u64>, Option<u64>, u64, u64)> = db
            .store()
            .clickhouse()
            .query(sql)
            .fetch_all()
            .await
            .unwrap();
        let nip = whole(&db, &q, &november("--by nip")).await;
        let view: Vec<Value> = direct
            .into_iter()
            .map(|(min, max, authors, events)| bucket(min.unwrap(), max.unwrap(), authors, events))
            .collect();
        assert_eq!(nip["items"][0]["buckets"], json!(view));
    }
}

/// A sighting: the second, the byte of the id, the relay, the insert day.
type Seen = (u64, u8, u32, u16);

async fn sightings(db: &TempDb, seen: &[Seen]) {
    let rows: Vec<String> = seen
        .iter()
        .map(|(at, id, relay, ins)| {
            let id = format!("{id:02x}").repeat(32);
            format!("{at}, unhex('{id}'), {relay}, 'req', 0, now64(3), {ins}, 1")
        })
        .collect();
    let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
    let columns = "created_at, id, relay, method, src, first_seen, ins, kind";
    insert(db, "sightings", columns, &rows).await;
}

/// 00:00 UTC of 2026-11-01, and of the month after it.
const NOVEMBER: u64 = 1_793_491_200;
const DECEMBER: u64 = NOVEMBER + 30 * DAY;

/// Six events of 2026-11 on the relay outside the stored set, and what the count must leave out.
async fn outside(db: &TempDb) {
    let (first, last) = (NOVEMBER, DECEMBER - 1);
    sightings(
        db,
        &[
            // an address of 1 counts as 1, twice as once
            (first + 5, 0x01, 5, FIRST),
            (first + 5, 0x01, 4, FIRST),
            (first + 5, 0x01, 1, FIRST),
            (first + 6, 0x02, 5, FIRST),
            (first + 6, 0x02, 1, FIRST),
            (first + 6, 0x02, 2, FIRST),
            (first + 7, 0x03, 5, FIRST),
            // an import is no relay
            (first + 8, 0x04, 5, FIRST),
            (first + 8, 0x04, 9, FIRST),
            (first + 9, 0x05, 1, FIRST),
            // the second copy came after the run that stored the month
            (last, 0x06, 5, D),
            (last, 0x06, 2, D + 1),
            // the first second of the month is in, that of the next one and the last one before are not
            (first, 0x07, 5, D),
            (first, 0x07, 6, D),
            (DECEMBER, 0x08, 5, D),
            (DECEMBER, 0x08, 1, D),
            (first - 1, 0x09, 5, D),
            (first - 1, 0x09, 1, D),
        ],
    )
    .await;
}

// Property: with `sort` `events` the pairs of one month go by the events that both relays hold, the most first and two equal
// ones by their relays, page after page, each once; `largest` leaves the pairs between the relays with the most events of
// the month, two equal ones by their number in the registry, and the content groups stay those of every relay. Both are
// refused where they have no meaning. Source of truth: the pairs written here, by hand; docs/spec/api.md#res-stats.
#[tokio::test]
async fn most_shared_events_first() {
    let db = world().await;
    let q = query(&db).await;
    // the relays 1 (B), 2 (A), 3 (C) and 5 (OUTSIDE)
    let mut stored = Vec::new();
    for (a, b, n) in [(1, 2, 7), (1, 3, 9), (1, 5, 7), (2, 3, 1), (3, 5, 30)] {
        stored.push(format!("202609, {a}, {b}, {n}, {FIRST}"));
        stored.push(format!("202609, {b}, {a}, {n}, {FIRST}"));
    }
    for (relay, n) in [(1, 90), (2, 10), (3, 40), (5, 40)] {
        stored.push(format!("202609, {relay}, {relay}, {n}, {FIRST}"));
    }
    let stored: Vec<&str> = stored.iter().map(String::as_str).collect();
    insert(&db, "overlap", "month, r1, r2, n, as_of", &stored).await;
    let of = ["relay_a", "relay_b", "shared"];
    let walked = async |command: &str| -> Vec<Value> {
        let pages = walk(&db, &q, command, 2).await;
        let items = pages.iter().map(|page| items(page, &of));
        items
            .flat_map(|page| page.as_array().unwrap().clone())
            .collect()
    };
    let every = [
        json!([C, OUTSIDE, 30]),
        json!([B, C, 9]),
        json!([A, B, 7]),
        json!([B, OUTSIDE, 7]),
        json!([A, C, 1]),
    ];
    let month = "overlap --month 2026-09 --sort events";
    assert_eq!(walked(month).await, every);
    let of_c = format!("{month} --relay {C}");
    let of_c_first = [json!([C, OUTSIDE, 30]), json!([C, B, 9]), json!([C, A, 1])];
    assert_eq!(walked(&of_c).await, of_c_first);
    let largest = async |n: u16| walked(&format!("{month} --largest {n}")).await;
    assert_eq!(largest(2).await, [json!([B, C, 9])]);
    assert_eq!(
        largest(3).await,
        [
            json!([C, OUTSIDE, 30]),
            json!([B, C, 9]),
            json!([B, OUTSIDE, 7])
        ]
    );
    assert_eq!(largest(1_000).await, every);
    let groups = |doc: &Value| doc["groups"]["months"].clone();
    assert_eq!(
        groups(&whole(&db, &q, &format!("{month} --largest 2")).await),
        groups(&whole(&db, &q, month).await)
    );

    for (command, field) in [
        ("overlap --sort events".to_owned(), "sort"),
        ("replication --sort events".to_owned(), "sort"),
        ("delay --sort events".to_owned(), "sort"),
        ("no-holder-left --sort events".to_owned(), "sort"),
        (format!("{month} --relay-a {A} --relay-b {B}"), "sort"),
        (format!("overlap --largest 3 --relay {A}"), "largest"),
        ("overlap --largest 1".to_owned(), "largest"),
        ("overlap --largest 1001".to_owned(), "largest"),
        ("arrival-spread --sort events".to_owned(), "sort"),
        ("deletion-compliance --sort events".to_owned(), "sort"),
        (
            "selective-absence --since 2026-10 --until 2026-11 --sort events".to_owned(),
            "sort",
        ),
    ] {
        let refused = ask(&db, &q, &command, WHOLE).await;
        let Err(ReadError::InvalidFilter { errors }) = refused else {
            panic!("{command}: {refused:?}");
        };
        assert_eq!(errors[0].field, field, "{command}");
    }
}

// Property: a relay outside the stored set of a month gets its pairs from the sightings of the month, as the monthly
// job counts them, `form` says `direct`, and `stats relay` gives the same pairs; the relays of the set keep `table`. A
// month in which it has no event has no pair. With a budget below the sightings of the month that month alone is left
// out: `not_stored` names it with its recipe, on one page of a walk, and the pairs of the stored months stay, also in
// `stats relay`. Source of truth: the six events of `outside` by hand, and two stored months around them.
#[tokio::test]
async fn overlap_outside_top() {
    let db = world().await;
    outside(&db).await;
    let q = query(&db).await;
    let of = [
        "month", "relay_a", "relay_b", "shared", "events_a", "events_b", "form",
    ];
    let command = "overlap --relay wss://outside.example.com";
    let doc = whole(&db, &q, command).await;
    let with_a = json!(["2026-11", OUTSIDE, A, 1, 6, 80, "direct"]);
    let with_b = json!(["2026-11", OUTSIDE, B, 2, 6, 100, "direct"]);
    assert_eq!(items(&doc, &of), json!([with_a, with_b]));
    assert_eq!(doc["items"][1]["jaccard"], 2.0 / 104.0);
    assert_eq!(doc["not_stored"], json!([]));
    let pages = walk(&db, &q, command, 1).await;
    assert_eq!(items(&pages[1], &of), json!([with_b]));
    // the counted pairs have the order of the stored ones, also over two pages
    let most = format!("{command} --month 2026-11 --sort events");
    let pages = walk(&db, &q, &most, 1).await;
    let pages: Vec<Value> = pages.iter().map(|page| items(page, &of)).collect();
    assert_eq!(pages, [json!([with_b]), json!([with_a])]);
    let doc = whole(
        &db,
        &q,
        "overlap --relay wss://a.example.com --month 2026-11",
    )
    .await;
    assert_eq!(
        items(&doc, &of),
        json!([["2026-11", A, B, 60, 80, 100, "table"]])
    );
    let relay = whole(&db, &q, "relay wss://outside.example.com").await;
    let with = ["month", "relay", "shared", "form"];
    assert_eq!(
        rows(&relay["overlap"], &with),
        json!([["2026-11", A, 1, "direct"], ["2026-11", B, 2, "direct"]])
    );

    run(
        &db,
        &format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT {NOVEMBER} + number, SHA256(toString(number)), 1, 'req', 0, now64(3), {D}, 1 FROM numbers(100000)"
        ),
    )
    .await;
    let small = common::budget(50_000);
    let ask = OverlapAsk {
        relay: Some(url(OUTSIDE)),
        ..OverlapAsk::default()
    };
    let not_counted = json!([{"month": "2026-11", "recipe": 13}]);
    let alone = doc_of(stats::overlap(&q, &ask, WHOLE, small).await);
    assert_eq!(
        (&alone["items"], &alone["not_stored"], &alone["missing"]),
        (&json!([]), &not_counted, &json!({}))
    );
    let mut stored = Vec::new();
    for month in [202_610, 202_612] {
        for (a, b, n) in [(5, 5, 4), (5, 1, 2), (1, 5, 2)] {
            stored.push(format!("{month}, {a}, {b}, {n}, {FIRST}"));
        }
    }
    stored.push(format!("202612, 1, 1, 8, {FIRST}"));
    let stored: Vec<&str> = stored.iter().map(String::as_str).collect();
    insert(&db, "overlap", "month, r1, r2, n, as_of", &stored).await;
    let october = json!(["2026-10", OUTSIDE, B, 2, 4, 10, "table"]);
    let december = json!(["2026-12", OUTSIDE, B, 2, 4, 8, "table"]);
    let doc = doc_of(stats::overlap(&q, &ask, WHOLE, small).await);
    assert_eq!(items(&doc, &of), json!([october, december]));
    assert_eq!(doc["not_stored"], not_counted);
    let first = doc_of(stats::overlap(&q, &ask, page(1, None), small).await);
    let next = page(1, first["next"].as_str());
    let second = doc_of(stats::overlap(&q, &ask, next, small).await);
    assert_eq!(items(&first, &of), json!([october]));
    assert_eq!(first["not_stored"], json!([]));
    assert_eq!(items(&second, &of), json!([december]));
    assert_eq!(
        (&second["not_stored"], &second["next"]),
        (&not_counted, &Value::Null)
    );
    let ask = RelayAsk {
        url: url(OUTSIDE),
        range: Range::default(),
        as_of: None,
    };
    let enough = doc_of(stats::relay(&q, &ask, ANSWER).await);
    assert_eq!(enough["not_stored"], json!([]));
    let mut expected = enough.clone();
    let pairs = expected["overlap"].as_array_mut().unwrap();
    pairs.retain(|pair| pair["month"] != "2026-11");
    assert_eq!(pairs.len(), 2);
    expected["not_stored"] = not_counted;
    let cut_short = doc_of(stats::relay(&q, &ask, small).await);
    assert_eq!(cut_short, expected);
}

/// Longer than a stall of the shared server (`ANSWER`), and short enough to end a read that stands.
const A_MINUTE: Budget = Budget {
    max_time: Duration::from_secs(60),
    ..ANSWER
};

/// The content groups of `month`.
async fn groups_of(q: &Query, month: u32) -> Result<Value, ReadError> {
    let ask = OverlapAsk {
        range: Range::month(month),
        ..OverlapAsk::default()
    };
    let doc = stats::overlap(q, &ask, WHOLE, A_MINUTE).await?;
    Ok(serde_json::to_value(doc).unwrap()["groups"]["months"].take())
}

// Property: with 2 CPU slots, as `reads` has on a host with 4 cores, six reads of `overlap` that start together end
// within their time, round after round, and so does another read of `reader` beside them. The groups are right for the
// largest stored set: a chain of all its relays, not in the order of their numbers, is one group, and 500 pairs are
// 500. Source of truth: the pairs written here; docs/spec/flow.md#reader-limits, docs/spec/statistics.md#overlap.
#[tokio::test]
async fn overlap_reads_share_two_slots() {
    let db = world().await;
    run(
        &db,
        "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) \
         SELECT 1000 + number, concat('wss://r', leftPad(toString(number), 3, '0'), '.example.com'), 'clearnet', 1, \
                now64(3), 'test' FROM numbers(1000)",
    )
    .await;
    // 387 and 1,000 have no common factor, so the chain has each relay once
    for (month, pairs) in [
        (
            202_601,
            "SELECT number * 387 % 1000 AS a, (number + 1) * 387 % 1000 AS b FROM numbers(999)",
        ),
        (
            202_602,
            "SELECT number AS a, number + 500 AS b FROM numbers(500)",
        ),
    ] {
        run(
            &db,
            &format!(
                "INSERT INTO overlap (r1, month, r2, n, as_of) \
                 SELECT 1000 + p.1, {month}, 1000 + p.2, if(p.1 = p.2, 20000, 19900), {FIRST} FROM (\
                   SELECT arrayJoin([(a, b), (b, a)]) AS p FROM ({pairs}) \
                   UNION ALL SELECT (number, number) AS p FROM numbers(1000))"
            ),
        )
        .await;
    }
    let relay = |n: usize| format!("wss://r{n:03}.example.com");
    let chain: Vec<String> = (0..1000).map(relay).collect();
    let twos: Vec<[String; 2]> = (0..500).map(|n| [relay(n), relay(n + 500)]).collect();
    let chain = json!([{"month": "2026-01", "distinct_content_groups": 1, "joined": [chain]}]);
    let twos = json!([{"month": "2026-02", "distinct_content_groups": 500, "joined": twos}]);

    let q = query(&db).await;
    let (reader, slots) = (db.reader().await, format!("{}_slots", db.name()));
    run(
        &db,
        &format!("CREATE WORKLOAD {slots} IN all SETTINGS max_concurrent_threads = 2"),
    )
    .await;
    run(
        &db,
        &format!(
            "ALTER USER {reader} SETTINGS PROFILE 'bb_reader', PROFILE 'bb_reader_modes', workload = '{slots}' CONST"
        ),
    )
    .await;
    let workload = db.clickhouse_as(&reader);
    let workload = workload.query("SELECT toString(getSetting('workload'))");
    let workload: Result<String, _> = workload.fetch_one().await;
    let mut rounds = Vec::new();
    for _ in 0..5 {
        let six = [202_601, 202_602].repeat(3);
        let six = join_all(six.into_iter().map(|month| groups_of(&q, month)));
        let ask = ReplicationAsk::default();
        let other = stats::replication(&q, &ask, WHOLE, A_MINUTE);
        let (six, other) = tokio::join!(six, other);
        let ended = other.is_ok() && six.iter().all(Result::is_ok);
        rounds.push((six, other));
        if !ended {
            break;
        }
    }
    run(&db, &format!("DROP WORKLOAD {slots}")).await;
    assert_eq!(workload.unwrap(), slots);
    for (six, other) in rounds {
        for groups in six.chunks(2) {
            assert!(groups[0].as_ref().unwrap() == &chain, "{groups:?}");
            assert!(groups[1].as_ref().unwrap() == &twos, "{groups:?}");
        }
        assert!(!doc_of(other)["items"].as_array().unwrap().is_empty());
    }
}

// Property: a pair is in the answer once, with both containments; `relay_a` and `relay_b` ask for one pair in their
// order, 0 shared events is an answer when both are in the stored set, and a month where one is outside it, or with no
// stored set yet, is in `not_stored` with the recipe. The content groups follow the thresholds of the request, a value
// at the threshold joined. Source of truth: the rows of `monthly_rows` by hand; docs/spec/statistics.md#overlap.
#[tokio::test]
async fn pairs_and_groups() {
    let db = world().await;
    let q = query(&db).await;
    let of = [
        "month", "relay_a", "relay_b", "shared", "jaccard", "a_in_b", "b_in_a", "form",
    ];
    let doc = whole(&db, &q, "overlap").await;
    let october = json!(["2026-10", A, B, 5, 0.5, 1.0, 0.5, "table"]);
    let november = json!(["2026-11", A, B, 60, 0.5, 0.75, 0.6, "table"]);
    let with_c = json!(["2026-11", B, C, 40, 0.4, 0.4, 1.0, "table"]);
    assert_eq!(items(&doc, &of), json!([october, november, with_c]));
    assert_eq!(
        doc["params"],
        json!({"group_containment": 0.99, "group_min_shared": 10_000})
    );
    let groups = |doc: &Value| {
        rows(
            &doc["groups"]["months"],
            &["month", "distinct_content_groups", "joined"],
        )
    };
    assert_eq!(
        groups(&doc),
        json!([["2026-10", 2, []], ["2026-11", 3, []]])
    );
    for (thresholds, joined) in [
        (
            "--group-containment 0.6 --group-min-shared 60",
            json!(["2026-11", 2, [[A, B]]]),
        ),
        (
            "--group-containment 0.61 --group-min-shared 60",
            json!(["2026-11", 3, []]),
        ),
        (
            "--group-containment 0.6 --group-min-shared 61",
            json!(["2026-11", 3, []]),
        ),
        (
            "--group-containment 0.4 --group-min-shared 1",
            json!(["2026-11", 1, [[A, B, C]]]),
        ),
        (
            "--group-containment 0 --group-min-shared 0",
            json!(["2026-11", 1, [[A, B, C]]]),
        ),
    ] {
        let doc = whole(&db, &q, &format!("overlap --month 2026-11 {thresholds}")).await;
        assert_eq!(groups(&doc), json!([joined]), "{thresholds}");
    }

    let doc = whole(
        &db,
        &q,
        &format!("overlap --since all --relay-a {B} --relay-b {A}"),
    )
    .await;
    let turned = json!([
        ["2026-10", B, A, 5, 0.5, 0.5, 1.0, "table"],
        ["2026-11", B, A, 60, 0.5, 0.6, 0.75, "table"]
    ]);
    assert_eq!(items(&doc, &of), turned);
    assert_eq!(
        doc["not_stored"],
        json!([{"month": "2026-12", "recipe": 13}])
    );
    let doc = whole(
        &db,
        &q,
        &format!("overlap --month 2026-11 --relay-a {A} --relay-b {C}"),
    )
    .await;
    assert_eq!(items(&doc, &of[..4]), json!([["2026-11", A, C, 0]]));
    let doc = whole(
        &db,
        &q,
        &format!("overlap --since all --relay-a {A} --relay-b {OUTSIDE}"),
    )
    .await;
    assert_eq!((&doc["items"], &doc["missing"]), (&json!([]), &json!({})));
    let months = json!([["2026-10", 13], ["2026-11", 13], ["2026-12", 13]]);
    assert_eq!(rows(&doc["not_stored"], &["month", "recipe"]), months);

    // a month that is not stored, between two that are, is on one page of a walk
    let august = [
        "1, 202608, 1, 4, 20793",
        "2, 202608, 2, 4, 20793",
        "1, 202608, 2, 4, 20793",
        "2, 202608, 1, 4, 20793",
    ];
    insert(&db, "overlap", "r1, month, r2, n, as_of", &august).await;
    let command = format!("overlap --since all --relay-a {A} --relay-b {B}");
    let all = whole(&db, &q, &command).await;
    assert_eq!(
        items(&all, &["month"]),
        json!([["2026-08"], ["2026-10"], ["2026-11"]])
    );
    assert_eq!(
        rows(&all["not_stored"], &["month"]),
        json!([["2026-09"], ["2026-12"]])
    );
    for limit in 1..=3 {
        let pages = walk(&db, &q, &command, limit).await;
        let months = pages
            .iter()
            .flat_map(|p| p["not_stored"].as_array().unwrap().clone());
        assert_eq!(
            json!(months.collect::<Vec<_>>()),
            all["not_stored"],
            "{limit}"
        );
    }
}

/// `derived_state` says that the job keeps these months of `table`.
async fn keep(db: &TempDb, table: &str, months: &str) {
    run(
        db,
        &format!(
            "INSERT INTO derived_state (tbl, done_ins, epoch, canon, kept_months, state, updated) \
             SELECT '{table}', {D}, 1, max(version), [{months}], 'ok', now64(3) FROM relay_canon"
        ),
    )
    .await;
}

// Property: a month whose source was removed is answered as it was computed, and `kept` names it with the insert day of
// its rows; no other month is there, nor a kept month that the answer does not hold, and a month that two tables of one
// answer keep is there once. The questions kept per insert day have no such key. Source of truth: the fixture, and the
// sentence of docs/spec/statistics.md#month-kept.
#[tokio::test]
async fn kept_month_note() {
    let db = world().await;
    let q = query(&db).await;
    let commands = [
        "replication --count-by content_groups",
        "overlap",
        "relay wss://b.example.com",
        "deletion-compliance",
        "no-holder-left",
        "selective-absence",
    ];
    for command in commands {
        assert_eq!(whole(&db, &q, command).await["kept"], json!([]));
    }
    for table in MONTHLY {
        keep(&db, table, "202609, 202610").await;
    }
    let kept = json!([{
        "month": "2026-10",
        "as_of": "2026-12-06",
        "note": "computed on 2026-12-06, before the removal of its source"
    }]);
    for command in commands {
        assert_eq!(whole(&db, &q, command).await["kept"], kept, "{command}");
        let later = whole(&db, &q, &format!("{command} --since 2026-11")).await;
        assert_eq!(later["kept"], json!([]), "{command}");
    }
    assert_eq!(whole(&db, &q, "replication").await["kept"], json!([]));
    for command in ["events", "authors", "deletions"] {
        assert_eq!(whole(&db, &q, command).await.get("kept"), None);
    }
}

// Property: `canon_removed`, and `removed months` of `cite`, come from the tables that count relays: rows of removed
// months that a rebuild carried over in every table that counts none are in no answer, whichever table the answer
// reads, also where provenance was `off`; those of `overlap` are in the answer that reads it. Source of truth: the
// versions written here and docs/spec/api.md#cut.
#[tokio::test]
async fn canon_removed_counts_relays() {
    let db = world().await;
    let q = query(&db).await;
    let carried = async |tables: &str, version: u8| {
        run(
            &db,
            &format!(
                "INSERT INTO derived_state (tbl, done_ins, epoch, canon, canon_removed, kept_months, state, updated) \
                 SELECT toString(name), {D}, 1, max(version), {version}, [], 'ok', now64(3) FROM relay_canon \
                 ARRAY JOIN [{tables}] AS name GROUP BY name"
            ),
        )
        .await;
    };
    let cut = async |command: &str| {
        let answer = whole(&db, &q, command).await;
        let cited = answer["cite"]
            .as_str()
            .unwrap()
            .contains("(removed months 1)");
        (answer["cut"]["canon_removed"].clone(), cited)
    };
    carried(
        "'active_authors', 'author_dist', 'deletion_log', 'kind_day', 'seen_day'",
        1,
    )
    .await;
    for command in COMMANDS {
        assert_eq!(cut(command).await, (Value::Null, false), "{command}");
    }
    carried("'overlap'", 1).await;
    assert_eq!(cut("overlap").await, (json!(1), true));
    assert_eq!(cut("events --period day").await, (Value::Null, false));
}

// Property: an answer names those of its months that still count by an older relay map than `canon`, and `cite` says how
// many: not a month of the table outside the answer, nor one of a table that the answer does not read. With none the key
// is absent. Source of truth: the months written here and docs/spec/api.md#cut.
#[tokio::test]
async fn months_by_an_older_map_are_named() {
    let db = world().await;
    let q = query(&db).await;
    let cut = async |command: &str| {
        let answer = whole(&db, &q, command).await;
        let cite = answer["cite"].as_str().unwrap().to_owned();
        (answer["cut"].get("canon_old_months").cloned(), cite)
    };
    let (none, cite) = cut("overlap").await;
    assert_eq!(none, None);
    assert!(!cite.contains("older"), "{cite}");
    let month = month_of_overlap(&db).await;
    run(
        &db,
        &format!(
            "INSERT INTO derived_state (tbl, done_ins, epoch, canon, kept_months, moved_months, state, updated) \
             SELECT 'overlap', {D}, 1, max(version), [], [202001, {month}], 'ok', now64(3) FROM relay_canon"
        ),
    )
    .await;
    let named = format!("{}-{:02}", month / 100, month % 100);
    let (old, cite) = cut(&format!("overlap --since {named} --until {named}")).await;
    assert_eq!(old, Some(json!([named])));
    assert!(cite.contains(" (1 month by an older one) · "), "{cite}");
    let (none, _) = cut("events --period day").await;
    assert_eq!(none, None);
}

/// The newest month that `overlap` has.
async fn month_of_overlap(db: &TempDb) -> u32 {
    let sql = "SELECT toUInt32(max(month)) FROM overlap";
    db.clickhouse().query(sql).fetch_one().await.unwrap()
}

// Property: an answer over more months than the budget has weights for keeps each number and the relays that covered each
// month of those collected, with the same `cite`; `weighted_share` alone is null, and `missing` says why, never a 0. A
// page with fewer months has it, however far the last month of the answer is, which the `cite` names. Source of truth:
// the same answer with no limit; the rule of docs/spec/api.md#denominators for `low_coverage`.
#[tokio::test]
async fn whole_past_inside_the_budget() {
    let db = world().await;
    // 300,000 rows of 2026-11 with no event: the weights of 2026-12 read that month
    let many = "INSERT INTO relay_day (relay, day, ins, n) \
                SELECT 1 + number % 2, toDate(20758 + intDiv(number, 2) % 30), 1 + intDiv(number, 60), 0 FROM numbers(300000)";
    run(&db, many).await;
    let q = query(&db).await;
    let small = common::budget(100_000);
    let months = EventsAsk {
        groups: GroupsAsk {
            by: By::All,
            ..GroupsAsk::default()
        },
        period: Some(Period::Month),
        ..EventsAsk::default()
    };
    let events =
        async |page: Paging<'_>, budget| doc_of(stats::events(&q, &months, page, budget).await);
    let seen = ReplicationAsk::default();
    let kinds = async |budget| doc_of(stats::replication(&q, &seen, WHOLE, budget).await);
    for (whole, inside) in [
        (events(WHOLE, ANSWER).await, events(WHOLE, small).await),
        (kinds(ANSWER).await, kinds(small).await),
    ] {
        let mut want = whole.clone();
        let coverage = want["coverage"].as_array_mut().unwrap();
        assert!(coverage.len() >= 3, "{whole}");
        let weighed = |c: &Value| c["weighted_share"].is_number();
        assert!(coverage.iter().any(weighed), "{whole}");
        for month in coverage {
            let of = |field: &str| month[field].as_f64().unwrap();
            let low = of("relays_covered") / of("relays_collected") < 0.8;
            month["weighted_share"] = Value::Null;
            month["low_coverage"] = json!(low);
        }
        assert_eq!(whole["missing"], json!({}));
        want["missing"] = json!({"coverage.weighted_share": "over_budget"});
        assert_eq!(inside, want);
    }

    let whole = events(WHOLE, ANSWER).await;
    let first = events(page(1, None), small).await;
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    assert_eq!(first["coverage"], json!([whole["coverage"][0]]));
    assert_eq!(
        (&first["missing"], &first["cite"]),
        (&json!({}), &whole["cite"])
    );
}

// Property: a question whose table keeps only its last state refuses every `as_of`, also the newest day, with the
// recipe that computes it from the record; one kept per insert day refuses a day before the first one, before what
// `keep` left and after the newest one, and says which days it has. Each is `cut-not-kept`, exit 2. Source of truth:
// docs/spec/api.md#cut and the insert days of `world`.
#[tokio::test]
async fn as_of_not_kept() {
    let db = world().await;
    let q = query(&db).await;
    for (command, way) in [
        ("authors --as-of 2026-12-08", "12"),
        ("authors --as-of 2026-12-09", "12"),
        ("overlap --as-of 2026-12-08", "13"),
        (
            "author-volume --as-of 2026-12-08",
            "\"/docs/methods#author-volume\"",
        ),
        (
            "replication --count-by content_groups --as-of 2026-12-08",
            "\"/docs/methods#replication\"",
        ),
        (
            "replication --count-by held_at_last_audit --as-of 2026-12-08",
            "\"/docs/methods#replication\"",
        ),
        (
            "deletion-compliance --as-of 2026-12-08",
            "\"/docs/methods#deletion-compliance\"",
        ),
        (
            "no-holder-left --as-of 2026-12-09",
            "\"/docs/methods#no-holder-left\"",
        ),
        (
            "selective-absence --as-of 2026-12-08",
            "\"/docs/methods#selective-absence\"",
        ),
        (
            "relay-reach --as-of 2026-12-08",
            "\"/docs/methods#relay-reach\"",
        ),
        (
            "relay-census --as-of 2026-12-08",
            "\"/docs/methods#relay-census\"",
        ),
        (
            "one-group --as-of 2026-12-08",
            "\"/docs/methods#one-group\"",
        ),
    ] {
        let answer = ask(&db, &q, command, WHOLE).await;
        assert_eq!(answer.as_ref().unwrap_err().exit_code(), 2);
        let (kind, problem) = refused(answer);
        assert_eq!(
            (kind.as_str(), &problem["available"]),
            ("cut-not-kept", &Value::Null)
        );
        assert!(problem.to_string().contains(way), "{problem}");
    }
    let per_day = [
        "events",
        "cited",
        "replication",
        "deletions",
        "relay wss://b.example.com",
        "arrival-spread",
        "spot-checks",
    ];
    let refuses = async |day: &str, from: &str| {
        for command in per_day {
            let answer = ask(&db, &q, &format!("{command} --as-of {day}"), WHOLE).await;
            assert_eq!(answer.as_ref().unwrap_err().exit_code(), 2);
            let (kind, problem) = refused(answer);
            assert_eq!(kind, "cut-not-kept", "{command}");
            assert_eq!(problem["as_of"], day);
            let available = json!({"from": from, "to": "2026-12-09", "month_ends": []});
            assert_eq!(problem["available"], available, "{command}");
        }
    };
    refuses("2026-12-05", "2026-12-06").await;
    refuses("2026-12-10", "2026-12-06").await;
    assert_eq!(
        whole(&db, &q, "events --as-of 2026-12-06").await["cut"]["as_of"],
        "2026-12-06"
    );

    // the insert days from 2026-10-24 on, and `keep` removed the months up to 2026-11
    insert(
        &db,
        "kind_day",
        "day, kind, ins, n, bytes",
        &["20727, 1, 20750, 1, 1"],
    )
    .await;
    assert_eq!(
        whole(&db, &q, "events --as-of 2026-11-30").await["cut"]["as_of"],
        "2026-11-30"
    );
    insert(
        &db,
        "prune_log",
        "id, at, what, arg, state, updated",
        &[
            "1, now64(3), 'months', '[202612]', 'done', now64(3)",
            "2, now64(3), 'keep', '[202610, 202611]', 'done', now64(3)",
        ],
    )
    .await;
    refuses("2026-11-30", "2026-12-01").await;
    whole(&db, &q, "events --as-of 2026-12-01").await;
}

// Property: while one table of an answer is a day behind, the cut is the day that all of them have closed: each number,
// `cite` and `complete_to` are of that day, a later one is not kept yet, and a part whose table is already a day ahead
// is null with its word. A question that keeps only its last state stays at the day of its own table. When the table
// comes after, the newest day is back. Source of truth: the rows of `world` by insert day; docs/spec/api.md#cut.
#[tokio::test]
async fn one_table_a_day_behind() {
    let db = world().await;
    let q = query(&db).await;
    let events_28 = |doc: &Value| {
        let rows = items(doc, &["start", "kind", "events"]);
        let all = rows.as_array().unwrap().clone();
        let one = |row: &Value| row[0] == "2026-11-28" && row[1] == 1;
        all.into_iter().find(one).unwrap()[2].clone()
    };
    for table in ["coverage_month", "relay_day", "kind_day"] {
        assert_eq!(events_28(&whole(&db, &q, "events").await), 15);
        close(&db, &[table], D - 1).await;
        let doc = whole(&db, &q, "events").await;
        assert_eq!(events_28(&doc), 10, "{table}");
        assert_eq!(
            (&doc["cut"]["as_of"], &doc["complete_to"]),
            (&json!("2026-12-08"), &json!("2026-12-08"))
        );
        assert!(
            doc["cite"]
                .as_str()
                .unwrap()
                .ends_with("--as-of 2026-12-08")
        );
        let (kind, problem) = refused(ask(&db, &q, "events --as-of 2026-12-09", WHOLE).await);
        assert_eq!(
            (kind.as_str(), &problem["available"]["to"]),
            ("cut-not-kept", &json!("2026-12-08"))
        );
        assert_eq!(
            whole(&db, &q, "authors").await["cut"]["as_of"],
            "2026-12-09"
        );
        assert_eq!(
            whole(&db, &q, "overlap").await["cut"]["as_of"],
            "2026-12-09"
        );
        close(&db, &[table], D).await;
    }

    close(&db, &["relay_day"], D - 1).await;
    let doc = whole(&db, &q, "replication --month 2026-11 --kinds 1").await;
    assert_eq!(
        (&doc["cut"]["as_of"], &doc["items"][0]["one_relay_share"]),
        (&json!("2026-12-08"), &json!(0.75))
    );
    close(&db, &["relay_day"], D).await;

    close(&db, &["deletion_log"], D - 1).await;
    let doc = whole(&db, &q, "deletions").await;
    assert_eq!(doc["cut"]["as_of"], "2026-12-08");
    assert_eq!(
        items(&doc, &["month", "kind", "requests"]),
        json!([["2026-11", 5, 3], ["2026-11", 62, 1]])
    );
    close(&db, &["deletion_log"], D).await;

    close(&db, &["relay_kind_month"], D - 1).await;
    let doc = whole(&db, &q, "relay wss://b.example.com --month 2026-11").await;
    assert_eq!(
        rows(&doc["days"], &["day", "events"]),
        json!([["2026-11-28", 10]])
    );
    assert_eq!(
        rows(&doc["kinds"], &["kind", "events"]),
        json!([[1, 8], [7, 2]])
    );
    let word = "not_kept_per_insert_day";
    assert_eq!(
        doc["missing"],
        json!({"since": word, "seen_on_no_other": word, "overlap": word})
    );
}

/// An event: the byte of its id, the kind, the author, `created_at`, the `d` tag.
type Stored = (&'static str, u16, &'static str, u64, &'static str);

const AUTHOR: &str = "11";

/// The bodies `stored`, their locator rows, and the winners of those that a later version replaces.
async fn bodies(db: &TempDb, stored: &[Stored]) {
    for (id, kind, author, at, d) in stored {
        let (id, author) = (id.repeat(32 / (id.len() / 2)), author.repeat(32));
        let tags = if d.is_empty() {
            "[]".to_owned()
        } else {
            format!("[['d', '{d}']]")
        };
        let ins = common::INS;
        run(
            db,
            &format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 VALUES ({kind}, unhex('{author}'), {at}, unhex('{id}'), unhex(repeat('00', 64)), {tags}, 'x', 1, \
                 'full', {ins})"
            ),
        )
        .await;
        if *kind != 1 {
            run(
                db,
                &format!(
                    "INSERT INTO current SELECT {kind}, unhex('{author}'), '{d}', \
                     tuple(toUInt64({at}), bitNot(toFixedString(unhex('{id}'), 32))), 1"
                ),
            )
            .await;
        }
    }
    common::rebuild(db, &[Locator::IdIndex]).await;
}

// Property: `targets` and `marked` are the row of the log for the insert day of the answer, the one written last, also
// for an `as_of` of an earlier closed day; a day with no row has none, with the word for it. The requests of each month
// come beside them, and no read touches the events, the requests or the current events themselves. Where the installation
// stores no request, or has stored them without their tags, also in an earlier period, both are null with their word and
// the requests of each month stay. Source of truth: the rows written here, `system.query_log`;
// docs/spec/api.md#res-stats and #conventions.
#[tokio::test]
async fn targets_and_marked() {
    let db = world().await;
    insert(
        &db,
        "deletion_log",
        "insert_day, ids_stored, ids_not_stored, coordinates, vanish_requests, marked_by_id, marked_by_coordinate, \
         marked_by_vanish, at",
        &[
            "20796, 9, 9, 9, 9, 9, 9, 9, '2037-01-01 00:00:00.000'",
            "20796, 1, 2, 3, 4, 5, 6, 7, '2037-01-02 00:00:00.000'",
            "20795, 10, 20, 30, 40, 50, 60, 70, '2036-01-02 00:00:00.000'",
        ],
    )
    .await;
    let targets =
        |n: u64| json!({"id": n, "id_not_stored": 2 * n, "coordinate": 3 * n, "vanish": 4 * n});
    let marks = |n: u64| {
        json!({
            "deletion_requested_by_id": 5 * n,
            "deletion_requested_by_coordinate": 6 * n,
            "vanish_requested": 7 * n
        })
    };
    let marked = marks(1);

    let q = query(&db).await;
    let reads = common::Reads::from_now(&db).await;
    let doc = whole(&db, &q, "deletions").await;
    let of_months = json!([["2026-11", 5, 3], ["2026-11", 62, 1], ["2026-12", 5, 2]]);
    let of = ["month", "kind", "requests"];
    assert_eq!(items(&doc, &of), of_months);
    assert_eq!((&doc["targets"], &doc["marked"]), (&targets(1), &marked));
    assert_eq!(doc["missing"], json!({}));
    let reads = reads.all_so_far(&db).await;
    assert!(reads.iter().any(|read| read.reads("deletion_log")));
    for table in ["events", "id_index", "deletion", "current"] {
        assert!(
            !reads.iter().any(|read| read.reads(table)),
            "{table}: {reads:?}"
        );
    }

    let before = whole(&db, &q, "deletions --as-of 2026-12-08").await;
    assert_eq!(
        (&before["targets"], &before["marked"]),
        (&targets(10), &marks(10))
    );
    assert_eq!(before["missing"], json!({}));
    let none = whole(&db, &q, "deletions --as-of 2026-12-07").await;
    let word = "not_kept_per_insert_day";
    assert_eq!(
        (&none["targets"], &none["marked"]),
        (&Value::Null, &Value::Null)
    );
    assert_eq!(none["missing"], json!({"targets": word, "marked": word}));

    let unknown = |doc: &Value, word: &str| {
        assert_eq!(items(doc, &of), of_months, "{word}");
        assert_eq!(
            (&doc["targets"], &doc["marked"]),
            (&Value::Null, &Value::Null)
        );
        assert_eq!(doc["missing"], json!({"targets": word, "marked": word}));
    };
    for (kind, level, word) in [
        (5, Level::Skip, "not_collected"),
        (62, Level::Meta, "not_measured"),
    ] {
        let kinds = KindPolicy::new(&[(Selector::Kind(Kind(kind)), level)], Level::Full).unwrap();
        let q = query_storing(&db, kinds).await;
        unknown(&whole(&db, &q, "deletions").await, word);
    }
    // an import at `meta` of a kind that marks no event, then of one that does
    for (run, kinds, is_known) in [(8, "[7, 1984]", true), (9, "[62]", false)] {
        let row = format!("{run}, {kinds}");
        insert(&db, "imports", "id, meta_kinds", &[&row]).await;
        let doc = whole(&db, &q, "deletions").await;
        if is_known {
            assert_eq!((&doc["marked"], &doc["missing"]), (&marked, &json!({})));
            assert!(doc["targets"].is_object());
        } else {
            unknown(&doc, "not_measured");
        }
    }
    // no import at `meta` is left, so the period alone holds them
    run(&db, "TRUNCATE TABLE imports").await;
    insert(
        &db,
        "config_log",
        "at, provenance, levels, since",
        &[&format!(
            "{}, 'all', '{{\"default\":\"full\",\"5\":\"meta\"}}', 0",
            u64::from(FIRST) * DAY - 9
        )],
    )
    .await;
    let q = query(&db).await;
    unknown(&whole(&db, &q, "deletions").await, "not_measured");
}

// Property: the answer has the events of the insert day `as_of`, by the different authors of the reference asked for, then
// by id, each with its six numbers; one that is stored has its signed event, its level and its marks, and one that is not
// has its id and null in their place. A count whose kinds the installation stored without tags or not at all on that
// day is null with its word, and so is the list of such a reference. Source of truth: the rows of `cited_day`,
// `config_log` and `events` written by hand; docs/spec/api.md#res-stats, docs/spec/statistics.md#not-known.
#[tokio::test]
async fn cited_events_of_a_day() {
    let db = world().await;
    // a gift wrap is of a restricted kind
    let stored = [
        ("c1", 1, AUTHOR, 1_795_824_000, ""),
        ("c3", 1059, AUTHOR, 1_795_824_000, ""),
    ];
    bodies(&db, &stored).await;
    let q = query(&db).await;
    let id = |byte: &str| byte.repeat(32);
    let counts = [
        "id",
        "authors",
        "replies",
        "quotes",
        "reactions",
        "reposts",
        "zaps",
    ];
    let any = whole(&db, &q, "cited").await;
    let want = json!([
        [id("c2"), 9, 2, 0, 8, 1, 0],
        [id("c1"), 5, 5, 1, 0, 0, 0],
        [id("c3"), 5, 0, 0, 0, 0, 5]
    ]);
    assert_eq!(items(&any, &counts), want);
    assert_eq!(any["params"], json!({"reference": "any"}));
    let stored = &any["items"][1];
    assert_eq!(
        (&stored["event"]["id"], &stored["event"]["pubkey"]),
        (&json!(id("c1")), &json!(AUTHOR.repeat(32)))
    );
    assert_eq!(
        (&stored["event"]["content"], &stored["level"]),
        (&json!("x"), &json!("full"))
    );
    assert_eq!(stored["marks"]["expired"], false);
    for field in ["event", "level", "marks"] {
        assert_eq!(any["items"][0][field], Value::Null, "{field}");
    }
    let replies = whole(&db, &q, "cited --reference reply").await;
    let want = json!([[id("c1"), 5, 5, 1, 0, 0, 0], [id("c2"), 2, 2, 0, 8, 1, 0]]);
    assert_eq!(items(&replies, &counts), want);
    let before = whole(&db, &q, "cited --as-of 2026-12-08").await;
    assert_eq!(items(&before, &["id", "authors"]), json!([[id("c1"), 1]]));
    // those of the record alone, each with the place that it has among all of them, on one page and over pages
    let own = whole(&db, &q, "cited --only stored").await;
    let want = json!([[id("c1"), 5, 5, 1, 0, 0, 0], [id("c3"), 5, 0, 0, 0, 0, 5]]);
    assert_eq!(items(&own, &counts), want);
    assert_eq!(own["params"], json!({"reference": "any", "only": "stored"}));
    let cite = own["cite"].as_str().unwrap();
    assert!(
        cite.contains("reference any, only stored") && cite.contains(" --only stored"),
        "{cite}"
    );
    // a reader without a token sees no event of a restricted kind, here as in the list of all
    let public = common::anonymous(&db).await;
    let all = whole(&db, &public, "cited").await;
    assert_eq!(all["items"][2]["event"], Value::Null);
    let own = whole(&db, &public, "cited --only stored").await;
    assert_eq!(items(&own, &["id"]), json!([[id("c1")]]));
    let none = whole(&db, &q, "cited --reference quote").await;
    assert_eq!((&none["items"], &none["missing"]), (&json!([]), &json!({})));

    let levels = [
        (Selector::Kind(Kind(9735)), Level::Skip),
        (Selector::Kind(Kind(7)), Level::Meta),
    ];
    let q = query_storing(&db, KindPolicy::new(&levels, Level::Full).unwrap()).await;
    // the levels of today change no number of a day that had both kinds with their tags
    let today = whole(&db, &q, "cited").await;
    assert_eq!(items(&today, &counts), items(&any, &counts));
    assert_eq!(today["missing"], any["missing"]);
    let of_the_day = format!(
        "{}, 'all', '{{\"default\":\"full\",\"7\":\"meta\",\"9735\":\"skip\"}}', 0",
        u64::from(D) * DAY
    );
    insert(
        &db,
        "config_log",
        "at, provenance, levels, since",
        &[&of_the_day],
    )
    .await;
    let any = whole(&db, &q, "cited").await;
    let words = json!({"items.reactions": "not_measured", "items.zaps": "not_collected",
                       "items.ranked": "not_measured"});
    assert_eq!(any["missing"], words);
    let want = json!([id("c2"), 9, 2, 0, null, 1, null]);
    assert_eq!(items(&any, &counts)[0], want);
    for (reference, word) in [("zap", "not_collected"), ("reaction", "not_measured")] {
        let command = format!("cited --reference {reference}");
        let doc = whole(&db, &q, &command).await;
        let (list, missing) = (&doc["items"], &doc["missing"]);
        assert_eq!((list, missing), (&Value::Null, &json!({"items": word})));
    }
}

// Property: a count of a day has beside it the authors that the ranking of its rows puts above the floor, with that run,
// also when a newer one has other keys and its own keys are gone. A day counted with no ranking says so, and so does an
// installation with no seeds, whatever the rows hold. The order stays that of all authors. Source of truth: the rows of
// `cited_day` and `rank_runs` written by hand; docs/spec/api.md#res-stats.
#[tokio::test]
async fn cited_by_ranked_authors() {
    let db = world().await;
    let row =
        |ins: u16, id: &str, n: &str| format!("{ins}, 'quote', unhex(repeat('{id}', 32)), {n}");
    insert(
        &db,
        "cited_day",
        "ins, ref, target, authors, ranked, replies, quotes, reactions, reposts, zaps, run",
        &[
            &row(D, "c1", "3, 0, 0, 3, 0, 0, 0, 5"),
            &row(D, "c2", "2, 2, 0, 2, 0, 0, 0, 5"),
            &row(D - 1, "c1", "1, 0, 0, 1, 0, 0, 0, 0"),
        ],
    )
    .await;
    bodies(&db, &[("c2", 1, AUTHOR, 1_795_824_000, "")]).await;
    let key = |n: u8| Ranked {
        pubkey: [n; 32],
        score: 0.5,
        rank: 100,
    };
    for (run, as_of) in [(5, D - 1), (6, D)] {
        let keys = vec![key(1), key(2)];
        let ranking = Ranking::of(run, keys, vec![([1; 32], [2; 32])]);
        Ranking { as_of, ..ranking }.write(&db).await;
    }
    run(&db, "ALTER TABLE rank DROP PARTITION 5").await;
    let q = query(&db).await;
    let ranks = query(&db).await.ranking(true);
    let command = "cited --reference quote";
    let day = whole(&db, &ranks, command).await;
    let id = |byte: &str| byte.repeat(32);
    let fields = ["id", "authors", "ranked"];
    assert_eq!(
        items(&day, &fields),
        json!([[id("c1"), 3, 0], [id("c2"), 2, 2]])
    );
    assert_eq!(day["missing"], json!({}));
    let ranking = &day["ranking"];
    let run = (&ranking["run"], &ranking["as_of"], &ranking["nodes"]);
    assert_eq!(run, (&json!(5), &json!("2026-12-08"), &json!(2)));
    assert_eq!(ranking["seeds"].as_array().unwrap().len(), 1);
    // the events of the record alone have the same numbers, of the same run
    let own = whole(&db, &ranks, &format!("{command} --only stored")).await;
    assert_eq!(items(&own, &fields), json!([[id("c2"), 2, 2]]));
    assert_eq!((&own["ranking"], &own["missing"]), (ranking, &json!({})));

    let before = whole(&db, &ranks, &format!("{command} --as-of 2026-12-08")).await;
    let unseeded = whole(&db, &q, command).await;
    let word = json!({"items.ranked": "not_measured"});
    for (doc, authors) in [(&before, vec![1]), (&unseeded, vec![3, 2])] {
        let want: Vec<Value> = authors.iter().map(|n| json!([n, null])).collect();
        assert_eq!(items(doc, &["authors", "ranked"]), json!(want));
        assert_eq!((&doc["ranking"], &doc["missing"]), (&Value::Null, &word));
    }
}

// Property: the events of a page have at most 1 MiB: where the bodies of a page have no room, the page has fewer items and
// a `next`, and the walk gives each event once, in its order, with its body. Source of truth: the rows of `cited_day`, and
// three events of 600,000 bytes written by hand; docs/spec/api.md#page-bytes.
#[tokio::test]
async fn cited_page_of_large_events() {
    let db = world().await;
    for id in ["c1", "c2", "c3"] {
        run(
            &db,
            &format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 VALUES (1, unhex(repeat('{AUTHOR}', 32)), 1795824000, unhex(repeat('{id}', 32)), \
                 unhex(repeat('00', 64)), [], repeat('x', 600000), 600000, 'full', {})",
                common::INS
            ),
        )
        .await;
    }
    common::rebuild(&db, &[Locator::IdIndex]).await;
    let q = query(&db).await;
    let mut ids = Vec::new();
    for page in walk(&db, &q, "cited", 100).await {
        for item in page["items"].as_array().unwrap() {
            assert_eq!(item["event"]["content"].as_str().unwrap().len(), 600_000);
            ids.push(item["id"].as_str().unwrap()[..2].to_owned());
        }
    }
    assert_eq!(ids, ["c2", "c1", "c3"]);
    let pages = walk(&db, &q, "cited --only stored", 1).await;
    let ids: Vec<&Value> = pages
        .iter()
        .map(|page| &page["items"][0]["authors"])
        .collect();
    assert_eq!(ids, [9, 5, 5]);
}

// Property: a list whose events do not fit the budget has every row with its numbers: the first events are looked up, a row
// after them says that nobody knows whether its event is stored, and `missing` says why. Source of truth: the rows written
// by hand: the first 25 ids lie beside each other in the index, and each of the others in a place of its own;
// docs/spec/api.md#extras.
#[tokio::test]
async fn cited_events_are_an_extra_of_the_list() {
    let db = world().await;
    for sql in [
        "INSERT INTO id_index (id8, created_at, kind, pk4) \
         SELECT substring(SHA256(toString(number)), 1, 8), 1795824000, 1, unhex('aaaaaaaa') FROM numbers(100000)"
            .to_owned(),
        format!(
            "INSERT INTO cited_day (ins, ref, target, authors, ranked, run, replies, quotes, reactions, reposts, zaps) \
             SELECT {D}, 'quote', if(number < 25, unhex(leftPad(hex(number), 64, '0')), SHA256(concat('x', toString(number)))), \
             100 - number, 0, 0, 0, 100 - number, 0, 0, 0 FROM numbers(50)"
        ),
    ] {
        run(&db, &sql).await;
    }
    let q = query(&db).await;
    let ask = CitedAsk {
        reference: Reference::Quote,
        ..CitedAsk::default()
    };
    let read = async |budget| doc_of(stats::cited(&q, &ask, WHOLE, budget).await);
    let (whole, inside) = (read(ANSWER).await, read(common::budget(4_000)).await);
    let mut want = whole.clone();
    for item in &mut want["items"].as_array_mut().unwrap()[25..] {
        assert_eq!(item["stored"], false);
        item["stored"] = Value::Null;
    }
    want["missing"]["items.event"] = json!("over_budget");
    assert_eq!(inside, want);

    // While the index is built again it proves no miss: the list stands, and says of no event that it is not stored.
    let begun = "INSERT INTO derived (tbl, done_ins, state, since, updated) \
                 VALUES ('id_index', 0, 'rebuilding', now(), now())";
    db.postgres().execute(begun, &[]).await.unwrap();
    let rebuilt = read(ANSWER).await;
    for item in want["items"].as_array_mut().unwrap() {
        item["stored"] = Value::Null;
    }
    want["missing"]["items.event"] = json!("not_measured");
    assert_eq!(rebuilt, want);
    let only = CitedAsk {
        only: Some(Only::Stored),
        ..ask
    };
    let refused = stats::cited(&q, &only, WHOLE, ANSWER).await.unwrap_err();
    assert!(
        matches!(refused, ReadError::IndexIncomplete(_)),
        "{refused}"
    );
}

// Property: an empty answer says why it is empty: `[]` when nothing exists, null with `not_collected` when none of the
// kinds asked for is stored, collect does not run or it does not read the relay asked for, and with `not_recorded` when
// the numbers come from sightings that the installation did not record. A list with rows is never null. Source of truth: docs/spec/api.md#res-stats, "An
// empty answer".
#[tokio::test]
async fn empty_says_why() {
    let db = world().await;
    let empty = async |q: &Query, command: &str, word: Option<&str>| {
        let doc = whole(&db, q, command).await;
        let missing = word.map_or(json!({}), |word| json!({"items": word}));
        let items = if word.is_none() {
            json!([])
        } else {
            Value::Null
        };
        assert_eq!(
            (&doc["items"], &doc["missing"]),
            (&items, &missing),
            "{command}"
        );
        assert!(
            doc["cite"]
                .as_str()
                .unwrap()
                .contains(" · denominator none · ")
        );
        assert_eq!(doc["next"], Value::Null);
    };
    let nothing = [
        "events --kinds 4",
        "events --month 2026-01",
        "replication --kinds 4",
        "authors --since 2027-01-01 --until 2027-01-31",
        "deletions --month 2026-01",
        "overlap --month 2026-01",
        "one-group --month 2026-01",
    ];
    let q = query(&db).await;
    for command in nothing {
        empty(&q, command, None).await;
    }
    // a range inside one month holds no month
    empty(
        &q,
        "replication --since 2026-11-02 --until 2026-11-30",
        None,
    )
    .await;

    let kinds = KindPolicy::new(&[(Selector::Kind(Kind(4)), Level::Skip)], Level::Full).unwrap();
    let q = query_storing(&db, kinds).await;
    empty(&q, "events --kinds 4", Some("not_collected")).await;
    empty(&q, "replication --kinds 4", Some("not_collected")).await;
    empty(&q, "events --kinds 4,6", None).await;

    let census = Collect {
        runs: false,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: Relays::Discovered,
    };
    let q = query_of(&db, census).await;
    for command in nothing {
        empty(&q, command, Some("not_collected")).await;
    }
    assert!(whole(&db, &q, "events").await["items"].is_array());

    let q = query(&db).await;
    let dormant = whole(&db, &q, "relay wss://dormant.example.com --month 2026-10").await;
    let word = "not_collected";
    let lists = [
        "since",
        "days",
        "kinds",
        "seen_on_no_other",
        "arrival_delay",
        "removals",
        "overlap",
    ];
    for list in lists {
        assert_eq!(dormant[list], Value::Null, "{list}");
        assert_eq!(dormant["missing"][list], word, "{list}");
    }
    assert_eq!(dormant["missing"].as_object().unwrap().len(), lists.len());
    let command = "overlap --relay wss://dormant.example.com";
    empty(&q, command, Some(word)).await;
    // collect reads this one, and it had no event in that month
    let read = whole(&db, &q, "relay wss://c.example.com --month 2026-10").await;
    assert_eq!((&read["days"], &read["overlap"]), (&json!([]), &json!([])));

    provenance_off(&db).await;
    empty(&q, "replication --kinds 4", Some("not_recorded")).await;
    // no event is of that month, so none lacks its sightings
    empty(&q, "overlap --month 2026-01", None).await;
    empty(&q, "events --kinds 4", None).await;
    // up to the day before it, all was recorded
    empty(&q, "replication --kinds 4 --as-of 2026-12-08", None).await;
}

// the_first_day. Property: a record that began today has its first numbers at 00:30 UTC of the next day; the index, each
// question and the coverage say so, with the command that answers now; a core that keeps its answers says at each
// question when that is now. Source of truth: docs/spec/api.md#first-count and #kept; the midnights by hand.
#[tokio::test]
async fn the_first_day() {
    let db = world().await;
    run(&db, "TRUNCATE TABLE derived_state").await;
    let q = query(&db).await.keeping(Duration::ZERO);
    run(&db, "TRUNCATE TABLE imports").await;
    // the second record tells what the first answer would, had it been kept
    for (at, ends) in [
        ("now64(3)", None),
        (
            "toDateTime64('2099-02-28 13:00:00', 3)",
            Some(4_076_008_200_000),
        ),
    ] {
        run(&db, "TRUNCATE TABLE config_log").await;
        insert(
            &db,
            "config_log",
            "at, config_hash, provenance, levels",
            &[&format!("{at}, unhex(repeat('ab', 32)), 'all', '{{}}'")],
        )
        .await;
        let began = "SELECT toUnixTimestamp64Milli(max(at)) FROM config_log";
        let began: i64 = db.clickhouse().query(began).fetch_one().await.unwrap();
        let counted = (began.div_euclid(86_400_000) + 1) * 86_400_000 + 1_800_000;
        assert_eq!(ends.unwrap_or(counted), counted);
        let index = doc_of(stats::index(&q, ANSWER).await);
        let every = CoverageFilter::default();
        let coverage = q.coverage(CoverageBy::Month, &every, 10, None, ANSWER);
        let coverage = doc_of(coverage.await);
        let problem = refused(ask(&db, &q, "overlap", WHOLE).await).1;
        for doc in [&index, &coverage, &problem] {
            let first = &doc["first_count"];
            assert_eq!(first["at_ms"], json!(counted), "{first}");
            assert!(first["in_s"].as_i64().unwrap() > 0, "{first}");
            if ends.is_none() {
                let wait = first["in_s"].as_i64().unwrap();
                assert!(wait <= (counted - began) / 1_000, "{first}");
            }
            assert_eq!(first["period"], "day", "{first}");
            assert_eq!(first["meanwhile"], "bigbrotr query '{}' --count --by kind");
        }
        assert_eq!(problem["retry_after_s"], problem["first_count"]["in_s"]);
    }
}

// the_first_month. Property: a question of whole months, where days are counted and none of the months that it asks for is,
// waits for the first run of the job that can have one, at the hour that maintain gives: with rows of one that ended the
// run after the last counted day; with none and no history the one after the first day of the next month; with history
// the next one. It does so while the first rebuild runs and after it, which gives each table its day also when no month
// had ended (the state of `rebuild::a_first_month_after_the_first_rebuild`, which the jobs write). A month before 2020
// makes nothing due and is `not_measured`. Once a month had its run, one that found nothing to write too, its list is
// empty, while a later month waits; the parts of the document of one relay have `not_yet` until then. Source of truth:
// docs/spec/api.md#first-count, docs/spec/statistics.md#monthly; the hours by hand, `date -u -d '2039-02-28 03:00' +%s`.
#[tokio::test]
async fn the_first_month() {
    // 2039-02-27
    const CUT: u16 = 25_259;
    let db = world().await;
    let q = query(&db).await;
    let of_days = [
        "derived_state",
        "relay_day",
        "kind_day",
        "replication",
        "config_log",
    ];
    for table in of_days.iter().chain(&MONTHLY) {
        run(&db, &format!("TRUNCATE TABLE {table}")).await;
    }
    close(&db, &DAILY, CUT).await;
    let today = unix_ms(SystemTime::now()) / 86_400_000 * 86_400;
    let next = json!([{ "job": "backup", "at_ms": 0 }, { "job": "monthly", "at_ms": (today + 10_800) * 1_000 }]);
    let sql = format!(
        "INSERT INTO role_status (role, at, state, since, fields) VALUES \
         ('maintain', now(), 'running', now(), jsonb_build_object('next', '{next}'::jsonb))"
    );
    db.postgres().batch_execute(&sql).await.unwrap();
    let history = |at: u32, since: u64| {
        let db = &db;
        async move {
            let levels = r#"{"default":"full"}"#;
            let row = format!("{at}, unhex(repeat('ab', 32)), 'all', '{levels}', {since}");
            let columns = "at, config_hash, provenance, levels, since";
            insert(db, "config_log", columns, &[&row]).await;
        }
    };
    let pairs = async |month: u32| {
        let row = format!("{month}, 1, 1, 25255, 1");
        insert(&db, "replication", "month, kind, k, ins, delta", &[&row]).await;
    };
    let events = async |day: u16| {
        let row = format!("{day}, 1, 25255, 1");
        insert(&db, "kind_day", "day, kind, ins, n", &[&row]).await;
    };
    let first = async |command: &str| {
        let problem = refused(ask(&db, &q, command, WHOLE).await).1;
        let first = &problem["first_count"];
        assert_eq!(first["period"], "month", "{command}");
        assert_eq!(problem["retry_after_s"], first["in_s"], "{command}");
        let detail = problem["detail"].as_str().unwrap();
        assert!(detail.starts_with("a month is counted after its end, at the earliest at "));
        first["at_ms"].as_i64().unwrap() / 1_000
    };
    let monthly = [
        "overlap",
        "replication --count-by content_groups",
        "deletion-compliance",
        "no-holder-left",
        "selective-absence",
        "one-group",
    ];
    let (due, next_month) = (2_182_474_800, 2_182_647_600);
    history(1, u64::MAX).await;
    // the month of the last counted day, which has not ended
    pairs(203_902).await;
    events(25_252).await;
    for (day, state) in [(0, "rebuilding"), (CUT, "ok")] {
        for table in MONTHLY {
            done(&db, table, day, state).await;
        }
        for command in monthly.into_iter().chain(["author-volume"]) {
            assert_eq!(first(command).await, next_month, "{command} {state}");
        }
    }
    let missing = async |command: &str, field: &str| {
        let doc = whole(&db, &q, command).await;
        assert_eq!(doc[field], Value::Null, "{command} {field}: {doc}");
        doc["missing"][field].clone()
    };
    // 2019-04-14
    pairs(201_904).await;
    events(18_000).await;
    for command in monthly.into_iter().chain(["author-volume"]) {
        let all = format!("{command} --since all");
        assert_eq!(first(&all).await, next_month, "{command}");
        let old = format!("{command} --month 2019-04");
        assert_eq!(missing(&old, "items").await, "not_measured", "{command}");
    }
    history(2, 0).await;
    for command in ["overlap", "author-volume"] {
        let tomorrow = first(command).await;
        let ends = [today + 97_200, today + 183_600];
        assert!(ends.contains(&tomorrow), "{command}: {tomorrow}");
    }
    // 2039-01-20
    pairs(203_901).await;
    events(25_221).await;
    // also where collect does not run and an import brought the events
    let collect = Collect {
        runs: false,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: Relays::Discovered,
    };
    let imports = query_of(&db, collect).await;
    for command in monthly.into_iter().chain(["author-volume"]) {
        assert_eq!(first(command).await, due, "{command}");
        let problem = refused(ask(&db, &imports, command, WHOLE).await).1;
        assert_eq!(problem["first_count"]["period"], "month", "{command}");
    }

    let relay = "relay wss://b.example.com";
    for part in ["overlap", "seen_on_no_other"] {
        assert_eq!(missing(relay, part).await, "not_yet", "{part}");
    }
    // January had its run, and nothing to write
    let runs = MONTHLY.map(|table| format!("('monthly:{table}', 'done', '{{\"203901\": {CUT}}}')"));
    let sql = format!(
        "INSERT INTO job (name, state, checkpoint) VALUES {}",
        runs.join(", ")
    );
    db.postgres().batch_execute(&sql).await.unwrap();
    close(&db, &MONTHLY, CUT).await;
    for command in monthly.into_iter().chain(["author-volume"]) {
        let doc = whole(&db, &q, command).await;
        assert_eq!(
            (&doc["items"], &doc["missing"]["items"]),
            (&json!([]), &Value::Null),
            "{command}"
        );
        let february = format!("{command} --month 2039-02");
        assert_eq!(first(&february).await, next_month, "{command}");
        // a month with no event has no run, and its list is empty
        let none = whole(&db, &q, &format!("{command} --month 2038-07")).await;
        assert_eq!(none["items"], json!([]), "{command}");
    }
    for part in ["overlap", "seen_on_no_other"] {
        assert_eq!(whole(&db, &q, relay).await[part], json!([]), "{part}");
    }
}

// Property: before the first closed day of the tables that serve it a question has no answer: `statistics-unavailable`,
// exit 1, never an empty list. With them and no day of the others the answer has its numbers, a null part with its word
// for each table that has not run, and no denominator. A table that is being rebuilt answers its last good state and
// says so. Source of truth: docs/spec/api.md#res-stats and #cut, and the tables that each question reads.
#[tokio::test]
async fn before_the_first_day() {
    let db = world().await;
    run(&db, "TRUNCATE TABLE derived_state").await;
    run(&db, "TRUNCATE TABLE deletion_log").await;
    let q = query(&db).await;
    for command in COMMANDS {
        let answer = ask(&db, &q, command, WHOLE).await;
        assert_eq!(answer.as_ref().unwrap_err().exit_code(), 1);
        let (kind, problem) = refused(answer);
        assert_eq!(
            (kind.as_str(), &problem["status"]),
            ("statistics-unavailable", &json!(503))
        );
    }

    let documented = include_str!("../../core/tests/problems.jsonl").lines();
    let mut documented = documented.map(|line| serde_json::from_str::<Value>(line).unwrap());
    let kind = "/docs/problems#statistics-unavailable";
    let documented = documented.find(|p| p["type"] == kind).unwrap();
    let problem = refused(ask(&db, &q, "events", WHOLE).await).1;
    assert_eq!(problem, documented);

    close(&db, &["kind_day", "active_authors"], D).await;
    let events = whole(&db, &q, "events --since all").await;
    assert_eq!(
        (
            &events["coverage"],
            events["items"].as_array().unwrap().len()
        ),
        (&json!([]), 8)
    );
    assert!(
        events["cite"]
            .as_str()
            .unwrap()
            .contains(" · denominator none · ")
    );
    // `as_of` 0 is "no closed day": no text shows it as a date
    let undated = |doc: &Value| assert!(!doc.to_string().contains("1970"), "{doc}");
    undated(&events);
    let not = "not_yet";
    assert_eq!(
        whole(&db, &q, "authors").await["missing"],
        json!({"one_time_keys": not})
    );
    assert_eq!(
        whole(&db, &q, "authors --period month").await["missing"],
        json!({"one_time_keys": not, "items.two_days": not})
    );
    let requests = whole(&db, &q, "deletions").await;
    assert_eq!(requests["missing"], json!({"targets": not, "marked": not}));
    close(&db, &["relay_day", "relay_kind_month"], D).await;
    let relay = whole(&db, &q, "relay wss://b.example.com").await;
    assert_eq!(
        relay["missing"],
        json!({
            "since": not, "seen_on_no_other": not, "arrival_delay": not, "removals": not, "overlap": not, "reach": not
        })
    );

    assert_eq!(events["rebuilding"], Value::Null);
    done(&db, "kind_day", D - 1, "rebuilding").await;
    let events = whole(&db, &q, "events").await;
    assert_eq!(events["cut"]["as_of"], "2026-12-08");
    assert_eq!(events["rebuilding"]["good_as_of"], "2026-12-08");

    // the first build of the tables that are not needed, and of `relay_day`, has no complete day yet
    close(&db, &DAILY, D).await;
    close(&db, &MONTHLY, D).await;
    for table in [
        "relay_day",
        "coverage_month",
        "deletion_log",
        "overlap",
        "author_dist",
        "relay_reach",
        "relay_census_day",
    ] {
        done(&db, table, 0, "rebuilding").await;
    }
    for command in COMMANDS {
        match ask(&db, &q, command, WHOLE).await {
            Ok(doc) => {
                undated(&doc);
                assert_eq!(
                    (&doc["cut"]["as_of"], &doc["rebuilding"]),
                    (&json!("2026-12-09"), &Value::Null)
                );
            }
            Err(e) => {
                assert!(
                    command.starts_with("overlap") || command.starts_with("relay"),
                    "{command}"
                );
                let problem = serde_json::to_value(e.problem()).unwrap();
                undated(&problem);
                // the other questions answer: a day is counted here
                assert_eq!(problem["title"], "This statistic is not counted yet");
                assert!(!problem["detail"].as_str().unwrap().contains("first"));
                assert_eq!(
                    refused(Err::<(), _>(e)).0,
                    "statistics-unavailable",
                    "{command}"
                );
            }
        }
    }
    let events = whole(&db, &q, "events").await;
    assert_eq!(events["coverage"], json!([]));

    // closed days with no event at all: the newest one is the only day that is known to be kept
    run(&db, "TRUNCATE TABLE kind_day").await;
    let (kind, problem) = refused(ask(&db, &q, "events --as-of 2026-12-08", WHOLE).await);
    let newest = json!({"from": "2026-12-09", "to": "2026-12-09", "month_ends": []});
    assert_eq!(
        (kind.as_str(), &problem["available"]),
        ("cut-not-kept", &newest)
    );
    assert_eq!(whole(&db, &q, "events").await["items"], json!([]));
}

/// The text of a cursor with these fields, and back, by the base64 of ClickHouse.
async fn cursor(db: &TempDb, fields: &Value) -> String {
    let sql = "SELECT base64URLEncode({fields:String})";
    let query = db
        .clickhouse()
        .query(sql)
        .param("fields", fields.to_string());
    query.fetch_one().await.unwrap()
}

async fn fields_of(db: &TempDb, cursor: &Value) -> Value {
    let sql = "SELECT base64URLDecode({cursor:String})";
    let query = db
        .clickhouse()
        .query(sql)
        .param("cursor", cursor.as_str().unwrap());
    let fields: String = query.fetch_one().await.unwrap();
    serde_json::from_str(&fields).unwrap()
}

// Property: a request that no answer can have is refused before a table is read, and names its field; an unknown relay
// is `not-found`; a cursor is good for the question, the filter and the cut that made it, and any other text is
// refused, never read as another page; a relay whose URL holds the signs of a shell comes back as one word of the
// command. Source of truth: docs/spec/api.md#res-stats, #pagination and #errors; a shell reads the command.
#[tokio::test]
async fn hostile_requests() {
    let db = world().await;
    let q = query(&db).await;
    let field = async |command: &str, limit: u16, name: &str| {
        let (kind, problem) = refused(ask(&db, &q, command, page(limit, None)).await);
        assert_eq!(kind, "invalid-filter", "{command}");
        assert_eq!(problem["errors"][0]["field"], name, "{command}");
    };
    for (command, name) in [
        ("events --period week", "period"),
        ("events --since 2026-12 --until 2026-11", "since"),
        ("events --by nip --family note", "family"),
        ("events --kinds 1 --family note", "family"),
        ("events --sort events", "sort"),
        ("events --month 2026-11 --sort events", "sort"),
        (
            "events --period month --since 2026-10 --until 2026-11 --sort events",
            "sort",
        ),
        (
            "events --period month --since 2026-11 --sort events",
            "sort",
        ),
        ("author-volume --by family --kinds 1", "kinds"),
        (
            "author-volume --since 2026-10 --until 2026-11 --sort events",
            "sort",
        ),
        ("delay --kinds 1,1059", "kinds"),
        ("deletion-compliance --kinds 1059", "kinds"),
        ("no-holder-left --kinds 1,1059", "kinds"),
        ("selective-absence --kinds 1059", "kinds"),
        ("selective-absence --author-share 1.01", "author_share"),
        ("selective-absence --relay-share -0.1", "relay_share"),
        ("selective-absence --relay-share NaN", "relay_share"),
        ("spot-checks --since 2026-12 --until 2026-11", "since"),
        ("arrival-spread --month 2026-13", "since"),
        ("relay-reach --days 0", "days"),
        ("relay-reach --days 367", "days"),
        (
            "relay-census --since 2026-12-09 --until 2026-12-08",
            "since",
        ),
        ("one-group --month 2026-13", "since"),
        ("events --month 2026-13", "since"),
        ("replication --until 2026-00", "until"),
        ("overlap --group-containment 1.01", "group_containment"),
        ("overlap --group-containment -0.1", "group_containment"),
        ("overlap --group-containment NaN", "group_containment"),
        (
            "overlap --relay-a wss://b.example.com --relay-b wss://old.example.com",
            "relay_b",
        ),
        (
            "overlap --relay wss://a.example.com --relay-a wss://a.example.com --relay-b wss://b.example.com",
            "relay",
        ),
    ] {
        field(command, 500, name).await;
    }
    for limit in [0, 501] {
        for command in [
            "events",
            "replication",
            "authors",
            "author-volume",
            "delay",
            "deletions",
            "overlap",
            "arrival-spread",
            "spot-checks",
            "deletion-compliance",
            "no-holder-left",
            "selective-absence",
            "relay-reach",
            "relay-census",
            "one-group",
            "one-group --by country",
        ] {
            field(command, limit, "limit").await;
        }
    }
    let of_kinds = |kinds: Vec<u16>| EventsAsk {
        groups: GroupsAsk {
            kinds,
            ..GroupsAsk::default()
        },
        ..EventsAsk::default()
    };
    let many = of_kinds((0..=1_000).collect());
    assert_eq!(
        refused(stats::events(&q, &many, WHOLE, ANSWER).await).0,
        "invalid-filter"
    );
    let same = of_kinds([7, 1].repeat(1_000)[..1_000].to_vec());
    let answer = doc_of(stats::events(&q, &same, WHOLE, ANSWER).await);
    assert!(
        answer["cite"]
            .as_str()
            .unwrap()
            .contains("events 2026-11-10..2026-12-09, kinds 1, 7 ")
    );

    for command in [
        "relay wss://nobody.example.com",
        "overlap --relay wss://nobody.example.com",
        "spot-checks --relay wss://nobody.example.com",
        "deletion-compliance --relay wss://nobody.example.com",
        "selective-absence --relay wss://nobody.example.com",
        "relay-reach --relay wss://nobody.example.com",
    ] {
        let (kind, problem) = refused(ask(&db, &q, command, WHOLE).await);
        assert_eq!(
            (kind.as_str(), &problem["what"]),
            ("not-found", &json!("relay")),
            "{command}"
        );
    }

    let first = ask(&db, &q, "events", page(1, None)).await.unwrap();
    let good = first["next"].as_str().unwrap();
    let mismatch = "cursor-filter-mismatch";
    for command in [
        "events --kinds 1",
        "events --period month",
        "deletions",
        "replication",
        "events --as-of 2026-12-08",
    ] {
        let (kind, _) = refused(ask(&db, &q, command, page(1, Some(good))).await);
        assert_eq!(kind, mismatch, "{command}");
    }
    let seen = ask(&db, &q, "replication", page(1, None)).await.unwrap();
    let by_groups = "replication --count-by content_groups";
    let answer = ask(&db, &q, by_groups, page(1, seen["next"].as_str())).await;
    assert_eq!(refused(answer).0, mismatch);
    let fields = fields_of(&db, &first["next"]).await;
    assert_eq!(fields["c"], "2026-12-09");
    let invalid = "invalid-filter";
    for (name, value, refusal) in [
        ("k", json!([20_785]), invalid),
        ("k", json!([20_785, 1, 1]), invalid),
        ("k", json!([-1, 1]), invalid),
        ("k", json!(["1) OR (1", 1]), invalid),
        ("k", Value::Null, invalid),
        ("c", json!("2026-13-01"), invalid),
        ("c", json!("2026-12-10"), mismatch),
        ("c", json!("2026-12-05"), "cut-not-kept"),
        ("f", json!("0000000000000000"), mismatch),
    ] {
        let mut fields = fields.clone();
        fields[name] = value;
        let text = cursor(&db, &fields).await;
        let (kind, _) = refused(ask(&db, &q, "events", page(1, Some(&text))).await);
        assert_eq!(kind, refusal, "{fields}");
    }
    for text in ["", "not a cursor", "e30"] {
        let (kind, _) = refused(ask(&db, &q, "events", page(1, Some(text))).await);
        assert_eq!(kind, invalid, "{text}");
    }
    // the relays of an overlap cursor are looked up
    let first = ask(&db, &q, "overlap", page(1, None)).await.unwrap();
    let mut fields = fields_of(&db, &first["next"]).await;
    fields["k"] = json!([202_610, 4_000_000_000_u32, 1]);
    let text = cursor(&db, &fields).await;
    let (kind, _) = refused(ask(&db, &q, "overlap", page(1, Some(&text))).await);
    assert_eq!(kind, invalid);

    let strange = "wss://strange.example.com/a'b;$(id)&*";
    let relay = url(strange);
    let row = format!(
        "20, '{}', 'clearnet', 1, now64(3), 'test'",
        relay.as_str().replace('\'', "\\'")
    );
    insert(
        &db,
        "relays",
        "id, url, network, host, discovered_at, discovered_source",
        &[&row],
    )
    .await;
    let ask = RelayAsk {
        url: relay.clone(),
        range: Range::default(),
        as_of: None,
    };
    let answer = doc_of(stats::relay(&q, &ask, ANSWER).await);
    assert_eq!(answer["relay"], relay.as_str());
    let again = repeat(&db, &q, answer["cite"].as_str().unwrap(), WHOLE)
        .await
        .unwrap();
    assert_eq!(narrow(&again, &answer), narrow(&answer, &answer));
}

// Property: from `prune --import 4` on, the cut of an answer lists the runs that are left, in its field and in `cite`;
// before it the cut lists both. Source of truth: the `imports` rows written here, docs/spec/api.md#cut (`imports`),
// docs/spec/data.md#prune-import ("What else goes").
#[tokio::test]
async fn cut_after_an_import_went() {
    let db = world().await;
    let started = u64::from(FIRST) * DAY;
    insert(
        &db,
        "imports",
        "id, job, source, format, started, ended, meta_kinds",
        &[&format!(
            "4, 3, 'jsonl:wrong', 'jsonl', {started}, {started}, []"
        )],
    )
    .await;
    let q = query(&db).await;
    let named = async || {
        let answer = whole(&db, &q, "events --period month --month 2026-11").await;
        let cite = answer["cite"].as_str().unwrap();
        let of_cite = cite.split(" · ").find_map(|p| p.strip_prefix("imports "));
        (
            answer["cut"]["imports"].clone(),
            of_cite.unwrap().to_owned(),
        )
    };
    assert_eq!(named().await.0, json!([3, 4]));
    let run = Action::Import(4.try_into().unwrap());
    prune::apply(db.store(), run, Some("4"), false)
        .await
        .unwrap();
    assert_eq!(named().await, (json!([3]), "3".to_owned()));
}

// Property: a kind of the request that has no numbers here is named, so that nobody reads its silence as "none seen": in
// `skipped_kinds` when it is stored at `skip`, in `left_out_kinds` when the question never counts it, and in neither when
// it is counted and has no event. Source of truth: the policy written here, docs/spec/api.md#res-stats and the marks of
// config/kinds.tsv.
#[tokio::test]
async fn a_kind_with_no_numbers_is_named() {
    let db = world().await;
    let none = json!([]);
    let q = query(&db).await;
    for (command, left_out) in [
        ("replication --kinds 1,4,9", json!([4])),
        ("author-volume --kinds 1,445", json!([445])),
        ("author-volume --kinds 1", json!([])),
    ] {
        let doc = whole(&db, &q, command).await;
        assert_eq!(doc["left_out_kinds"], left_out, "{command}");
        assert_eq!(doc["skipped_kinds"], none, "{command}");
    }
    let skip = |kind| (Selector::Kind(Kind(kind)), Level::Skip);
    let kinds = KindPolicy::new(&[skip(5), skip(6)], Level::Full).unwrap();
    let q = query_storing(&db, kinds).await;
    for command in ["events", "replication", "author-volume", "delay"] {
        let doc = whole(&db, &q, &format!("{command} --kinds 1,6,9")).await;
        assert_eq!(doc["skipped_kinds"], json!([6]), "{command}");
        assert!(doc.get("left_out_kinds").is_none_or(|of| *of == none));
        let doc = whole(&db, &q, command).await;
        assert_eq!(doc["skipped_kinds"], none, "{command}");
    }
    // of the two kinds that ask for a removal
    let doc = whole(&db, &q, "deletions").await;
    assert_eq!(doc["skipped_kinds"], json!([5]));
}

// Property: the requests of a month stand on the relays that gave it: the document has the coverage of each month with a
// request, which is that of the events of the month, and the line that cites it has it. Source of truth: the coverage of
// `events`, which the tests of the months hold.
#[tokio::test]
async fn deletions_have_the_coverage_of_their_months() {
    let db = world().await;
    let q = query(&db).await;
    let months = "--since 2026-10 --until 2026-11";
    let events = whole(&db, &q, &format!("events --period month {months}")).await;
    assert_eq!(events["coverage"].as_array().unwrap().len(), 2);
    let requests = whole(&db, &q, &format!("deletions {months}")).await;
    let items = requests["items"].as_array().unwrap().iter();
    let with_one: BTreeSet<&str> = items.map(|i| i["month"].as_str().unwrap()).collect();
    assert!(!with_one.is_empty());
    let of_events = events["coverage"].as_array().unwrap().iter();
    let wanted: Vec<&Value> = of_events
        .filter(|of| with_one.contains(of["month"].as_str().unwrap()))
        .collect();
    assert_eq!(requests["coverage"], json!(wanted));
    let one = whole(&db, &q, "deletions --month 2026-11").await;
    let of = &one["coverage"][0];
    let line = format!(
        " · relays covered {} of {} in 2026-11 · ",
        of["relays_covered"], of["relays_collected"]
    );
    assert!(one["cite"].as_str().unwrap().contains(&line), "{one}");
}
