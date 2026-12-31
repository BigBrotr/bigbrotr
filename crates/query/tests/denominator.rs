//! The denominators of the counts by month, as the core gives them to its answers
//! (docs/spec/api.md#denominators, docs/spec/statistics.md#coverage).

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::time::Duration;

use bigbrotr_core::doc::{MonthCoverage, MonthKindCoverage};
use bigbrotr_query::denominator::{Denominator, Denominators, month, month_kindless};
use bigbrotr_query::{Budget, Query, Rest};
use bigbrotr_store::coverage;
use bigbrotr_store::lookup::{Door, Limit, Limits};
use bigbrotr_store::testkit::TempDb;

use common::{ANSWER, budget, database, done, query, run, too_broad};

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

/// The denominators of `of`, counts with no kind, at the cut `cut`.
async fn kindless(q: &Query, of: &[u32], cut: u16) -> Denominators<MonthCoverage> {
    month_kindless(q, of, cut, Rest::of(ANSWER)).await.unwrap()
}

fn at<T>(as_of: u16, of: impl Into<Vec<Denominator<T>>>) -> Denominators<T> {
    Denominators {
        as_of,
        of: of.into(),
        missing: None,
    }
}

async fn built(db: &TempDb) {
    for relay in 1..=10 {
        covered(db, relay, 202_509, 30, relay != 10, D).await;
        covered(db, relay, 202_510, 31, true, D).await;
    }
    for table in [
        "coverage_month",
        "relay_day",
        "relay_kind_month",
        "replication",
    ] {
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
    db.make_views().await;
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
    let whole = MonthCoverage {
        month: "2025-10".to_owned(),
        ..of_month((10, 10), 1.0, false)
    };
    // in the order of the request, a month asked twice too
    assert_eq!(
        kindless(&q, &[202_510, 202_509, 202_510], D).await,
        at(
            D,
            [&whole, &low, &whole].map(|m| Denominator::Of(m.clone()))
        )
    );
    let of_kind = |kind, of: &MonthCoverage| {
        Denominator::Of(MonthKindCoverage {
            month: of.month.clone(),
            kind,
            relays_covered: of.relays_covered,
            relays_collected: of.relays_collected,
            weighted_share: of.weighted_share,
            low_coverage: of.low_coverage,
        })
    };
    let kinds = [0, 1, 7, 9735, 30_023, u16::MAX];
    let mut counts = kinds.map(|kind| (202_509, kind)).to_vec();
    let mut want = kinds.map(|kind| of_kind(kind, &low)).to_vec();
    counts.extend([(202_510, 20_001), (202_510, 1)]);
    let none = MonthCoverage {
        month: "2025-10".to_owned(),
        ..of_month((0, 10), 0.0, true)
    };
    want.extend([of_kind(20_001, &none), of_kind(1, &whole)]);
    let got = month(&q, &counts, D, Rest::of(ANSWER)).await.unwrap();
    assert_eq!(got, at(D, want));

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
// denominators are those of its last day, and the answer names that day: never the relays of the one day over the
// coverage of the other. Once the jobs have the day, they are those of the cut. Before its first day they come from the
// sessions, and count what those of the cut covered: no month reads as covered by no relay because a table is empty.
// Source of truth: the sessions as written here, counted by hand.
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
    done(&db, "relay_day", D + 1, "ok").await;
    let q = query(&db).await;
    let of = async |cut: u16| kindless(&q, &[202_509], cut).await;
    let first = at(D, [Denominator::Of(of_month((9, 10), 0.7, true))]);
    let second = at(D + 1, [Denominator::Of(of_month((10, 11), 0.7, true))]);
    assert_eq!(
        (of(D).await, of(D + 1).await),
        (first.clone(), second.clone())
    );

    built(&db).await;
    assert_eq!(
        (of(D).await, of(D + 1).await),
        (first.clone(), first.clone())
    );
    done(&db, "coverage_month", D, "failed").await;
    assert_eq!(of(D + 1).await, first);
    covered(&db, 11, 202_509, 30, true, D + 1).await;
    for table in ["coverage_month", "relay_day"] {
        done(&db, table, D + 1, "ok").await;
    }
    assert_eq!((of(D).await, of(D + 1).await), (first, second));
}

// Property: the steps of `relay_day` and `coverage_month` do not wait for each other, so while `relay_day` is a day behind
// the answer is of the last day of `relay_day`: a low coverage that the events of the next day bring is never hidden
// under the name of that day, and an answer asked again at its own day is the same one. Before the first day of
// `relay_day` nothing is known, in place of 0 covered relays. Source of truth: the sessions and the events as written
// here, counted by hand.
#[tokio::test]
async fn relay_day_behind() {
    let db = record().await;
    // Of the events of 2025-08 the relay 1 has 200 more, so the covered relays have 270 of 300. On the next day the
    // relay 10, which did not cover 2025-09, gets 3,075, and an eleventh relay, which did, its first ones.
    let august = SEPTEMBER / DAY - 9;
    session(&db, 11, D + 1, SEPTEMBER, "ok").await;
    for (relay, day, ins, events) in [
        (1, august, D, 200),
        (10, august, D + 1, 3_075),
        (11, august + 9, D + 1, 5),
    ] {
        run(
            &db,
            &format!(
                "INSERT INTO relay_day (relay, day, ins, n) VALUES ({relay}, {day}, {ins}, {events})"
            ),
        )
        .await;
    }
    let q = query(&db).await;
    let of = async |cut: u16| kindless(&q, &[202_509], cut).await;
    covered(&db, 11, 202_509, 30, true, D + 1).await;
    done(&db, "coverage_month", D + 1, "ok").await;
    assert_eq!(of(D + 1).await, at(0, [Denominator::NotYet]));

    built(&db).await;
    done(&db, "coverage_month", D + 1, "ok").await;
    done(&db, "relay_day", D, "failed").await;
    let first = at(D, [Denominator::Of(of_month((9, 10), 0.9, false))]);
    assert_eq!(
        (of(D).await, of(D + 1).await),
        (first.clone(), first.clone())
    );
    done(&db, "relay_day", D + 1, "ok").await;
    let second = at(D + 1, [Denominator::Of(of_month((10, 11), 0.08, true))]);
    assert_eq!((of(D).await, of(D + 1).await), (first, second));
}

// Property: a month that history does not ask for at the cut has no denominator, in place of 0 of 10 relays, and neither
// has a number that names no month or one before 1970, also where its digits would read as a month of another year. A
// month after the cut is not known yet. The oldest month there is has one while history asks for every time. An answer
// with no count gets no denominator. With no time in the budget the answer is `422 query-too-broad`. Source of truth:
// docs/spec/statistics.md#coverage.
#[tokio::test]
async fn month_outside_the_window() {
    let db = record().await;
    built(&db).await;
    let q = query(&db).await;
    let no_month = [0, 9, 196_912, 202_500, 202_513, u32::MAX];
    let later = [202_701, 215_001, 19_999_912];
    let asked = [&no_month[..], &later, &[197_001]].concat();
    let got = kindless(&q, &asked, D).await;
    let (of, oldest) = got.of.split_at(asked.len() - 1);
    assert_eq!(
        of[..no_month.len()],
        no_month.map(|_| Denominator::NotAsked)
    );
    assert_eq!(of[no_month.len()..], later.map(|_| Denominator::NotYet));
    assert!(
        matches!(&oldest[0], Denominator::Of(m) if (m.relays_covered, m.relays_collected) == (0, 10)),
        "{oldest:?}"
    );
    assert_eq!(kindless(&q, &[], D).await, at(D, []));

    let no_time = Budget {
        max_time: Duration::ZERO,
        ..ANSWER
    };
    let late = month_kindless(&q, &[202_509], D, Rest::of(no_time)).await;
    too_broad(&late.unwrap_err());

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
    let got = kindless(&q, &[202_509, 202_510], D).await;
    assert_eq!(got.of[0], Denominator::NotAsked);
    assert!(matches!(&got.of[1], Denominator::Of(m) if m.month == "2025-10"));
}

// Property: a month in which collect read no relay has 0 of 0 relays, no weighted share and low coverage, with a kind and
// with none. At the turn of a month, with the job of `coverage_month` still at the last day of November, December is "not
// yet" and never "not asked": the job has no day of it. The answer has the day of its numbers, and at that day it is the
// same answer again. Once the job has the first of December, the month has its denominators. Source of truth: the
// two sessions written here, counted by hand.
#[tokio::test]
async fn turn_of_a_month() {
    /// 2026-11-30.
    const LAST: u16 = 20_787;
    let db = database().await;
    run(
        &db,
        "INSERT INTO config_log (at, provenance, levels, since) VALUES (1, 'all', '{\"default\":\"full\"}', 0)",
    )
    .await;
    done(&db, "relay_day", LAST + 2, "ok").await;
    let q = query(&db).await;
    let empty = MonthCoverage {
        month: "2026-11".to_owned(),
        weighted_share: None,
        ..of_month((0, 0), 0.0, true)
    };
    let of = kindless(&q, &[202_611], LAST).await;
    assert_eq!(of, at(LAST, [Denominator::Of(empty)]));
    let of = month(&q, &[(202_611, 1)], LAST, Rest::of(ANSWER)).await;
    assert!(matches!(&of.unwrap().of[0], Denominator::Of(m)
            if (m.relays_covered, m.relays_collected, m.weighted_share, m.low_coverage) == (0, 0, None, true)));

    session(&db, 1, LAST, SEPTEMBER, "ok").await;
    done(&db, "coverage_month", LAST, "ok").await;
    let asked = [202_611, 202_612, 202_701];

    let behind = kindless(&q, &asked, LAST).await;
    assert_eq!(behind.as_of, LAST);
    assert!(matches!(&behind.of[0], Denominator::Of(m) if m.relays_collected == 1));
    assert_eq!(behind.of[1..], [Denominator::NotYet, Denominator::NotYet]);
    for cut in [LAST + 1, LAST + 2] {
        assert_eq!(kindless(&q, &asked, cut).await, behind, "{cut}");
    }

    session(&db, 2, LAST + 1, SEPTEMBER, "ok").await;
    done(&db, "coverage_month", LAST + 1, "ok").await;
    let first = kindless(&q, &asked, LAST + 2).await;
    assert_eq!(first.as_of, LAST + 1);
    assert!(
        matches!(&first.of[1], Denominator::Of(m) if m.relays_collected == 1),
        "{first:?}"
    );
    assert_eq!(first.of[2], Denominator::NotYet);
    assert_eq!(kindless(&q, &asked, LAST).await, behind);
}

// Property: the largest page, 1,000 counts of as many months and kinds, gets its denominators in one answer, each the one
// of its month, and no relay covered a kind that relays serve to its parties alone. Source of truth: the counts of
// `low_coverage_month_wide`; docs/spec/collect.md#restricted.
#[tokio::test]
async fn largest_page() {
    let db = record().await;
    built(&db).await;
    let q = query(&db).await;
    let counts: Vec<(u32, u16)> = (0..500)
        .flat_map(|kind| [(202_509, kind), (202_510, kind)])
        .collect();
    let got = month(&q, &counts, D, Rest::of(ANSWER)).await.unwrap();
    assert_eq!(got.of.len(), counts.len());
    for ((month, kind), of) in counts.iter().zip(&got.of) {
        let covered = match (*month, *kind) {
            (_, 4 | 78) => 0,
            (202_509, _) => 9,
            _ => 10,
        };
        assert!(
            matches!(of, Denominator::Of(m) if (m.kind, m.relays_covered) == (*kind, covered)),
            "{month} {kind}: {of:?}"
        );
    }
}

// Property: every relay of a month counts, also when their numbers in digits are more than the 128 KiB that ClickHouse
// takes as one parameter. Source of truth: 20,000 numbers of six digits, every fifth one, beside the ten of `record`.
#[tokio::test]
async fn relays_past_a_parameter() {
    let db = record().await;
    built(&db).await;
    let started = u64::from(D) * DAY;
    let more = format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
         SELECT 100000 + 5 * number AS id, id, 'anon', 'req', '{{}}', 0, 0, {started}, {started}, 'refused' FROM numbers(20000)"
    );
    run(&db, &more).await;
    let want = at(D, [Denominator::Of(of_month((9, 20_010), 0.7, true))]);
    assert_eq!(kindless(&query(&db).await, &[202_509], D).await, want);
}

// Property: a relay whose last event is years before the month could have held events of it, so its sessions cover it;
// one whose first event is after the month could not, and one whose first event is in the last second of the month
// could. At the current cut the answer reads of `relay_day` the days that weigh the months, and not the years before
// them: a table over the budget of the request is no error. A relay whose old events `relay_span` does not have, as it
// is a day behind or was built again without the removed months, counts all the same. Only while that can be is a relay
// with no old event looked up in all its days, and only the months whose weights are asked for read days. At an earlier cut a relay does
// not count for the events that came later, which `relay_span` has. Source of truth: the rows written here, counted by
// hand.
#[tokio::test]
async fn events_before_the_months() {
    let db = record().await;
    built(&db).await;
    let [last, next] = [SEPTEMBER / DAY + 29, SEPTEMBER / DAY + 30];
    for (relay, day) in [(12, 18_628), (13, last), (14, next)] {
        session(&db, relay, D, SEPTEMBER, "ok").await;
        covered(&db, relay, 202_509, 30, true, D).await;
        run(
            &db,
            &format!("INSERT INTO relay_day (relay, day, ins, n) VALUES ({relay}, {day}, {D}, 1)"),
        )
        .await;
    }
    // 360,000 rows of the days from 1970 to 2024, of nine of the relays that covered the month
    run(
        &db,
        &format!(
            "INSERT INTO relay_day (relay, day, ins, n) \
             SELECT 1 + number % 9, toDate(intDiv(number, 18)), {D} - number % 2, 1 FROM numbers(360000)"
        ),
    )
    .await;
    let spans = "INSERT INTO relay_span SELECT relay, min(toUInt64(toUInt16(day))) * 86400, 0, NULL, NULL \
                 FROM relay_day GROUP BY relay";
    run(&db, spans).await;

    let q = query(&db).await;
    let small = Rest::of(budget(100_000));
    // of the 13 relays the tenth did not cover the month and the relay 14 has events after it alone
    let want = at(D, [Denominator::Of(of_month((11, 13), 0.7, true))]);
    let days = month_kindless(&q, &[202_509], D, small).await;
    assert_eq!(days.unwrap(), want);
    let gone = "ALTER TABLE relay_span DELETE WHERE relay IN (12, 13) SETTINGS mutations_sync = 2";
    run(&db, gone).await;
    let days = month_kindless(&q, &[202_509], D, small).await;
    assert_eq!(days.unwrap(), want);
    run(&db, "TRUNCATE TABLE relay_span").await;
    assert_eq!(kindless(&q, &[202_509], D).await, want);
    let whole = month_kindless(&q, &[202_509], D, small).await;
    too_broad(&whole.unwrap_err());

    // `relay_span` has the cut and lacks no month: a young relay is not looked up, so a far month asked beside costs
    // nothing of its days. After a removal of months a build can lack them, so each young relay is looked up again.
    run(&db, spans).await;
    let days = "INSERT INTO relay_day (relay, day, ins, n) \
                SELECT 14, toDate(20400 + number % 390), 1 + intDiv(number, 390), 1 FROM numbers(390000)";
    run(&db, days).await;
    done(&db, "relay_span", D, "ok").await;
    let reader = db.store_as(&db.reader().await).await;
    let limits = Limits {
        max_rows_to_read: Some(100_000),
        max_time: ANSWER.max_time,
    };
    let two = [(202_509, None), (202_612, None)];
    let far = async || coverage::weighed(Door::limited(&reader, limits), &two, &[202_509], D).await;
    let found = far().await.unwrap();
    let of = found[&two[0]];
    assert_eq!((of.relays_covered, of.relays_collected), (11, 13));
    assert_eq!(of.weighted_share, Some(0.7));
    assert_eq!(found[&two[1]].weighted_share, None);
    let gone = "INSERT INTO prune_log (id, at, what, arg, state, updated) \
                VALUES (1, now64(3), 'months', '[202001]', 'done', now64(3))";
    run(&db, gone).await;
    assert_eq!(far().await.unwrap_err().limit(), Some(Limit::Rows));
    run(&db, "TRUNCATE TABLE prune_log").await;

    // the first event of the relay 15 is older than the month and comes on the next day
    session(&db, 15, D, SEPTEMBER, "ok").await;
    covered(&db, 15, 202_509, 30, true, D).await;
    let later = format!(
        "INSERT INTO relay_day (relay, day, ins, n) VALUES (15, 18628, {}, 1)",
        D + 1
    );
    run(&db, &later).await;
    run(&db, spans).await;
    covered(&db, 15, 202_510, 31, true, D + 1).await;
    for table in ["relay_day", "coverage_month"] {
        done(&db, table, D + 1, "ok").await;
    }
    let earlier = at(D, [Denominator::Of(of_month((11, 14), 0.7, true))]);
    let days = month_kindless(&q, &[202_509], D, small).await;
    assert_eq!(days.unwrap(), earlier);
    let current = at(D + 1, [Denominator::Of(of_month((12, 14), 0.7, true))]);
    let days = month_kindless(&q, &[202_509], D + 1, small).await;
    assert_eq!(days.unwrap(), current);
}
