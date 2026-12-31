//! `headline_log`: each headline of an insert day when its tables are done (docs/spec/statistics.md#headline-log). D is a
//! Wednesday, 2026-12-09, and D + 1 the Thursday after it: the last ended weeks start on 2026-11-30 and 2026-11-23.

use bigbrotr_core::doc::Headline;
use bigbrotr_jobs::stats::day::{self, Report};
use bigbrotr_jobs::stats::rebuild::{self, Removed};
use bigbrotr_jobs::stats::run::Session;
use bigbrotr_query::stats::{self, Paging, SummaryAsk};
use bigbrotr_store::ops::prune::{self, Action, History, Month};
use serde_json::json;

use crate::author_cohort::session;
use crate::coverage::{Walk, config, walks};
use crate::query::{ANSWER, query};
use crate::rebuild::{months, rig, trigger};
use crate::rig::{D, DAY, Ev, ONE, Rig, T, after, hex32};

/// The first seconds of 2026-10, 2026-11 and 2026-12.
const OCTOBER: u64 = 20_727 * DAY;
const NOVEMBER: u64 = 20_758 * DAY;
const DECEMBER: u64 = 20_788 * DAY;

const LOG: &str = "SELECT insert_day, name, ifNull(toString(start), 'all'), round(value, 4), \
                   ifNull(toString(relays_covered), '-'), ifNull(toString(relays_collected), '-'), \
                   ifNull(toString(low_coverage), '-') FROM bb_headline_log ORDER BY insert_day, name, start DESC";
/// Every row as it is stored, with the time of its write.
const STORED: &str = "SELECT * FROM headline_log ORDER BY ALL";

/// An event of the author `author` seen on `relays` on the insert day `ins`.
fn ev(n: u64, kind: u16, author: u8, at: u64, relays: &[u32], ins: i32) -> Ev {
    let mut ev = Ev::new(kind, &hex32(author, 1), at, &hex32(0x10, n), ins);
    let seen = ev.seen[0];
    ev.seen = relays
        .iter()
        .map(|&relay| crate::rig::Seen { relay, ..seen })
        .collect();
    ev
}

/// The record of two insert days. Relay 1 covered October and November, relay 2 November alone.
async fn two_days(rig: &Rig) {
    rig.write(&[
        ev(1, 1, 1, OCTOBER, &[1], D),
        ev(2, 1, 2, OCTOBER + DAY, &[1, 2], D),
        ev(3, 1, 1, NOVEMBER, &[1, 2], D),
        ev(4, 1, 3, NOVEMBER + DAY, &[1], D),
        ev(5, 7, 3, NOVEMBER + 2 * DAY, &[2], D),
        // A key of gift wraps alone is no author.
        ev(6, 1059, 9, NOVEMBER + 3 * DAY, &[2], D),
        ev(7, 1, 2, NOVEMBER + 23 * DAY, &[1], D),
        ev(8, 1, 1, DECEMBER, &[1], D),
        ev(9, 1, 4, DECEMBER + DAY, &[1], D),
        ev(10, 1, 1, T, &[1], D),
        ev(11, 1, 2, T + DAY - 1, &[1], D),
        ev(12, 1, 1, T + DAY, &[1], D + 1),
        // A late note of November.
        ev(13, 1, 5, NOVEMBER + 5 * DAY, &[1], D + 1),
    ])
    .await;
    config(rig, T - 100 * DAY, 0, r#"{"default":"full"}"#).await;
    let both = [
        Walk::ok(1, (OCTOBER, DECEMBER)),
        Walk::ok(2, (NOVEMBER, DECEMBER)),
    ];
    walks(rig, 1, &both).await;
}

/// The rows of `day` that a run at it writes before the first run of the monthly tables, counted by hand.
fn first_cut(day: &str) -> Vec<String> {
    let rows = [
        "authors_day 2026-12-09 2 0 2 true",
        "authors_month 2026-11-01 3 2 2 false",
        "authors_month 2026-10-01 2 1 2 true",
        "authors_week 2026-11-30 2 2 2 false",
        "authors_week 2026-11-23 1 2 2 false",
        "events_day 2026-12-09 2 0 2 true",
        "events_month 2026-11-01 5 2 2 false",
        "events_month 2026-10-01 2 1 2 true",
        "events_on_relays_total all 13 - - -",
        "events_total all 11 - - -",
        "one_relay_share 2026-11-01 0.6667 2 2 false",
        "one_relay_share 2026-10-01 0.5 1 2 true",
        "received_bytes_total all 11 - - -",
        "relays_p50 2026-11-01 1 2 2 false",
        "relays_p50 2026-10-01 1 1 2 true",
    ];
    rows.map(|row| format!("{day} {row}")).to_vec()
}

/// The rows of D + 1: those of the monthly tables are of their runs after D, which gave D the same ones.
const SECOND_CUT: [&str; 30] = [
    "authors_day 2026-12-10 1 0 2 true",
    "authors_day 2026-12-09 2 0 2 true",
    "authors_month 2026-11-01 4 2 2 false",
    "authors_month 2026-10-01 2 1 2 true",
    "authors_new_month 2026-11-01 1 2 2 false",
    "authors_new_month 2026-10-01 2 1 2 true",
    "authors_note_month 2026-11-01 3 2 2 false",
    "authors_note_month 2026-10-01 2 1 2 true",
    "authors_one_event all 1 - - -",
    "authors_total all 4 - - -",
    "authors_two_days_month 2026-11-01 1 2 2 false",
    "authors_two_days_month 2026-10-01 0 1 2 true",
    "authors_week 2026-11-30 2 2 2 false",
    "authors_week 2026-11-23 1 2 2 false",
    "events_day 2026-12-10 1 0 2 true",
    "events_day 2026-12-09 2 0 2 true",
    "events_month 2026-11-01 6 2 2 false",
    "events_month 2026-10-01 2 1 2 true",
    "events_on_relays_total all 15 - - -",
    "events_total all 13 - - -",
    "one_relay_share 2026-11-01 0.75 2 2 false",
    "one_relay_share 2026-10-01 0.5 1 2 true",
    "one_time_keys all 1 - - -",
    "received_bytes_total all 13 - - -",
    "relays_90 2026-11-01 2 2 2 false",
    "relays_90 2026-10-01 1 1 2 true",
    "relays_half 2026-11-01 1 2 2 false",
    "relays_half 2026-10-01 1 1 2 true",
    "relays_month 2026-11-01 2 2 2 false",
    "relays_month 2026-10-01 2 1 2 true",
];

fn second_cut() -> Vec<String> {
    let mut rows = SECOND_CUT.map(|row| format!("2026-12-10 {row}")).to_vec();
    rows.extend([
        "2026-12-10 relays_p50 2026-11-01 1 2 2 false".to_owned(),
        "2026-12-10 relays_p50 2026-10-01 1 1 2 true".to_owned(),
    ]);
    rows
}

/// The rows of D + 1 of the names that `first_cut` has: no run of the month end is done.
fn before_the_months() -> Vec<String> {
    let mut rows = second_cut();
    rows.retain(|row| is_of_a_day(row));
    rows
}

/// Whether `first_cut` has the name of `row`: its table is one of the day job.
fn is_of_a_day(row: &str) -> bool {
    let named = format!(" {} ", row.split(' ').nth(1).unwrap());
    first_cut("").iter().any(|r| r.contains(&named))
}

/// The rows of D once the runs of the month end that are due at it are done.
fn first_cut_and_months() -> Vec<String> {
    let of_months = second_cut().into_iter().filter(|row| !is_of_a_day(row));
    let of_months = of_months.map(|row| row.replacen("2026-12-10", "2026-12-09", 1));
    let mut rows = first_cut("2026-12-09");
    rows.extend(of_months);
    rows.sort_by_cached_key(|row| {
        let name = row.split(' ').nth(1).unwrap().to_owned();
        let start = row.split(' ').nth(2).unwrap().to_owned();
        (name, std::cmp::Reverse(start))
    });
    rows
}

/// The rows of `day` in the log.
async fn log_of(rig: &Rig, day: &str) -> Vec<String> {
    let mut rows = rig.read(LOG).await;
    rows.retain(|row| row.starts_with(day));
    rows
}

/// One run of the job at 00:15 UTC after `day`, which had something to do.
async fn job(rig: &Rig, day: i32) -> Report {
    assert!(day::due(rig.job(), after(day)).await.unwrap());
    day::run(rig.job(), after(day), ONE).await.unwrap().unwrap()
}

/// A run at `day` finds nothing to do and changes no row of the log.
async fn quiet(rig: &Rig, day: i32) {
    let stored = rig.read(STORED).await;
    assert!(!day::due(rig.job(), after(day)).await.unwrap());
    day::run(rig.job(), after(day), ONE).await.unwrap().unwrap();
    assert_eq!(rig.read(STORED).await, stored);
}

// Property: after the job of a day each headline has a row for its last ended period and the one before, with the value
// of its view at that cut and the kind-less coverage of its month; a period with no event has none; the names of a table
// of the month end get theirs after its run, while the tables stand at the day; two rows of a period are its revision by
// a late event. Source of truth: the events of `two_days`, counted by hand by the definitions of docs/spec/statistics.md.
#[tokio::test]
async fn rows_of_a_closed_day() {
    let rig = rig().await;
    two_days(&rig).await;
    rig.run(D).await;
    assert_eq!(rig.read(LOG).await, first_cut("2026-12-09"));
    months(&rig).await;
    let report = job(&rig, D).await;
    assert!(report.days.is_empty() && report.failed.is_empty());
    assert_eq!(rig.read(LOG).await, first_cut_and_months());
    quiet(&rig, D).await;
    rig.run(D + 1).await;
    assert_eq!(log_of(&rig, "2026-12-09").await, first_cut_and_months());
    assert_eq!(log_of(&rig, "2026-12-10").await, second_cut());
}

// Property: a table that the job has not ended holds back the headlines that read it and no other one. With the last
// table of the day held, every headline whose tables are done is there; with a table of a headline held, the others are,
// and it gets its rows, for the same day, once the table is done. Source of truth: the cut counted by hand.
#[tokio::test]
async fn each_when_its_tables_are_done() {
    let rig = rig().await;
    two_days(&rig).await;
    let other = session(&rig).await;
    let held = ["relay_reach", "replication", "active_authors"].map(|table| format!("day:{table}"));
    for lock in &held {
        assert!(other.try_lock(lock).await.unwrap());
    }
    job(&rig, D).await;
    // The summary shows them, and names the others.
    let ask = SummaryAsk {
        names: vec![Headline::EventsTotal, Headline::EventsMonth],
        ..SummaryAsk::default()
    };
    let page = Paging {
        limit: 10,
        after: None,
    };
    let q = query(&rig).await;
    let summary = stats::summary(&q, &ask, page, ANSWER).await;
    let summary = serde_json::to_value(summary.unwrap()).unwrap();
    assert_eq!(summary["items"][0]["last"]["value"], 11);
    assert_eq!(summary["missing"], json!({"events_month": "not_yet"}));
    // `replication` is one of the tables of the coverage too.
    let of_seen = |row: &String| row.contains("_total ");
    let expected: Vec<String> = (first_cut("2026-12-09").into_iter())
        .filter(of_seen)
        .collect();
    assert_eq!(rig.read(LOG).await, expected);
    let stored = rig.read(STORED).await;
    other.unlock(&held[1]).await.unwrap();
    job(&rig, D).await;
    let of_active = |row: &String| row.contains(" authors_");
    let mut expected = first_cut("2026-12-09");
    expected.retain(|row| !of_active(row));
    assert_eq!(rig.read(LOG).await, expected);
    other.unlock(&held[2]).await.unwrap();
    job(&rig, D).await;
    assert_eq!(rig.read(LOG).await, first_cut("2026-12-09"));
    let now = rig.read(STORED).await;
    assert!(stored.iter().all(|row| now.contains(row)), "written again");
    other.unlock(&held[0]).await.unwrap();
}

// Property: a headline gets its rows once: a second run writes none, also after a stop between the insert and the mark, and
// a run beside the one that holds the working tables does nothing. A step that did not write its rows gets another turn
// while no table is past the day, and none after it. The rows that a run writes late have the values of their own cut.
// Source of truth: the rows as stored, with their time, and the two cuts counted by hand.
#[tokio::test]
async fn written_once() {
    let rig = rig().await;
    two_days(&rig).await;
    let other = session(&rig).await;
    assert!(other.try_lock("day_pass").await.unwrap());
    assert!(day::run(rig.job(), after(D), ONE).await.unwrap().is_none());
    other.unlock("day_pass").await.unwrap();

    rig.ch("ALTER TABLE headline_log ADD CONSTRAINT held CHECK value < 0")
        .await;
    let report = job(&rig, D).await;
    let failed: Vec<_> = report.failed.iter().map(|f| (f.table, f.day)).collect();
    assert_eq!(failed, [("headline_log", D)]);
    assert!(rig.read(LOG).await.is_empty());
    rig.ch("ALTER TABLE headline_log DROP CONSTRAINT held")
        .await;
    // The next run comes with the next day closed: the rows of D are written before a table starts D + 1.
    let report = job(&rig, D + 1).await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(log_of(&rig, "2026-12-09").await, first_cut("2026-12-09"));
    assert_eq!(log_of(&rig, "2026-12-10").await, before_the_months());
    quiet(&rig, D + 1).await;

    // A stop between the insert and the mark.
    rig.pg("UPDATE job SET checkpoint = jsonb_set(checkpoint, '{written}', '[]') WHERE name = 'headline'")
        .await;
    let stored = rig.read(STORED).await;
    job(&rig, D + 1).await;
    assert_eq!(rig.read(STORED).await, stored);
    quiet(&rig, D + 1).await;
}

// Property: a rebuild of a table and a removal of a whole month leave each row of the log as it was. After the removal
// the totals of authors are of all time while `author_kind` counts the month, and from the oldest month that it counts
// once a rebuild has lost it. Source of truth: the rows as stored, with their time, and
// docs/spec/statistics.md#rebuild, step 5.
#[tokio::test]
async fn not_rebuilt() {
    let rig = rig().await;
    rig.db.make_views().await;
    two_days(&rig).await;
    rig.run(D).await;
    months(&rig).await;
    rig.run(D + 1).await;
    let stored = rig.read(STORED).await;
    let rebuild = async |tables: &[&str], day: i32| {
        let ran = rebuild::run(rig.job(), tables, Removed::Keep, after(day), ONE).await;
        let ran = ran.unwrap().unwrap();
        assert!(ran.failed.is_empty(), "{:?}", ran.failed);
    };
    rebuild(&["kind_day"], D + 1).await;
    let action = Action::Before {
        month: Month::parse("2026-11").unwrap(),
        since: History::LiveOnly,
    };
    prune::apply(rig.db.store(), action, Some("2026-11"), false)
        .await
        .unwrap();
    rig.locate().await;
    rebuild(&["kind_day"], D + 1).await;
    assert_eq!(rig.read(STORED).await, stored);

    let totals = async |day: &str| {
        let mut rows = log_of(&rig, day).await;
        rows.retain(|r| r.contains("authors_total") || r.contains(" events_total"));
        rows
    };
    rig.write(&[ev(14, 1, 1, T + 2 * DAY, &[1], D + 2)]).await;
    rig.run(D + 2).await;
    let of_all = ["authors_total all 4 - - -", "events_total all 14 - - -"];
    assert_eq!(
        totals("2026-12-11").await,
        of_all.map(|r| format!("2026-12-11 {r}"))
    );
    rebuild(&["author_kind", "author_dist"], D + 2).await;
    rig.write(&[ev(15, 1, 1, T + 3 * DAY, &[1], D + 3)]).await;
    rig.run(D + 3).await;
    let kept = [
        "authors_total 2026-11-01 5 - - -",
        "events_total all 15 - - -",
    ];
    assert_eq!(
        totals("2026-12-12").await,
        kept.map(|r| format!("2026-12-12 {r}"))
    );
}

// Property: a name whose table does not stand at the day has no row for it, and the other names have theirs: a table that
// is not built, one in state `rebuilding`, and one that failed on the day. A table that comes to the last day still gives
// it its rows, and none to the day before, which it passed with the last one. Source of truth: the two cuts counted by
// hand.
#[tokio::test]
async fn no_table_no_row() {
    let rig = rig().await;
    two_days(&rig).await;
    rig.pg("DELETE FROM derived WHERE tbl = 'author_cohort'")
        .await;
    rig.ch("ALTER TABLE active_authors ADD CONSTRAINT held CHECK n < 0")
        .await;
    let without = |rows: Vec<String>, gone: &[&str]| -> Vec<String> {
        let left = rows.into_iter();
        left.filter(|row| !gone.iter().any(|name| row.contains(name)))
            .collect()
    };
    let of_active = ["authors_day", "authors_week", "authors_month"];
    let of_cohort = ["authors_new_month", "authors_two_days_month"];
    let of_holders = ["relays_month", "relays_half", "relays_90"];
    let report = job(&rig, D).await;
    assert_eq!(report.failed.len(), 1);
    let first = without(first_cut("2026-12-09"), &of_active);
    assert_eq!(rig.read(LOG).await, first);
    months(&rig).await;
    rig.checkpoint("holder_month", D, "rebuilding").await;
    job(&rig, D + 1).await;
    let gone = [&of_active[..], &of_cohort, &of_holders].concat();
    let first = without(first_cut_and_months(), &gone);
    assert_eq!(log_of(&rig, "2026-12-09").await, first);
    let second = without(second_cut(), &gone);
    assert_eq!(log_of(&rig, "2026-12-10").await, second);

    rig.ch("ALTER TABLE active_authors DROP CONSTRAINT held")
        .await;
    rig.checkpoint("holder_month", D, "ok").await;
    let report = job(&rig, D + 1).await;
    let days: Vec<_> = report.days.iter().map(|done| done.days).collect();
    assert_eq!(days, [(D, D + 1)]);
    let second = without(second_cut(), &of_cohort);
    assert_eq!(rig.read(LOG).await, [first, second].concat());
}

// Property: a pass over two days that wait shows the second one, so the log has the rows of that day and none of the
// first. Source of truth: the second cut counted by hand.
#[tokio::test]
async fn a_pass_shows_its_last_day() {
    let rig = rig().await;
    two_days(&rig).await;
    job(&rig, D + 1).await;
    assert_eq!(rig.read(LOG).await, before_the_months());
    quiet(&rig, D + 1).await;
}

// Property: the first closed day of an installation has its headlines, although a rebuild makes every table and no job of
// the day runs: once with the values of the tables, the monthly ones among them; and a rebuild of one table opens no day
// again, and none that another table lacks. Source of truth: the cut counted by hand.
#[tokio::test]
async fn a_first_day_has_its_rows() {
    let rig = rig().await;
    two_days(&rig).await;
    rig.pg("DELETE FROM derived").await;
    let report = trigger(&rig, D).await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert!(rig.read(LOG).await.is_empty());
    job(&rig, D).await;
    let of_days = rig.read(LOG).await;
    for row in first_cut("2026-12-09") {
        assert!(of_days.contains(&row), "{row}");
    }
    assert!(of_days.iter().any(|row| row.contains("relays_month")));
    quiet(&rig, D).await;

    rig.pg("DELETE FROM derived WHERE tbl = 'kind_day'").await;
    trigger(&rig, D).await.unwrap();
    quiet(&rig, D).await;

    // While a removal has the lock of the day job, the tables beside a rebuild get no day.
    rig.write(&[ev(14, 1, 1, T + 2 * DAY, &[1], D + 2)]).await;
    rig.pg("DELETE FROM derived WHERE tbl = 'kind_day'").await;
    let removal = Session::open(rig.job()).await.unwrap();
    assert!(removal.try_lock("day_job").await.unwrap());
    trigger(&rig, D + 2).await.unwrap();
    let mark = "SELECT checkpoint->>'day' FROM job WHERE name = 'headline'";
    let mark: String = rig.db.postgres().query_one(mark, &[]).await.unwrap().get(0);
    assert_eq!(mark, D.to_string());
}

// Property: a rebuild of one table alone, as a person asks for it before the others are made, gives the last closed day
// the headlines of that table and takes no other one from it: on the first day of an installation, and after a restore,
// which leaves every table in state `rebuilding`. Source of truth: the cut counted by hand.
#[tokio::test]
async fn one_table_first() {
    for before in [
        "DELETE FROM derived",
        "UPDATE derived SET state = 'rebuilding'",
    ] {
        let rig = rig().await;
        two_days(&rig).await;
        rig.pg(before).await;
        let one = rebuild::run(rig.job(), &["seen_day"], Removed::Keep, after(D), ONE);
        let report = rig.beside_collect(Box::pin(one)).await.unwrap().unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        job(&rig, D).await;
        let first = rig.read(LOG).await;
        assert_eq!(first.len(), 3, "{before}: {first:?}");
        assert!(first.iter().all(|row| row.contains("_total all ")));
        rig.pg("DELETE FROM derived WHERE tbl != 'seen_day'").await;
        trigger(&rig, D).await.unwrap();
        job(&rig, D).await;
        let of_days = rig.read(LOG).await;
        for row in first_cut("2026-12-09") {
            assert!(of_days.contains(&row), "{before}: {row}");
        }
    }
}

// Property: with provenance `off` no headline counts an arrival: the total of the events on relays has no row, and never
// 0, while the total of the events has its number, and the summary gives the word. Source of truth:
// docs/spec/statistics.md#headline-log, the three events with no relay written here.
#[tokio::test]
async fn no_arrival_is_no_zero() {
    let rig = rig().await;
    rig.ch(&format!(
        "INSERT INTO config_log (at, provenance, levels, since) VALUES ({}, 'off', '{{\"default\":\"full\"}}', 0)",
        T - 100 * DAY
    ))
    .await;
    rig.write(&[
        ev(1, 1, 1, OCTOBER, &[], D),
        ev(2, 1, 1, NOVEMBER, &[], D),
        ev(3, 1, 1, T, &[], D),
    ])
    .await;
    rig.run(D).await;
    let rows = rig.read(LOG).await;
    let of = |name: &str| {
        rows.iter()
            .filter(|row| row.contains(name))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        of(" events_total "),
        ["2026-12-09 events_total all 3 - - -"]
    );
    assert!(of("events_on_relays_total").is_empty(), "{rows:?}");
    let ask = SummaryAsk::default();
    let whole = Paging {
        limit: 500,
        after: None,
    };
    let doc = stats::summary(&query(&rig).await, &ask, whole, ANSWER).await;
    let missing = serde_json::to_value(doc.unwrap().missing).unwrap();
    assert_eq!(missing["events_on_relays_total"], json!("not_recorded"));
}
