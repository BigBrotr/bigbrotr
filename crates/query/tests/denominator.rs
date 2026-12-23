//! The denominators of the counts by month, as the core gives them to its answers
//! (docs/spec/api.md#denominators, docs/spec/statistics.md#coverage).

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::time::Duration;

use bigbrotr_core::doc::{MonthCoverage, MonthKindCoverage};
use bigbrotr_query::Budget;
use bigbrotr_query::denominator::{month, month_kindless};
use bigbrotr_store::testkit::TempDb;

use common::{ANSWER, database, done, query, run, too_broad};

/// The insert day 2026-12-09.
const D: u16 = 20_796;
const DAY: u64 = 86_400;
/// 00:00 UTC of 2025-09-01.
const SEPTEMBER: u64 = 1_756_684_800;

/// A history session of the relay `relay` on the insert day `day` that asked 2025-09 and 2025-10 and wrote them from
/// `from` on.
async fn session(db: &TempDb, relay: u32, day: u16, from: u64, status: &str) {
    let (asked, to) = (SEPTEMBER, SEPTEMBER + 61 * DAY);
    let started = u64::from(day) * DAY + 100;
    run(
        db,
        &format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) VALUES \
             ({relay}, {relay}, 'anon', 'req', \
              '{{\"since\":{asked},\"until\":{},\"skipped\":[[20000,29999]]}}', {from}, {to}, {started}, {}, '{status}')",
            to - 1,
            started + 10
        ),
    )
    .await;
}

/// The row that the job of the insert day `day` writes for a month (YYYYMM) of `days` days that the relay covered or
/// not.
async fn covered(db: &TempDb, relay: u32, of: u32, days: u64, is_covered: bool, day: u16) {
    let window = days * DAY;
    run(
        db,
        &format!(
            "INSERT INTO coverage_month (relay, month, access, method, covered_s, window_s, kinds_skipped, as_of) \
             VALUES ({relay}, {of}, 'anon', 'req', {}, {window}, [(20000, 29999)], {day})",
            if is_covered { window } else { 0 }
        ),
    )
    .await;
}

/// Ten relays that collect read on the insert day `D`, each with events of 2025-08: 62 on the relay 1, one on each of 2
/// to 9, 30 on the relay 10. All of them covered 2025-10, and all but the relay 10 covered 2025-09. History asks for
/// every time, from the day before on.
async fn record() -> TempDb {
    let db = database().await;
    run(
        &db,
        &format!(
            "INSERT INTO config_log (at, provenance, levels, since) VALUES ({}, 'all', '{{\"default\":\"full\"}}', 0)",
            (u64::from(D) - 1) * DAY
        ),
    )
    .await;
    let august = SEPTEMBER / DAY - 10;
    for relay in 1..=10 {
        let events = match relay {
            1 => 62,
            10 => 30,
            _ => 1,
        };
        for sql in [
            format!(
                "INSERT INTO relay_day (relay, day, ins, n) VALUES ({relay}, {august}, {D}, {events})"
            ),
            format!(
                "INSERT INTO relay_kind_month (relay, month, kind, ins, n) VALUES ({relay}, 202508, 1, {D}, {events})"
            ),
        ] {
            run(&db, &sql).await;
        }
        let from = SEPTEMBER + if relay == 10 { 30 * DAY } else { 0 };
        session(
            &db,
            relay,
            D,
            from,
            if relay == 10 { "refused_age" } else { "ok" },
        )
        .await;
    }
    db
}

async fn built(db: &TempDb) {
    for relay in 1..=10 {
        covered(db, relay, 202_509, 30, relay != 10, D).await;
        covered(db, relay, 202_510, 31, true, D).await;
    }
    for table in ["coverage_month", "relay_kind_month", "replication"] {
        done(db, table, D, "ok").await;
    }
}

fn of_month(relays: (u64, u64), weighted_share: f64, low_coverage: bool) -> MonthCoverage {
    MonthCoverage {
        month: "2025-09".to_owned(),
        relays_covered: relays.0,
        relays_collected: relays.1,
        weighted_share: Some(weighted_share),
        low_coverage,
    }
}

// Property: a month that nine of ten relays covered, the tenth with 30 % of the events of the months before, has low
// coverage in each of its counts, of every kind and with no kind, although the ratio of the relays is over the limit;
// the document has the four numbers and `bb.replication` the count itself, with the same denominators. The month after
// it, which all of them covered, has not. A kind that history does not ask for is covered by none. Source of truth: the
// counts by hand, 9 of 10 and 70 of 100, and the limit 0.8 of docs/spec/api.md#denominators.
#[tokio::test]
async fn low_coverage_month_wide() {
    let db = record().await;
    built(&db).await;
    run(
        &db,
        &format!(
            "INSERT INTO replication (month, kind, k, ins, delta) VALUES \
             (202509, 1, 2, {D}, 5), (202509, 7, 1, {D}, 3), (202510, 1, 2, {D}, 4)"
        ),
    )
    .await;
    let q = query(&db).await;

    let low = of_month((9, 10), 0.7, true);
    assert_eq!(
        month_kindless(&q, 202_509, D, ANSWER).await.unwrap(),
        Some(low.clone())
    );
    for kind in [0, 1, 7, 9735, 30_023, u16::MAX] {
        let got = month(&q, 202_509, kind, D, ANSWER).await.unwrap().unwrap();
        let same = MonthKindCoverage {
            month: low.month.clone(),
            kind,
            relays_covered: 9,
            relays_collected: 10,
            weighted_share: Some(0.7),
            low_coverage: true,
        };
        assert_eq!(got, same);
    }
    let whole = MonthCoverage {
        month: "2025-10".to_owned(),
        ..of_month((10, 10), 1.0, false)
    };
    assert_eq!(
        month_kindless(&q, 202_510, D, ANSWER).await.unwrap(),
        Some(whole)
    );
    let ephemeral = month(&q, 202_510, 20_001, D, ANSWER)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (ephemeral.relays_covered, ephemeral.low_coverage),
        (0, true)
    );

    let counts: Vec<(String, u16, u64, u64, u64, f64, bool)> = db
        .clickhouse_as(&db.reader().await)
        .query(&format!(
            "SELECT toString(month), kind, events, assumeNotNull(relays_covered), assumeNotNull(relays_collected), \
             assumeNotNull(weighted_share), assumeNotNull(low_coverage) FROM {}.bb_replication ORDER BY month, kind",
            db.name()
        ))
        .fetch_all()
        .await
        .unwrap();
    let row = |month: &str, kind, events, covered, share, low| {
        (month.to_owned(), kind, events, covered, 10, share, low)
    };
    assert_eq!(
        counts,
        [
            row("2025-09-01", 1, 5, 9, 0.7, true),
            row("2025-09-01", 7, 3, 9, 0.7, true),
            row("2025-10-01", 1, 4, 10, 1.0, false)
        ]
    );
}

// Property: while the job of `coverage_month` is a day behind the cut of an answer, because it did not run or failed, the
// denominators are those of its last day, never the relays of the one day over the coverage of the other; once it has
// the day, they are those of the cut. Before its first day they are computed from the sessions, and count what those of
// the cut covered: no month reads as covered by no relay because a table is empty. Source of truth: the sessions as
// written here, counted by hand.
#[tokio::test]
async fn job_behind_the_cut() {
    let db = record().await;
    // on the next day an eleventh relay, with no event before, covers both months
    session(&db, 11, D + 1, SEPTEMBER, "ok").await;
    run(
        &db,
        &format!(
            "INSERT INTO relay_day (relay, day, ins, n) VALUES (11, {}, {}, 5)",
            SEPTEMBER / DAY,
            D + 1
        ),
    )
    .await;
    let q = query(&db).await;
    let at = async |cut: u16| {
        month_kindless(&q, 202_509, cut, ANSWER)
            .await
            .unwrap()
            .unwrap()
    };
    let (first, second) = (of_month((9, 10), 0.7, true), of_month((10, 11), 0.7, true));
    assert_eq!(
        (at(D).await, at(D + 1).await),
        (first.clone(), second.clone())
    );

    built(&db).await;
    assert_eq!(
        (at(D).await, at(D + 1).await),
        (first.clone(), first.clone())
    );
    done(&db, "coverage_month", D, "failed").await;
    assert_eq!(at(D + 1).await, first);
    covered(&db, 11, 202_509, 30, true, D + 1).await;
    done(&db, "coverage_month", D + 1, "ok").await;
    assert_eq!((at(D).await, at(D + 1).await), (first, second));
}

// Property: a month that history does not ask for at the cut has no denominator, in place of 0 of 10 relays: one after
// the cut, and a number that names no month or one before 1970, also where its digits would read as a month of
// another year. The oldest month there is has one while history asks for every time. With no time in the budget the
// answer is `422 query-too-broad`. Source of truth: docs/spec/statistics.md#coverage.
#[tokio::test]
async fn month_outside_the_window() {
    let db = record().await;
    built(&db).await;
    let q = query(&db).await;
    for none in [
        0,
        9,
        196_912,
        202_500,
        202_513,
        202_701,
        215_001,
        19_999_912,
        u32::MAX,
    ] {
        assert_eq!(
            month_kindless(&q, none, D, ANSWER).await.unwrap(),
            None,
            "{none}"
        );
        assert_eq!(month(&q, none, 1, D, ANSWER).await.unwrap(), None, "{none}");
    }
    let oldest = month_kindless(&q, 197_001, D, ANSWER)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((oldest.relays_covered, oldest.relays_collected), (0, 10));

    let no_time = Budget {
        max_time: Duration::ZERO,
        ..ANSWER
    };
    too_broad(&month_kindless(&q, 202_509, D, no_time).await.unwrap_err());

    run(
        &db,
        &format!(
            "INSERT INTO config_log (at, provenance, levels, since) VALUES \
             ({}, 'all', '{{\"default\":\"full\"}}', {})",
            u64::from(D) * DAY,
            SEPTEMBER + 30 * DAY
        ),
    )
    .await;
    assert_eq!(month_kindless(&q, 202_509, D, ANSWER).await.unwrap(), None);
    assert!(
        month_kindless(&q, 202_510, D, ANSWER)
            .await
            .unwrap()
            .is_some()
    );
}
