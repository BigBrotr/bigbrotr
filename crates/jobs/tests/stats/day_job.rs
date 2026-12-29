//! The job itself: when a day is worked on, the slices of the pass, the order of the steps, the checkpoints, and what a
//! failure leaves.

use std::future::Future;
use std::ops::RangeInclusive;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::GroupBy;
use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::url::canonical;
use bigbrotr_core::verify::admit;
use bigbrotr_core::{Event, KindPolicy, Level, Method, Received, RelayId, SessionId};
use bigbrotr_jobs::Error;
use bigbrotr_jobs::io::export::{self, ExportCmd, Said};
use bigbrotr_jobs::io::folder::Form;
use bigbrotr_jobs::stats::day::{self, Failure, Report};
use bigbrotr_jobs::stats::rebuild::{self, Removed};
use bigbrotr_jobs::stats::run::{InTurns, Job, Limits, Session};
use bigbrotr_query::Filter;
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::Store;
use bigbrotr_store::chain::{self, Inputs};
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::disk::{self, DiskFreeMin};
use bigbrotr_store::governor::Turns;
use bigbrotr_store::ops::prune::{self, History, Month};
use bigbrotr_store::ops::{Hooks, LOCATORS, doctor, repair};
use bigbrotr_store::pg::rows::role_status::REMOVAL;
use bigbrotr_store::testkit::{self, Manual};
use bigbrotr_store::writer::{Epoch, Lanes, Writer};
use tokio_postgres::{Client, NoTls};

use crate::query::ANSWER;
use crate::rig::{A, D, DAY, Ev, ONE, Rig, T, TABLES, WORKING, after, hex32};
use crate::run::killed;

/// Every table at `day` with the state `ok`.
pub(crate) fn all_at(day: i32) -> Vec<(String, i32, String)> {
    TABLES
        .iter()
        .map(|t| ((*t).to_owned(), day, "ok".to_owned()))
        .collect()
}

/// `all_at(day)`, but for the tables of `other`.
fn all_but(day: i32, other: &[(&str, i32, &str)]) -> Vec<(String, i32, String)> {
    let mut rows = all_at(day);
    for (table, done, state) in other {
        let row = rows.iter_mut().find(|r| r.0 == *table).unwrap();
        *row = ((*table).to_owned(), *done, (*state).to_owned());
    }
    rows
}

/// The tables that failed in `report`, with the day.
fn failed(report: &Report) -> Vec<(&'static str, i32)> {
    report.failed.iter().map(|f| (f.table, f.day)).collect()
}

/// The steps of each run of days, by the last day; the whole tables of the last one are made after its other steps.
fn steps(report: &Report) -> Vec<(i32, Vec<&'static str>)> {
    let mut steps: Vec<(i32, Vec<&'static str>)> = Vec::new();
    for done in &report.days {
        let names = done.steps.iter().map(|s| s.0);
        match steps.last_mut() {
            Some((day, all)) if *day == done.days.1 => all.extend(names),
            _ => steps.push((done.days.1, names.collect())),
        }
    }
    steps
}

/// The whole tables, the last ones of `TABLES`: they are made once, after the last day that waits.
const WHOLE: usize = 2;

/// Stores the checks of the insert days `days`, as a pass that found no fault.
pub(crate) async fn checked(rig: &Rig, days: RangeInclusive<i32>) {
    let (now, took) = (SystemTime::now(), Duration::ZERO);
    doctor::put_checks(rig.db.store(), days, &[], now, took)
        .await
        .unwrap();
}

/// An event for every table on the insert day `day`: a note, a profile, a follow list, a mute list, a relay list and a
/// deletion of the author `n`, each with a key of its own.
fn one_of_each(day: i32, n: u64) -> Vec<Ev> {
    // `author_day` keeps the first 8 bytes of a key, so two authors differ there.
    let author = hex32(u8::try_from(n).unwrap(), n);
    let at = u64::try_from(day).unwrap() * DAY + n;
    let id = |kind: u16| hex32(u8::try_from(kind % 251).unwrap(), at);
    let ev = |kind: u16| Ev::new(kind, &author, at, &id(kind), day);
    vec![
        ev(1),
        ev(0),
        ev(3).tag(&["p", &hex32(0xab, n)]),
        ev(10_002).tag(&["r", A]),
        ev(10_000).tag(&["p", &hex32(0xab, n)]),
        ev(5).tag(&["e", &id(1)]),
    ]
}

/// A checksum of the rows of every table of the job, as a reader sees them, and the sums of the two `sum` tables, which
/// a day added twice changes.
async fn content(rig: &Rig) -> Vec<String> {
    let mut out = Vec::new();
    for table in TABLES {
        // A whole table has no merge that folds rows, so `FINAL` is an error on it.
        let whole = TABLES[TABLES.len() - WHOLE..].contains(&table);
        let merged = if whole { "" } else { "FINAL" };
        let sum = format!("SELECT '{table}', count(), sum(cityHash64(*)) FROM {table} {merged}");
        out.extend(rig.read(&sum).await);
    }
    out.extend(
        rig.read("SELECT sum(n), (SELECT sum(versions) FROM current) FROM author_kind")
            .await,
    );
    out
}

/// The kinds of the statements that the bulk door sent, in the order in which the server began them, at least `n`.
async fn sent(rig: &Rig, n: usize) -> Vec<String> {
    let rows: Vec<(String, i64)> = rig
        .db
        .query_log(
            "SELECT extract(query_id, '^bulk:[^:]+:(.+)[.][0-9a-f]{16}$') AS k, \
                    toUnixTimestamp64Micro(query_start_time_microseconds) AS t \
             FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? AND k != '' ORDER BY t",
            n,
        )
        .await;
    rows.into_iter().map(|r| r.0).collect()
}

pub(crate) async fn session(rig: &Rig) -> Client {
    let (pg, connection) = tokio_postgres::connect(&rig.db.postgres_url(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    pg
}

async fn lock(pg: &Client, name: &str) {
    let took: bool = pg
        .query_one("SELECT pg_try_advisory_lock(hashtext($1))", &[&name])
        .await
        .unwrap()
        .get(0);
    assert!(took, "{name}");
}

// Property: on a day with a row for every table, each step begins after its predecessors are in place and each fill
// after the pass; the day is in each table once, as many rows as the record gives; the values of the checkpoint that a
// rebuild owns stay, in PostgreSQL and in its ClickHouse copy. Source of truth: the order of
// docs/spec/statistics.md#day-job, written here, `system.query_log`, and the test's own counts over the record.
#[tokio::test]
async fn steps_in_order() {
    let rig = Rig::new().await;
    rig.load_map().await;
    rig.write(&[one_of_each(D, 1), one_of_each(D, 2)].concat())
        .await;
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
         VALUES (1, 1, 'anon', 'req', '{{\"since\":0,\"until\":99}}', 0, 100, {T}, {T}, 'ok')"
    ))
    .await;
    let report = rig.run(D).await;
    assert_eq!(report.closed, Some(D));
    assert_eq!(steps(&report), [(D, TABLES.to_vec())]);
    assert_eq!(rig.checkpoints().await, all_at(D));

    let sent = sent(&rig, 40).await;
    let first = |kind: &str| sent.iter().position(|k| k == kind).unwrap();
    let last = |kind: &str| sent.iter().rposition(|k| k == kind).unwrap();
    // These two start from arrivals of 8 days before and from removals, and there is none.
    let of_no_row = ["arrival_spread", "relay_removal_month"];
    for table in TABLES.iter().filter(|table| !of_no_row.contains(table)) {
        assert!(last("day_new") < first(table), "{table}: {sent:?}");
    }
    for (table, before) in [
        ("active_authors", "author_day.attach"),
        ("relay_list_stats", "write_relay_span.attach"),
        ("relay_list_stats", "author_day.attach"),
        ("relay_declared", "write_relay_span.attach"),
        ("relay_declared", "author_relay.attach"),
        ("relay_lag", "write_relay_span.attach"),
        ("relay_first", "write_relay_span.attach"),
    ] {
        assert!(last(before) < first(table), "{table}: {sent:?}");
    }

    let one = |sql: &'static str| async { rig.read(sql).await };
    let kinds = one("SELECT sum(n) FROM author_kind").await;
    assert_eq!(kinds, one("SELECT count() FROM events FINAL").await);
    let versions = one("SELECT sum(versions) FROM current").await;
    assert_eq!(
        versions,
        ["8"],
        "kinds 0, 3, 10000 and 10002 of two authors"
    );
    let rows = "SELECT (SELECT count() FROM author_day), (SELECT count() FROM active_authors), \
                (SELECT count() FROM deletion FINAL), \
                (SELECT countIf(kind = 3 AND target != toFixedString('', 32)) FROM list_span), (SELECT count() FROM relay_list), \
                (SELECT sum(n) FROM author_relay), (SELECT sum(n) FROM active_authors), \
                (SELECT sum(n) FROM kind_day), (SELECT sum(n) FROM relay_day), \
                (SELECT sum(n) FROM relay_kind_month), (SELECT count() FROM relay_span), \
                 (SELECT count() FROM write_relay_span), \
                 (SELECT countIf(kind = 3) FROM list_span), (SELECT countIf(kind = 10000) FROM list_span), (SELECT sum(declared) FROM relay_declared), \
                 (SELECT count() FROM coverage_span), (SELECT count() FROM coverage_month), \
                 (SELECT sum(n) FROM delay_first), (SELECT sum(n) FROM relay_lag)";
    assert_eq!(
        one(rows).await,
        ["2 3 2 2 2 12 6 12 12 12 1 4 4 4 12 1 1 12 12"]
    );

    let kept = "SELECT DISTINCT concat_ws(' ', epoch, canon, canon_removed, kept_months::text, done_ins, state) FROM derived";
    let rows = rig.db.postgres().query(kept, &[]).await.unwrap();
    let rows: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
    assert_eq!(rows, [format!("3 7 2 {{202401}} {D} ok")]);
    let copy = "SELECT DISTINCT epoch, canon, canon_removed, kept_months, done_ins, state FROM derived_state FINAL";
    assert_eq!(rig.read(copy).await, [format!("3 7 2 [202401] {D} ok")]);
}

// Property: a run after a done day starts no step, no day pass included, and every table holds the same rows, the two
// `sum` tables too. Source of truth: the test's own checksum of each table and `system.query_log`.
#[tokio::test]
async fn second_run_changes_nothing() {
    let rig = Rig::new().await;
    rig.write(&one_of_each(D, 1)).await;
    rig.run(D).await;
    let (before, sent_before) = (content(&rig).await, sent(&rig, 40).await);
    let report = rig.run(D).await;
    assert_eq!(steps(&report), []);
    assert_eq!(content(&rig).await, before);
    let after = sent(&rig, sent_before.len() + 6).await;
    // Reads alone, which say that there is no work: `due` and the run each read the days that the census ended and the
    // version of the loaded relay map, and the run what a killed repair left, and the levels.
    let due = ["census_days", "loaded_map"];
    assert_eq!(
        after[sent_before.len()..],
        [&due[..], &["moved_left", "config_levels"], &due].concat()
    );
    assert_eq!(rig.checkpoints().await, all_at(D));
}

// Property: a run that stopped between two steps goes on with the steps that have no checkpoint, and the day is in each
// table once, also in one whose rows went in place just before the stop: `author_kind`, `author_day` and `current`
// have their checkpoint, the others not, though their rows are there, and `relay_declared` has the mark that it writes
// before them. The working tables still hold the pass. Source of truth: the content of a run that did not stop, and the
// steps of the report.
#[tokio::test]
async fn stopped_run_goes_on() {
    let rig = Rig::new().await;
    rig.write(&one_of_each(D, 1)).await;
    rig.run(D).await;
    let whole = content(&rig).await;
    let done = ["author_kind", "author_day", "current"];
    let left: Vec<&str> = TABLES.into_iter().filter(|t| !done.contains(t)).collect();
    for table in &left {
        let is_marked = *table == "relay_declared";
        let state = if is_marked { "failed" } else { "ok" };
        rig.checkpoint(table, D - 1, state).await;
    }
    let report = rig.run(D).await;
    assert_eq!(steps(&report), [(D, left)]);
    assert!(report.days[0].pass.is_none());
    assert_eq!(content(&rig).await, whole);

    // A whole table alone reads no working table, so there is no pass.
    rig.checkpoint("relay_declared", D - 1, "failed").await;
    let report = rig.run(D).await;
    assert_eq!(steps(&report), [(D, vec!["relay_declared"])]);
    assert!(report.days[0].pass.is_none());
    assert_eq!(content(&rig).await, whole);
}

// Property: with a bound that one day fills, days with no row and days with rows are done one at a time, the oldest
// first, up to the last closed one; a day that has not ended is not worked on. A day whose checks maintain has stored
// is still closed for the job, also when no other day is. Source of truth: the days written here.
#[tokio::test]
async fn days_oldest_first() {
    let rig = Rig::new().await;
    rig.write(&[one_of_each(D, 1), one_of_each(D + 2, 2)].concat())
        .await;
    rig.write(&one_of_each(D + 3, 3)).await;
    rig.epoch(D, 30).await;
    rig.epoch(D + 2, 30).await;
    // Every day up to D + 2 is checked, so the closure gives no day.
    checked(&rig, D..=D + 2).await;
    let days = day::closed_days(rig.db.store(), after(D + 2)).await;
    assert_eq!(days.unwrap(), Vec::<i32>::new());
    let one_day = Limits {
        pass: 1,
        ..ONE.into()
    };
    let report = rig.run_k(D + 2, one_day).await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let by_day = TABLES[..TABLES.len() - WHOLE].to_vec();
    let all = TABLES.to_vec();
    assert_eq!(
        steps(&report),
        [(D, by_day.clone()), (D + 1, by_day), (D + 2, all)]
    );
    assert_eq!(rig.checkpoints().await, all_at(D + 2));
    assert_eq!(rig.read("SELECT sum(n) FROM author_kind").await, ["12"]);
}

/// What the pass wrote: every row of the working tables, those of `day_tags` added up by their key.
pub(crate) async fn working(rig: &Rig) -> [Vec<String>; 4] {
    let rows = async |table: &str, more: &str| {
        let columns = format!("* REPLACE (hex(id) AS id, hex(pubkey) AS pubkey{more})");
        rig.read(&format!("SELECT {columns} FROM {table} ORDER BY ALL"))
            .await
    };
    [
        rows("day_pairs", "").await,
        rows("day_events", "").await,
        // a facet can hold the bytes of a key or of an id
        rows(
            "day_new",
            ", arrayMap(f -> (f.1, hex(f.2)), facets) AS facets",
        )
        .await,
        rig.read(
            "SELECT facet, value, hex(pk8), day, kind, fi, sum(n) FROM day_tags \
             GROUP BY facet, value, pk8, day, kind, fi ORDER BY ALL",
        )
        .await,
    ]
}

// Property: a day with rows in two months and one hour above K gives the same working tables in slices of 1,000 rows as
// in one slice; every statement of a slice names its bounds, the slices do not overlap, and each holds at most K rows;
// `day_new` has each event new on the day once, with the level of the richest row, the tags of a request to delete and
// the `d` of an addressable event. A second fill begins on new tables: nothing of the first one stays. Source of truth:
// the rows written here, counted by the test's own SQL, and `system.query_log`.
#[tokio::test]
async fn slices_equal_one_pass() {
    const K: u64 = 1_000;
    let rig = Rig::new().await;
    // 2,500 events in one hour of the insert day, 40 of them in one second, and 500 over 50 hours of a month before.
    // Every event is served by the relays 1 and 2, each third also by the alias of 1; each third is stored at `meta` too,
    // before its `full` row in the one month and after it in the other. No merge folds the two rows before the job reads
    // them. The ids end in zero bytes.
    rig.ch("SYSTEM STOP MERGES events").await;
    for (first, step, n, seed) in [
        (T + 3_600, "intDiv(number, 40) * 40", 2_500_u64, 1_u32),
        (T - 40 * DAY, "number * 360", 500, 2),
    ] {
        let event = format!(
            "[1, 0, 5, 1059, 30023][number % 5 + 1] AS kind, toFixedString(char(number % 7), 32) AS pubkey, \
             {first} + {step} AS created_at, \
             toFixedString(unhex(hex(sipHash128(number, {seed}))), 32) AS id"
        );
        let mut stored = [
            ("meta", "[['d', 'x']]", 3),
            ("full", "[['d', 'x'], ['e', repeat('a', 64)]]", 1),
        ];
        if seed == 2 {
            stored.reverse();
        }
        for (level, tags, every) in stored {
            rig.ch(&format!(
                "INSERT INTO events (kind, pubkey, created_at, id, tags, content_len, level, ins) \
                 SELECT {event}, {tags}, number, '{level}', {D} FROM numbers({n}) WHERE number % {every} = 0"
            ))
            .await;
        }
        for (relay, method, every) in [(1, "live", 1), (2, "req", 1), (3, "live", 3)] {
            rig.ch(&format!(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                 SELECT created_at, id, {relay}, '{method}', 0, toDateTime64({T} + number, 3, 'UTC') + {relay}, {D}, kind \
                 FROM (SELECT number, {event} FROM numbers({n})) WHERE number % {every} = 0"
            ))
            .await;
        }
    }
    let day = u16::try_from(D).unwrap();
    let session = Session::open(rig.job()).await.unwrap();
    day::pass(rig.job(), &session, &WORKING, (day, day), ONE)
        .await
        .unwrap();
    let one = working(&rig).await;
    let slices = "SELECT extract(query_id, '^bulk:[^:]+:(.+)[.]') AS k, query FROM system.query_log \
                  WHERE type = 'QueryFinish' AND current_database = ? AND k IN ('day_pairs', 'day_events', 'day_new', 'day_tags') \
                  ORDER BY query_start_time_microseconds";
    let logged: Vec<(String, String)> = rig.db.query_log(slices, 4).await;
    assert_eq!(logged.len(), 4, "one statement per slice and table");
    let pass = day::pass(rig.job(), &session, &WORKING, (day, day), K);
    pass.await.unwrap();
    assert_eq!(working(&rig).await, one);

    let new = "SELECT count(), uniqExact(id), countIf(level = 'full'), countIf(kind = 5 AND length(tags) = 2), \
                      countIf(notEmpty(tags)), countIf(kind = 30023 AND d = 'x'), countIf(d != '') \
               FROM day_new";
    assert_eq!(rig.read(new).await, ["3000 3000 3000 600 600 600 600"]);
    let pairs = rig.read("SELECT count() FROM day_pairs").await;
    assert_eq!(pairs, ["6000"], "the alias makes no pair of its own");

    let logged: Vec<(String, String)> = rig.db.query_log(slices, 4 + 3 * 3 + 8).await;
    let bounds = |kind: &str| -> Vec<(u64, u64)> {
        logged[4..]
            .iter()
            .filter(|(k, _)| k == kind)
            .map(|(_, query)| bounds(query))
            .collect()
    };
    // The three that read in the order of the keys take 4 K rows at once.
    let wide = bounds("day_pairs");
    assert_eq!(bounds("day_events"), wide);
    assert_eq!(bounds("day_new"), wide);
    let narrow = bounds("day_tags");
    assert!(narrow.len() > 8 && wide.len() > 2, "{narrow:?} {wide:?}");
    let all = "SELECT (SELECT count() FROM sightings) + (SELECT count() FROM events)";
    let all = rig.read(all).await;
    for (slices, most) in [(narrow, K), (wide, 4 * K)] {
        let mut rows = 0;
        for pair in slices.windows(2) {
            assert!(pair[0].1 < pair[1].0, "{slices:?}");
        }
        for (a, b) in &slices {
            let count = format!(
                "SELECT (SELECT count() FROM sightings WHERE created_at BETWEEN {a} AND {b}) \
                 + (SELECT count() FROM events WHERE created_at BETWEEN {a} AND {b})"
            );
            let n: u64 = rig.read(&count).await[0].parse().unwrap();
            assert!(n <= most, "{a} to {b}: {n} rows");
            rows += n;
        }
        assert_eq!(all, [rows.to_string()]);
    }
}

/// The one range of `created_at` that every read of `query` names. The log holds the value of a parameter as
/// `_CAST(1796779920, 'UInt64')`.
pub(crate) fn bounds(query: &str) -> (u64, u64) {
    let number = |text: &str| -> u64 {
        let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().unwrap()
    };
    let ends = |mark: &str| -> Vec<u64> {
        let mut ends: Vec<u64> = query.split(mark).skip(1).map(number).collect();
        ends.dedup();
        ends
    };
    let (a, b) = (ends("created_at >= _CAST("), ends("created_at <= _CAST("));
    assert_eq!((a.len(), b.len()), (1, 1), "{query}");
    (a[0], b[0])
}

// Property: a step that fails leaves `failed` and its `done_ins` on its table only; the steps that read that table wait
// at their own checkpoint, and every other table reaches L, two days on. The next run, with the cause gone, brings them to
// L. The cause: a constraint of `author_day`, which `<table>_next` takes over, that no row passes. Source of truth: the
// checkpoints, and the direct count of the authors.
#[tokio::test]
async fn failure_isolated() {
    let rig = Rig::new().await;
    rig.write(&[one_of_each(D, 1), one_of_each(D + 1, 2)].concat())
        .await;
    rig.ch("ALTER TABLE author_day ADD CONSTRAINT held CHECK day < '2000-01-01'")
        .await;
    let report = rig.run_k(D + 1, ONE).await;
    assert_eq!(failed(&report), [("author_day", D)]);
    let text = report.failed[0].error.to_string();
    assert!(
        text.contains("author_day") && text.contains("held"),
        "{text}"
    );
    let waits = [
        ("author_day", D - 1, "failed"),
        ("active_authors", D - 1, "ok"),
        ("relay_list_stats", D - 1, "ok"),
    ];
    assert_eq!(rig.checkpoints().await, all_but(D + 1, &waits));
    assert_eq!(rig.read("SELECT count() FROM author_day").await, ["0"]);

    rig.ch("ALTER TABLE author_day DROP CONSTRAINT held").await;
    let report = rig.run(D + 1).await;
    let left = vec!["author_day", "active_authors", "relay_list_stats"];
    assert_eq!(steps(&report), [(D + 1, left)]);
    assert_eq!(rig.checkpoints().await, all_at(D + 1));
    let authors =
        "SELECT count() FROM (SELECT DISTINCT toDate(toDateTime(created_at)), pubkey FROM events)";
    let rows = rig.read("SELECT count() FROM author_day FINAL").await;
    assert_eq!(rows, rig.read(authors).await);
}

// Property: a table that fails on its day in every run holds back no other one: each run tries it again, and brings the
// tables that do not read it one day on, though one pass takes one day. Source of truth: the checkpoints.
#[tokio::test]
async fn a_table_that_always_fails_holds_back_no_other() {
    let rig = Rig::new().await;
    let days: Vec<Ev> = (0..3)
        .flat_map(|n| one_of_each(D + n, u64::from(n.unsigned_abs()) + 1))
        .collect();
    rig.write(&days).await;
    for day in D..=D + 2 {
        rig.epoch(day, 30).await;
    }
    checked(&rig, D..=D + 2).await;
    rig.ch("ALTER TABLE author_day ADD CONSTRAINT held CHECK day < '2000-01-01'")
        .await;
    let one_day = Limits {
        pass: 1,
        ..ONE.into()
    };
    let held = |day: i32| {
        [
            ("author_day", D - 1, "failed"),
            ("active_authors", D - 1, "ok"),
            ("kind_day", day, "ok"),
        ]
    };
    for reached in [D + 1, D + 2] {
        let report = day::run(rig.job(), after(D + 2), one_day).await.unwrap();
        let report = report.unwrap();
        assert_eq!(failed(&report), [("author_day", D)]);
        assert_eq!(report.waits, reached < D + 2);
        let stands = rig.checkpoints().await;
        for (table, day, state) in held(reached) {
            assert!(
                stands.contains(&(table.to_owned(), day, state.to_owned())),
                "{table}: {stands:?}"
            );
        }
    }
}

// Property: a table that is behind one that waits for its rebuild gets the days that this one holds, and the run ends
// with no day that waits. Source of truth: the checkpoints.
#[tokio::test]
async fn a_table_behind_one_that_is_rebuilt_gets_its_days() {
    let rig = Rig::new().await;
    rig.write(&one_of_each(D, 1)).await;
    rig.write(&one_of_each(D + 4, 2)).await;
    rig.run(D + 4).await;
    rig.checkpoint("relay_removal_month", D, "failed").await;
    rig.checkpoint("current", D + 2, "rebuilding").await;
    let run = Box::pin(day::run(rig.job(), after(D + 4), ONE));
    let report = rig.beside_collect(run).await.unwrap().unwrap();
    assert!(!report.waits && report.failed.is_empty(), "{report:?}");
    let stands = ("relay_removal_month".to_owned(), D + 2, "ok".to_owned());
    assert!(rig.checkpoints().await.contains(&stands));
}

// Property: a `sum` table whose step fails while it fills `<table>_next` keeps its state and runs again; one whose step
// fails after the mark stays `failed` with its old `done_ins`, though its rows are in place, runs no step again and has
// one `queued` job row for its rebuild; the tables that read it wait. The causes: a constraint of `current`, then one of
// `derived_state` that refuses the last checkpoint. Source of truth: docs/spec/statistics.md#sum-once, the versions
// counted here.
#[tokio::test]
async fn sum_table_fails_before_and_after_its_mark() {
    let rig = Rig::new().await;
    rig.write(&one_of_each(D, 1)).await;
    let wait = |state| {
        [
            ("current", D - 1, state),
            ("relay_list_stats", D - 1, "ok"),
            ("relay_removal_month", D - 1, "ok"),
        ]
    };
    rig.ch("ALTER TABLE current ADD CONSTRAINT held CHECK kind > 60000")
        .await;
    let report = rig.run_k(D, ONE).await;
    assert_eq!(failed(&report), [("current", D)]);
    assert_eq!(rig.checkpoints().await, all_but(D, &wait("ok")));
    assert_eq!(queued(&rig).await, Vec::<String>::new());
    rig.ch("ALTER TABLE current DROP CONSTRAINT held").await;

    rig.ch(&format!(
        "ALTER TABLE derived_state ADD CONSTRAINT held CHECK tbl != 'current' OR done_ins != {D}"
    ))
    .await;
    let report = rig.run_k(D, ONE).await;
    assert_eq!(failed(&report), [("current", D)]);
    assert_eq!(rig.checkpoints().await, all_but(D, &wait("failed")));
    rig.ch("ALTER TABLE derived_state DROP CONSTRAINT held")
        .await;
    for _ in 0..2 {
        assert_eq!(steps(&rig.run(D).await), []);
        assert_eq!(queued(&rig).await, ["rebuild:current"]);
    }
    assert_eq!(rig.checkpoints().await, all_but(D, &wait("failed")));
    assert_eq!(rig.read("SELECT sum(versions) FROM current").await, ["4"]);
}

// Property: with the step of `write_relay_span` failed, the tables that read it alone wait a day behind the others, and a
// folder ends at the day before; when the next run of the job has ended them all, it holds that day too. Source of truth: the
// checkpoints, and "whose statistics job has ended" of docs/spec/data.md#export.
#[tokio::test]
async fn a_table_that_waits_holds_the_export() {
    let rig = Rig::new().await;
    rig.write(&[one_of_each(D, 1), one_of_each(D + 1, 2)].concat())
        .await;
    rig.run(D).await;
    let cut = async || {
        let cmd = ExportCmd {
            out: rig.db.name().into(),
            kinds: Vec::new(),
            since: None,
            until: None,
            month: None,
            relay: None,
            format: Form::Parquet,
            after: None,
            graph: false,
            public: false,
            dry_run: true,
        };
        let run = export::Run {
            job: rig.job(),
            version: "0.4.0",
            commit: "3f9c2ab",
            site: "https://bigbrotr.com",
            name: None,
            signer: None,
            licence: None,
            networks: &[],
            ranks: false,
            now_ms: i64::try_from((T + 2 * DAY + 900) * 1_000).unwrap(),
        };
        let mut day = String::new();
        let mut hears = |said: Said<'_>| {
            if let Said::Plan(plan) = said {
                day.clone_from(&plan.as_of);
            }
        };
        let ran = cmd.run(run, &mut hears).await;
        ran.unwrap();
        day
    };
    rig.ch("ALTER TABLE write_relay_span ADD CONSTRAINT held CHECK t_from = 0")
        .await;
    let report = rig.run_k(D + 1, ONE).await;
    assert_eq!(failed(&report), [("write_relay_span", D + 1)]);
    let waits = [
        ("write_relay_span", D, "failed"),
        ("relay_lag", D, "ok"),
        ("relay_first", D, "ok"),
        ("relay_list_stats", D, "ok"),
        ("relay_declared", D, "ok"),
    ];
    assert_eq!(rig.checkpoints().await, all_but(D + 1, &waits));
    assert_eq!(cut().await, "2026-12-09");

    rig.ch("ALTER TABLE write_relay_span DROP CONSTRAINT held")
        .await;
    rig.run(D + 1).await;
    assert_eq!(cut().await, "2026-12-10");
}

// Property: maintain that is killed in the middle of a day goes on from the last table that ended: the next run makes
// each other table and none of those again, from the working tables that the pass of the killed run filled. Source of
// truth: the checkpoints at the kill, and the report of the next run.
#[tokio::test]
async fn a_killed_day_goes_on() {
    let rig = Rig::new().await;
    rig.write(&one_of_each(D, 1)).await;
    let reached = format!("SELECT done_ins = {D} FROM derived WHERE tbl = 'cited_day'");
    killed(&rig, day::run(rig.job(), after(D), ONE), &reached).await;
    let left: Vec<_> = (rig.checkpoints().await.into_iter())
        .filter(|(_, done, _)| *done < D)
        .map(|(table, ..)| table)
        .collect();
    let last = TABLES.iter().position(|t| *t == "cited_day").unwrap() + 1;
    assert!(TABLES[last..].ends_with(&left.iter().map(String::as_str).collect::<Vec<_>>()));

    let report = rig.run(D).await;
    assert_eq!(
        steps(&report).last().map(|(day, made)| (*day, made.len())),
        Some((D, left.len()))
    );
    assert!(report.days.iter().all(|done| done.pass.is_none()));
    assert_eq!(rig.checkpoints().await, all_at(D));
    assert_eq!(rig.read("SELECT sum(n) FROM author_kind").await, ["6"]);
}

// Property: a step that failed costs the next run that step and those that read its table, and no second pass: the
// working tables are the ones of the run before. Once they or the record are not as that pass left them, a pass is made
// again, and it fills only what the tables left need: after a loss of rows, a removal, a rebuild that filled them for
// its months, under another relay map, with other statements, and after a pass that ended half way. Source of truth: the
// report, the content of the tables after the first two runs, and the rows of the working tables.
#[tokio::test]
async fn a_failed_step_needs_no_second_pass() {
    let rig = Rig::new().await;
    rig.write(&one_of_each(D, 1)).await;
    rig.ch("ALTER TABLE current ADD CONSTRAINT held CHECK kind > 60000")
        .await;
    let report = rig.run_k(D, ONE).await;
    assert_eq!(failed(&report), [("current", D)]);
    assert!(report.days[0].pass.is_some());

    rig.ch("ALTER TABLE current DROP CONSTRAINT held").await;
    let report = rig.run(D).await;
    let left = vec!["current", "relay_removal_month", "relay_list_stats"];
    assert_eq!(steps(&report), [(D, left)]);
    assert!(report.days.iter().all(|done| done.pass.is_none()));
    assert_eq!(rig.checkpoints().await, all_at(D));
    assert_eq!(rig.read("SELECT sum(versions) FROM current").await, ["4"]);
    let whole = content(&rig).await;

    let kind_day = async || {
        rig.checkpoint("kind_day", D - 1, "ok").await;
        let report = rig.run(D).await;
        assert_eq!(steps(&report), [(D, vec!["kind_day"])]);
        assert_eq!(content(&rig).await, whole);
        report.days[0].pass.is_some()
    };
    assert!(!kind_day().await);
    rig.ch("TRUNCATE TABLE day_new").await;
    assert!(kind_day().await, "rows are lost");
    let filled = "SELECT (SELECT count() FROM day_pairs), (SELECT count() FROM day_tags), \
                  (SELECT count() > 0 FROM day_new)";
    assert_eq!(rig.read(filled).await, ["0 0 1"]);
    assert!(!kind_day().await);
    rig.ch(
        "INSERT INTO prune_log VALUES (7, now64(3), 'author', '\"\"', ['events'], 'done', 0, 0, now64(3))",
    )
    .await;
    assert!(kind_day().await, "after a removal");
    let rebuilt = rebuild::run(rig.job(), &["kind_day"], Removed::Keep, after(D), ONE).await;
    assert!(rebuilt.unwrap().unwrap().failed.is_empty());
    assert!(kind_day().await, "after a rebuild");

    rig.map(&[(77, 78)], 8).await;
    assert!(kind_day().await, "by another relay map");
    assert!(!kind_day().await);
    rig.pg(
        "UPDATE job SET checkpoint = jsonb_set(checkpoint, '{by,statements}', '\"\"') WHERE name = 'day_pass'",
    )
    .await;
    assert!(kind_day().await, "by other statements");

    // a pass that ends half way leaves the bodies and no new event
    rig.ch("ALTER TABLE day_new ADD CONSTRAINT held CHECK kind > 60000")
        .await;
    rig.ch("TRUNCATE TABLE day_bodies").await;
    rig.checkpoint("kind_day", D - 1, "ok").await;
    let run = Box::pin(day::run(rig.job(), after(D), ONE));
    let ran = rig.beside_collect(run).await;
    assert!(ran.is_err(), "{ran:?}");
    let left = "SELECT (SELECT count() > 0 FROM day_bodies), (SELECT count() FROM day_new)";
    assert_eq!(rig.read(left).await, ["1 0"]);
    rig.ch("ALTER TABLE day_new DROP CONSTRAINT held").await;
    assert!(kind_day().await, "after a pass that failed");
}

async fn queued(rig: &Rig) -> Vec<String> {
    let rows = rig
        .db
        .postgres()
        .query(
            "SELECT name FROM job WHERE state = 'queued' ORDER BY id",
            &[],
        )
        .await
        .unwrap();
    rows.iter().map(|r| r.get(0)).collect()
}

// Property: with `author_kind` marked `failed` and its `done_ins` one day behind its rows, as a stop between the attach
// and the checkpoint leaves it, the job runs no step of it, queues `rebuild:author_kind` once, and brings the other
// tables to L. Source of truth: the row written here, `system.query_log`, and the test's own checksum of `author_kind`.
#[tokio::test]
async fn marked_sum_table_is_rebuilt() {
    let rig = Rig::new().await;
    rig.write(&[one_of_each(D, 1), one_of_each(D + 1, 2)].concat())
        .await;
    rig.run(D).await;
    rig.checkpoint("author_kind", D - 1, "failed").await;
    let rows = "SELECT count(), sum(cityHash64(*)) FROM author_kind";
    let before = rig.read(rows).await;
    let sent_before = sent(&rig, 40).await.len();

    let report = rig.run(D + 1).await;
    let others = TABLES.into_iter().filter(|&t| t != "author_kind").collect();
    assert_eq!(steps(&report), [(D + 1, others)]);
    let marked = [("author_kind", D - 1, "failed")];
    assert_eq!(rig.checkpoints().await, all_but(D + 1, &marked));
    rig.run(D + 1).await;
    assert_eq!(queued(&rig).await, ["rebuild:author_kind"]);
    assert_eq!(rig.read(rows).await, before);
    let after = sent(&rig, sent_before + 35).await;
    let kinds: Vec<&String> = after[sent_before..]
        .iter()
        .filter(|k| k.starts_with("author_kind"))
        .collect();
    assert_eq!(kinds, Vec::<&String>::new());
}

// Property (race): while another session holds `day_pass` a run changes nothing and says so; while one holds the job
// lock of a table, that table and the ones that read it stay, and the others reach L. A table in state `rebuilding` and
// a table with no `derived` row are left out the same way. After the locks are free the next run does what is left.
// Source of truth: the locks that the test takes, and the checkpoints.
#[tokio::test]
async fn locks_keep_a_second_run_out() {
    let rig = Rig::new().await;
    rig.write(&one_of_each(D, 1)).await;
    let other = session(&rig).await;
    lock(&other, "day_pass").await;
    let run = day::run(rig.job(), after(D), ONE).await.unwrap();
    assert!(run.is_none(), "{run:?}");
    assert_eq!(rig.checkpoints().await, all_at(D - 1));
    let unlock = "SELECT pg_advisory_unlock(hashtext('day_pass'))";
    other.execute(unlock, &[]).await.unwrap();

    lock(&other, "day:author_day").await;
    rig.checkpoint("deletion", D - 1, "rebuilding").await;
    rig.pg("DELETE FROM derived WHERE tbl = 'author_relay'")
        .await;
    rig.run(D).await;
    let mut left = all_but(
        D,
        &[
            ("author_day", D - 1, "ok"),
            ("active_authors", D - 1, "ok"),
            ("relay_list_stats", D - 1, "ok"),
            ("deletion", D - 1, "rebuilding"),
            ("relay_declared", D - 1, "ok"),
            ("relay_removal_month", D - 1, "ok"),
        ],
    );
    left.retain(|row| row.0 != "author_relay");
    assert_eq!(rig.checkpoints().await, left);
    let unlock = "SELECT pg_advisory_unlock(hashtext('day:author_day'))";
    other.execute(unlock, &[]).await.unwrap();
    rig.checkpoint("deletion", D - 1, "ok").await;
    rig.checkpoint("author_relay", D - 1, "ok").await;
    let report = rig.run(D).await;
    let rest = vec![
        "author_day",
        "active_authors",
        "deletion",
        "author_relay",
        "relay_removal_month",
        "relay_list_stats",
        "relay_declared",
    ];
    assert_eq!(steps(&report), [(D, rest)]);
    assert_eq!(rig.checkpoints().await, all_at(D));
}

/// Polls `run` until its pass has filled 50 rows of a `day_new` that is not the table `not` and it then waits for the
/// go-ahead of its next block, and returns that table; then nobody polls it, so it stands still there until the test
/// goes on with it. Held anywhere else, the run could have a proof of its lock from before what the test does next. The
/// go-ahead reads and writes the table `governor`, which the test locks on a session of its own.
async fn hold<T>(rig: &Rig, mut run: Pin<&mut impl Future<Output = T>>, not: &str) -> String {
    let pg = session(rig).await;
    let waits = async {
        let filled = loop {
            let table = "SELECT uuid FROM system.tables WHERE database = currentDatabase() AND name = 'day_new' \
                         AND (SELECT count() >= 50 FROM day_new)";
            match rig.read(table).await.first() {
                Some(table) if table != not => break table.clone(),
                _ => {}
            }
        };
        pg.batch_execute("BEGIN; LOCK TABLE governor IN ACCESS EXCLUSIVE MODE")
            .await
            .unwrap();
        let waiting = "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE relation = 'governor'::regclass AND NOT granted \
                       AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))";
        while !pg.query_one(waiting, &[]).await.unwrap().get::<_, bool>(0) {}
        filled
    };
    let table = tokio::select! {
        _ = run.as_mut() => panic!("the run ended before the test held it"),
        table = waits => table,
    };
    pg.batch_execute("COMMIT").await.unwrap();
    table
}

// Property (race): a run whose PostgreSQL session ends inside its day pass writes no row into the working tables of the
// run that takes the lock after it: with the second run held inside its own pass, the first one goes on, sends no
// slice and ends with the error of the lock, and the second one then gives each table its rows of the day once. Source
// of truth: the 200 events and 200 sightings written here, 10 of each per hour, so a slice of 20 rows is one hour.
#[tokio::test]
async fn a_lost_session_sends_no_more() {
    let rig = Rig::new().await;
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, content_len, level, ins) \
         SELECT 1, toFixedString(char(number % 7 + 1), 32), {T} + 3600 * intDiv(number, 10), \
                toFixedString(unhex(hex(sipHash128(number))), 32), 1, 'full', {D} FROM numbers(200)"
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT created_at, id, 1, 'live', 0, toDateTime64({T}, 3, 'UTC'), {D}, 1 FROM events"
    ))
    .await;
    let mut first = pin!(day::run(rig.job(), after(D), 20));
    let of_first = hold(&rig, first.as_mut(), "").await;
    let ended = rig
        .db
        .postgres()
        .query(
            "SELECT pg_terminate_backend(pid) FROM pg_locks WHERE locktype = 'advisory' AND granted \
               AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
               AND objid::bigint = hashtext('day_pass')::bigint & 4294967295",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(ended.len(), 1);

    let mut second = pin!(async {
        loop {
            // The lock is free only when the server has ended the first session.
            if let Some(report) = day::run(rig.job(), after(D), 20).await.unwrap() {
                return report;
            }
        }
    });
    hold(&rig, second.as_mut(), &of_first).await;
    let error = first.await.unwrap_err().to_string();
    assert!(error.contains("prove the job lock"), "{error}");
    let report = second.await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(rig.checkpoints().await, all_at(D));
    let sums = "SELECT (SELECT sum(n) FROM author_kind), (SELECT sum(n) FROM author_relay), \
                       (SELECT count() FROM day_pairs), (SELECT count() FROM day_events), (SELECT count() FROM day_new)";
    assert_eq!(rig.read(sums).await, ["200 200 200 200 200"]);
}

// Property (race): past the history guard a removal goes beside a rebuild, which ends there and leaves the lock of the day
// job free: no day starts until the removal is over, and then one does. `status` can tell all that time that a removal
// runs. Source of truth: docs/spec/data.md#prune-stats, the lock of the rebuild written here.
#[tokio::test]
async fn no_day_starts_beside_a_removal_that_met_a_rebuild() {
    let rig = Rig::new().await;
    let store = rig.db.store();
    let of_rebuild = |call: &str| format!("SELECT {call}(hashtext('day_pass')::bigint)");
    let pg = rig.db.postgres();
    let take = of_rebuild("pg_advisory_lock");
    pg.execute(&take, &[]).await.unwrap();
    let removes = async || {
        let (_, sessions) = store.roles_alive().await.unwrap();
        sessions.live.contains_key(REMOVAL)
    };
    let calm = DiskFreeMin::Bytes(1);
    assert!(
        prune::statistics::beside(store, calm)
            .await
            .unwrap()
            .is_none()
    );
    // The history guard is at 10/9 of the free space.
    let free = disk::volume(store).await.unwrap().free;
    let past = DiskFreeMin::Bytes(free / 3 * 2);
    let removal = prune::statistics::beside(store, past)
        .await
        .unwrap()
        .unwrap();
    assert!(removes().await);
    let free_it = of_rebuild("pg_advisory_unlock");
    pg.execute(&free_it, &[]).await.unwrap();
    let day = async || day::run(rig.job(), after(D), 20).await.unwrap();
    assert!(day().await.is_none());
    assert!(removes().await);
    removal.release().await.unwrap();
    assert!(!removes().await);
    assert!(day().await.is_some());
}

// Property (race): `prune --before` past the history guard waits for the day of the statistics that goes on there: the
// events of the removed month that this day counts are in the copy of the month, so a rebuild after both gives them. Source
// of truth: the 200 events of November and the 10 of December written here, `pg_locks`, docs/spec/data.md#prune-stats. The
// numbers are percents of the free space: `disk_free_min`, and the engine refusal, by which a removal reads the guards and
// which `auto` writes up to 1/8 above it. The history guard is 5/3 and the collection guard 4/3 of each: in the second case
// the removal is under the collection guard and the day is not.
#[tokio::test]
async fn a_removal_waits_for_the_day_past_the_history_guard() {
    for (min, refusal) in [(66, 66), (70, 78)] {
        Box::pin(a_day_beside_a_removal(min, refusal)).await;
    }
}

async fn a_day_beside_a_removal(min: u64, refusal: u64) {
    let rig = Rig::new().await;
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, content_len, level, ins) \
         SELECT 1, toFixedString(char(number % 7 + 1), 32), \
                if(number < 200, {T} - 20 * {DAY} + 3600 * intDiv(number, 10), {T}), \
                toFixedString(unhex(hex(sipHash128(number))), 32), 1, 'full', {D} FROM numbers(210)"
    ))
    .await;
    let free = disk::volume(rig.db.store()).await.unwrap().free;
    rig.ch(&format!(
        "ALTER TABLE events MODIFY SETTING min_free_disk_bytes_to_perform_insert = {}",
        free / 100 * refusal
    ))
    .await;
    let turns = Turns::default();
    let job = Job {
        disk_free_min: DiskFreeMin::Bytes(free / 100 * min),
        turns: Some(InTurns {
            of: &turns,
            days: true,
        }),
        ..rig.job()
    };
    let mut run = pin!(day::run(job, after(D), 20));
    hold(&rig, run.as_mut(), "").await;

    let month = Month::parse("2026-12").unwrap();
    let removal = prune::before(
        rig.db.store(),
        month,
        History::LiveOnly,
        Some("2026-12"),
        false,
    );
    let mut removal = pin!(removal);
    let waits = async {
        let sql = "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
                   AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))";
        while !rig
            .db
            .postgres()
            .query_one(sql, &[])
            .await
            .unwrap()
            .get::<_, bool>(0)
        {}
    };
    let beside = tokio::select! {
        ended = removal.as_mut() => Some(ended.unwrap()),
        () = waits => None,
    };
    let report = run.await.unwrap().unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let early = beside.is_some();
    if !early {
        removal.await.unwrap();
    }
    let left = "SELECT count() FROM events";
    assert_eq!(rig.read(left).await, ["10"]);
    let tables = ["kind_day"];
    let rebuilt = rebuild::run(rig.job(), &tables, Removed::Keep, after(D), ONE).await;
    let rebuilt = rebuilt.unwrap().unwrap();
    assert!(rebuilt.failed.is_empty(), "{:?}", rebuilt.failed);
    let counted = rig.read("SELECT sum(n) FROM kind_day").await;
    assert_eq!((early, counted), (false, vec!["210".to_owned()]));
}

// Property (restricted): the user `collect`, which can insert and makes no table, cannot run the job: the run is an
// error that names the refusal, every checkpoint stays, and no table changes. The job then runs as `admin`, the user of
// `maintain` (docs/spec/security.md). Source of truth: the grants of migrations/clickhouse, the checkpoints.
#[tokio::test]
async fn needs_the_user_of_maintain() {
    let rig = Rig::new().await;
    rig.write(&one_of_each(D, 1)).await;
    let empty = content(&rig).await;
    let collect = rig.db.store_as("collect").await;
    let refused = day::run(rig.job_on(&collect), after(D), ONE).await;
    let text = refused.unwrap_err().to_string();
    assert!(text.contains("ACCESS_DENIED"), "{text}");
    assert_eq!(rig.checkpoints().await, all_at(D - 1));
    assert_eq!(content(&rig).await, empty);
    rig.run(D).await;
    assert_eq!(rig.checkpoints().await, all_at(D));
}

/// One UTC day in milliseconds.
const DAY_MS: i64 = 86_400_000;

/// Epoch `number` of collect with a copy of each of `events` from `relay`, sealed at second 1 of the insert day `ins`: each
/// a new event.
fn epoch(number: u64, events: &[Event], relay: RelayId, ins: i32) -> Epoch {
    epoch_of(number, events, relay, ins, Seen::New)
}

/// The same of copies that the dedupe map found as `seen`.
fn epoch_of(number: u64, events: &[Event], relay: RelayId, ins: i32, seen: Seen) -> Epoch {
    let mut epoch = testkit::epoch(number);
    let at = i64::from(ins) * DAY_MS + 1_000;
    let policy = KindPolicy::all(Level::Full);
    for e in events {
        let raw = e.to_json();
        let len = u64::try_from(raw.len()).unwrap();
        let copy = Received {
            relay,
            session: SessionId(1),
            method: Method::Req,
            access: bigbrotr_core::Access::Anon,
            raw: raw.into(),
            recv_ms: at - 500,
            permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
        };
        epoch.push(admit(&copy, &policy, 1 << 20, |_| None).unwrap(), seen);
    }
    testkit::seal(&mut epoch, at, at - 1_000);
    epoch
}

async fn writers(collect: &Store) -> Lanes<Writer> {
    let lock = collect.collect_lock().await.unwrap();
    collect.collect_writers(lock).await.unwrap()
}

/// Ends both writers with no clean end, and returns when their sessions are gone: the lock is free and the mark false.
async fn cut(rig: &Rig, writers: Lanes<Writer>) {
    drop(writers);
    while rig.db.store().collect_locked().await.unwrap() {
        tokio::task::yield_now().await;
    }
    assert!(!rig.db.store().collect_clean().await.unwrap());
}

/// Runs both chains of collect with one empty epoch each on the insert day `ins` to their normal end, which sets the
/// clean-stop mark.
async fn clean_end(collect: &Store, ins: i32) {
    let clock = Arc::new(Manual::new(i64::from(ins) * DAY_MS + 1_000));
    let inputs = || Inputs {
        clock: clock.clone(),
        ..Inputs::default()
    };
    let mut writers = writers(collect).await;
    writers.live = writers.live.with_inputs(inputs());
    writers.bulk = writers.bulk.with_inputs(inputs());
    let (rows, items) = chain::queues(&writers);
    drop(rows);
    let acks = Lanes::each(|_| tokio::sync::watch::Sender::new(None));
    let closed = tokio::sync::mpsc::unbounded_channel().0;
    chain::run(items, writers, acks, closed).await.unwrap();
}

/// The closed days at 00:15 UTC after the insert day `day`: the job and `doctor` give the same.
async fn closed(rig: &Rig, day: i32) -> Vec<i32> {
    let store = rig.db.store();
    let days = day::closed_days(store, after(day)).await.unwrap();
    let doctor = doctor::closed_days(store, day + 1).await.unwrap();
    assert_eq!(days, doctor);
    days
}

// Property: with the collect lock free and the clean-stop mark false the job does not work on day D, though D has ended:
// not after a writer whose epoch of D was cut between its steps, and not after the next start has completed the journal
// row of that epoch; a `batch` row of each lane with `ins` D + 1 closes D, that of one lane does not, and the job, once
// the marked locators of D are rebuilt, counts the events of the cut epoch too, and checks D. D + 1 closes once a chain ends cleanly. Source of truth:
// docs/spec/statistics.md#clean-stop, the epochs that the writer of collect writes here, and the count of their events.
#[tokio::test]
async fn closure() {
    let rig = Rig::new().await;
    rig.pg("UPDATE collect_stop SET clean = false").await;
    let relay = canonical("wss://closure.example").unwrap();
    let relay = rig.db.store().relay_id(&relay, "operator").await.unwrap();
    let events = synthetic(5);
    let collect = rig.db.store_as("collect").await;
    let idle = |report: &Report| {
        assert_eq!(steps(report), []);
        assert!(report.closed < Some(D), "{report:?}");
    };

    let mut first = writers(&collect).await;
    let whole = epoch(1, &events[..2], relay, D);
    first.live.commit(&whole).await.unwrap();
    rig.ch("ALTER TABLE sightings ADD CONSTRAINT held CHECK relay = 0")
        .await;
    let half = epoch(2, &events[2..], relay, D);
    first.live.commit(&half).await.unwrap_err();
    cut(&rig, first).await;
    rig.ch("ALTER TABLE sightings DROP CONSTRAINT held").await;
    assert_eq!(closed(&rig, D).await, Vec::<i32>::new());
    idle(&rig.run(D).await);

    let mut next = writers(&collect).await;
    assert_eq!(next.live.complete_journal().await.unwrap().len(), 1);
    cut(&rig, next).await;
    assert_eq!(closed(&rig, D).await, Vec::<i32>::new());
    idle(&rig.run(D).await);
    assert_eq!(rig.checkpoints().await, all_at(D - 1));

    let mut next = writers(&collect).await;
    let idle_epoch = |number| epoch(number, &[], relay, D + 1);
    next.live.commit(&idle_epoch(3)).await.unwrap();
    assert_eq!(closed(&rig, D + 1).await, Vec::<i32>::new(), "one lane");
    next.bulk.commit(&idle_epoch(4)).await.unwrap();
    cut(&rig, next).await;
    assert_eq!(closed(&rig, D + 1).await, [D]);
    // The locators can lack rows of the cut epoch, so its day is marked, and a table that asks them waits for maintain.
    let waits = rig.run_k(D + 1, ONE).await.failed;
    assert!(
        matches!(&waits[..], [Failure { table, day: D, error: Error::Waits { .. } }] if *table == "deletion_log"),
        "{waits:?}"
    );
    let rebuilt = repair::rebuild_marked_with(rig.db.store(), None, Hooks::default()).await;
    assert_eq!(rebuilt.unwrap().len(), LOCATORS.len());
    rig.run(D + 1).await;
    assert_eq!(rig.checkpoints().await, all_at(D));
    let counts = "SELECT (SELECT sum(n) FROM author_kind), (SELECT sum(n) FROM author_relay)";
    assert_eq!(rig.read(counts).await, ["5 5"]);

    clean_end(&collect, D + 1).await;
    assert_eq!(closed(&rig, D + 1).await, [D + 1], "the pass checked D");
    rig.run(D + 1).await;
    assert_eq!(rig.checkpoints().await, all_at(D + 1));
}

// Property: the count of a filter of whole days is the exact one of now, from the table of the closed day and what arrived
// after it, with the rows that the two writers of collect and the job of the day leave: with an event that both lanes have,
// one that a relay gives again on the next day, and new ones of that day in both lanes. Before the first closed day the
// record is counted. Source of truth: the events that are written here, and `docs/spec/api.md#count-of-days`.
#[tokio::test]
async fn the_count_of_now() {
    let rig = Rig::new().await;
    let store = rig.db.store();
    let events = synthetic(12);
    let collect = rig.db.store_as("collect").await;
    let mut relays = Vec::new();
    for url in ["wss://live.example", "wss://history.example"] {
        let url = canonical(url).unwrap();
        relays.push(store.relay_id(&url, "operator").await.unwrap());
    }
    // as after a start: the map knows no id, and the chain asks the record for each
    let epoch = |n: u64, events: &[Event], relay: usize, ins: i32| {
        let number = u64::try_from(i64::from(ins) * DAY_MS).unwrap() + 1_000 + n;
        epoch_of(number, events, relays[relay], ins, Seen::Unsure)
    };
    let q = crate::query::query(&rig).await;
    let count = async || {
        let every = Filter::default();
        let doc = q.count(&every, Some(GroupBy::Kind), ANSWER).await.unwrap();
        (doc.count, doc.plan, doc.complete_to)
    };

    let mut lanes = writers(&collect).await;
    let live = epoch(0, &events[..5], 0, D);
    lanes.live.commit(&live).await.unwrap();
    let bulk = epoch(1, &events[3..7], 1, D);
    lanes.bulk.commit(&bulk).await.unwrap();
    assert_eq!(count().await, (Some(7), "by_time".to_owned(), None));

    let next = [&events[..1], &events[7..9]].concat();
    let live = epoch(0, &next, 1, D + 1);
    lanes.live.commit(&live).await.unwrap();
    let bulk = epoch(1, &events[8..], 0, D + 1);
    lanes.bulk.commit(&bulk).await.unwrap();
    cut(&rig, lanes).await;
    rig.run(D + 1).await;
    assert_eq!(rig.checkpoints().await, all_at(D));
    assert_eq!(rig.read("SELECT sum(n) FROM kind_day").await, ["7"]);
    assert_eq!(count().await, (Some(12), "kind_day".to_owned(), None));
}

// Property: the closed days of the job are those of `doctor` in each case of the tests `doctor::day_closure`,
// `doctor::lost_session_keeps_day_open` and `doctor::journal_keeps_day_open`: an empty record, no `batch` row, one of the
// same day and one of a later day, a day that has not ended, a cut writer, a clean end, the next take of the lock, a
// running import with its lock and without it, a live writer that lost its lock session, a journal row, an acknowledged
// epoch of live that no sync covers, and a checked day. Source of truth: the days written by hand from docs/spec/statistics.md#day-job; `closed` compares the two.
#[tokio::test]
async fn closure_is_doctor_closure() {
    let rig = Rig::new().await;
    let none = Vec::<i32>::new();
    assert_eq!(closed(&rig, D + 4).await, none, "an empty record");
    rig.pg("UPDATE collect_stop SET clean = false").await;
    rig.write(&one_of_each(D, 1)).await;
    assert_eq!(closed(&rig, D + 1).await, none, "no batch row");
    let batch = |epoch: i32, writer: &str, ins: i32| {
        format!(
            "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) VALUES ({epoch}, '{writer}', now(), {ins}, 1, 1)"
        )
    };
    rig.pg(&batch(1, "live", D)).await;
    rig.pg(&batch(2, "bulk", D)).await;
    assert_eq!(closed(&rig, D + 1).await, none, "a batch of the same day");

    // A live writer without its session: the lock is free, and the epoch that it sealed on D is not written.
    let collect = rig.db.store_as("collect").await;
    let mut collect_run = writers(&collect).await;
    rig.pg(
        "SELECT pg_terminate_backend(pid) FROM pg_locks WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
         AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
         AND classid = x'6262636f'::bigint::oid AND objid = x'6c6c6563'::bigint::oid",
    )
    .await;
    while rig.db.store().collect_locked().await.unwrap() {
        tokio::task::yield_now().await;
    }
    assert_eq!(closed(&rig, D + 1).await, none, "a lost lock session");
    let relay = RelayId(1);
    // The first call finds the dead session, a later one takes the lock again.
    while collect_run
        .live
        .commit(&epoch(3, &[], relay, D + 1))
        .await
        .is_err()
    {}
    assert_eq!(closed(&rig, D + 1).await, none, "a batch of one lane");
    while collect_run
        .bulk
        .commit(&epoch(4, &[], relay, D + 1))
        .await
        .is_err()
    {}
    assert_eq!(closed(&rig, D).await, [D]);
    assert_eq!(closed(&rig, D + 3).await, [D], "D + 1 has no later batch");
    assert_eq!(closed(&rig, D - 1).await, none, "D has not ended");
    cut(&rig, collect_run).await;
    assert_eq!(closed(&rig, D + 3).await, [D], "a cut writer");
    rig.pg(&format!(
        "INSERT INTO epoch_journal (epoch, ins, n, rows) VALUES (9, {}, 0, '')",
        D + 1
    ))
    .await;
    assert_eq!(closed(&rig, D + 3).await, [D], "a journal row");
    rig.pg("DELETE FROM epoch_journal").await;
    rig.pg(&format!(
        "INSERT INTO live_journal (epoch, part, parts, ins, acked, whole) VALUES (3, 0, 1, {D}, true, '')"
    ))
    .await;
    assert_eq!(closed(&rig, D + 3).await, none, "rows that no sync covers");
    rig.pg("DELETE FROM live_journal").await;
    clean_end(&collect, D + 2).await;
    let four = [D, D + 1, D + 2, D + 3];
    assert_eq!(closed(&rig, D + 3).await, four, "a clean end");

    let import = session(&rig).await;
    lock(&import, "import:7").await;
    rig.pg("INSERT INTO job (name, state) VALUES ('import:7', 'running')")
        .await;
    assert_eq!(closed(&rig, D + 3).await, none, "an import with no batch");
    rig.pg(&batch(100, "import:7", D + 2)).await;
    assert_eq!(closed(&rig, D + 3).await, [D, D + 1], "a running import");
    drop(import);
    while closed(&rig, D + 3).await.len() < 4 {}

    let live = writers(&collect).await;
    assert_eq!(closed(&rig, D + 3).await, [D, D + 1], "the next take");
    cut(&rig, live).await;
    checked(&rig, D..=D).await;
    assert_eq!(closed(&rig, D + 3).await, [D + 1], "D is checked");
}
