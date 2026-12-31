//! The monthly transfer as case tables: the daily history quota and the count of the month across days and months
//! (docs/spec/flow.md#transfer).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_store::transfer::{MonthCount, day_quota};

const GB: u64 = 1_000_000_000;

/// The time `h` hours into the UTC day `day` (days since 1970-01-01).
fn at(day: u64, h: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(day * 86_400 + h * 3_600)
}

/// The start of the last part of `day`: its whole quota has come.
fn last_part(day: u64) -> SystemTime {
    at(day, 23) + Duration::from_secs(1_800)
}

/// The cap of which history plans with 310 GB: 99% of it.
const CAP: u64 = 313_131_313_131;

/// 2026-12-01, the first day of a month of 31 days (`date -u -d 2026-12-01 +%s` / 86,400).
const DEC_1: u64 = 20_788;

// Property: the quota of a day is (what history plans with − used) ÷ days left, today included, − the live bytes of the
// last 24 h, the same as (planned − used − expected live) ÷ days left with expected live = live of the last day × days left; 0 when
// live alone takes the rest or the month is over its cap.
// Source of truth: the formula of docs/spec/flow.md#transfer, worked by hand for each row.
#[test]
fn day_quota_cases() {
    // (cap, used, live of the last day, days left, quota; GB)
    let cases = [
        (310, 0, 0, 31, 10),
        (500, 100, 5, 20, 15),
        (500, 100, 20, 20, 0),
        (500, 100, 25, 20, 0),
        (500, 600, 0, 10, 0),
        (500, 490, 4, 1, 6),
        (300, 0, 0, 30, 10),
    ];
    for (cap, used, live, days, want) in cases {
        let q = day_quota(cap * GB, used * GB, live * GB, days);
        assert_eq!(q, want * GB, "{cap} {used} {live} {days}");
        let expected_live = live * days;
        let same = (cap.saturating_sub(used).saturating_sub(expected_live)) * GB / days;
        assert_eq!(q, same, "the two forms: {cap} {used} {live} {days}");
    }
    // No day left is the last day.
    assert_eq!(day_quota(10 * GB, 4 * GB, 0, 0), 6 * GB);
}

// Property: on a new UTC day the day counts start from 0 and the day gets its quota from the bytes used so far and
// the live of the day before; a day with history paused burns nothing, so the days after it get more; a new month
// starts the count from 0; a day with no count before it gives no live of the last day; a clock set back keeps the
// day.
// Source of truth: the formula and "A pause for other reasons does not burn the quota; it is used later" of
// docs/spec/flow.md#transfer; December 2026 has 31 days, January 2027 31.
#[test]
fn month_across_days() {
    let cap = CAP;
    // Dec 1: 10 GB a day for 31 days.
    let d1 = MonthCount::start(at(DEC_1, 0));
    assert_eq!((d1.day, d1.used, d1.quota(cap)), (DEC_1, 0, 10 * GB));
    // History uses the quota, and 1 GB of live arrives: the quota of the day does not move with its own bytes.
    let d1 = d1.add(GB, 10 * GB);
    assert_eq!(d1.quota(cap), 10 * GB);
    assert!(d1.waits(cap, last_part(DEC_1)));
    assert!(!d1.waits(0, last_part(DEC_1)), "a cap of 0 is no limit");
    assert!(
        !d1.waits(620 * GB, last_part(DEC_1)),
        "a cap raised by a restart applies at once"
    );
    assert_eq!(d1.at(at(DEC_1, 23)), d1, "same day");
    // Dec 2: (310 − 11) ÷ 30 − 1 = 8.966 GB.
    let d2 = d1.at(at(DEC_1 + 1, 0));
    assert_eq!(
        (d2.used, d2.live_today, d2.history_today, d2.live_last_day),
        (11 * GB, 0, 0, GB)
    );
    assert_eq!(d2.quota(cap), 299 * GB / 30 - GB);
    assert!(!d2.waits(cap, last_part(DEC_1 + 1)));
    // Dec 2 paused: only live. Dec 3 gets (310 − 12) ÷ 29 − 1 = 9.276 GB, more than Dec 2.
    let d3 = d2.add(GB, 0).at(at(DEC_1 + 2, 1));
    assert_eq!(d3.quota(cap), 298 * GB / 29 - GB);
    assert!(d3.quota(cap) > d2.quota(cap));
    // Collect down on Dec 4: on Dec 5 no live of the last day is known.
    let d5 = d3.add(GB, GB).at(at(DEC_1 + 4, 0));
    assert_eq!((d5.used, d5.live_last_day), (14 * GB, 0));
    assert_eq!(d5.quota(cap), 296 * GB / 27);
    // A clock set back keeps the day and its counts.
    assert_eq!(d5.at(at(DEC_1 + 3, 0)), d5);
    // Jan 1, 2027: a new month, the live of Dec 31 is the live of the last day.
    let dec31 = MonthCount {
        day: DEC_1 + 30,
        used: 300 * GB,
        live_today: 2 * GB,
        census: 100 * GB,
        ..MonthCount::default()
    };
    let jan1 = dec31.at(at(DEC_1 + 31, 0));
    assert_eq!(
        (jan1.day, jan1.used, jan1.live_last_day, jan1.quota(cap)),
        (DEC_1 + 31, 0, 2 * GB, 310 * GB / 31 - 2 * GB)
    );
    // The census says its December until it receives something in January.
    let census = |day, used| MonthCount {
        day,
        used,
        ..MonthCount::default()
    };
    let jan1 = jan1.with_census(census(DEC_1 + 30, 100 * GB));
    assert_eq!(jan1.used, 0);
    assert_eq!(jan1.with_census(census(DEC_1 + 31, GB)).used, GB);
}

// Property: the next day with a quota is tomorrow when tomorrow has one, by the same formula as tomorrow itself; else the
// 1st of the next month, when that day has one; else none. The live of the day in progress counts as the larger of its
// bytes so far and those of the day before. Source of truth: the formula of docs/spec/flow.md#transfer, by hand for a plan
// of 310 GB, 10 GB a day of December 2026 and January 2027; February 2027 has 28 days.
#[test]
fn next_quota_cases() {
    let cap = CAP;
    // (day of December, used, live today, history today, live of the last day; GB) and the next day from December 1.
    for (day, [used, live, history, last], want) in [
        (0, [11, 1, 10, 0], Some(1)),
        (9, [100, 1, 10, 1], Some(10)),
        // The cap is reached, by a byte or by far, also on the last day.
        (9, [310, 1, 10, 1], Some(31)),
        (9, [400, 1, 10, 1], Some(31)),
        (30, [400, 1, 10, 1], Some(31)),
        (30, [200, 1, 10, 1], Some(31)),
        // 1 GB a day left for 21 days, and live takes 2: so far today, or yesterday.
        (9, [288, 2, 0, 0], Some(31)),
        (9, [288, 0, 0, 2], Some(31)),
        // Live takes as much as a day of January has.
        (9, [400, 10, 0, 0], None),
        (9, [400, 0, 0, 10], None),
        (30, [10, 10, 0, 0], None),
    ] {
        let count = MonthCount {
            day: DEC_1 + day,
            used: used * GB,
            live_today: live * GB,
            history_today: history * GB,
            live_last_day: last * GB,
            census: 0,
        };
        let next = count.next_quota(cap);
        assert_eq!(next, want.map(|day| DEC_1 + day), "{day}: {count:?}");
        if next == Some(DEC_1 + day + 1) && live >= last {
            assert!(count.at(at(DEC_1 + day + 1, 0)).quota(cap) > 0, "{count:?}");
        }
    }
    assert_eq!(MonthCount::start(at(DEC_1, 0)).next_quota(0), None);
}

// Property: what a day has is the rest of 99.9% of the cap over the rest of the month, to the second; it is 0 when that is
// used, and then only: at the last second of the month the whole rest is there. It starts again with the month. Source of
// truth: docs/spec/flow.md#live-cap, by hand for a cap of 1,000 GB and a month of 31 days.
#[test]
fn day_part_cases() {
    let cap = 1_000 * GB;
    let count = |used| MonthCount::start(at(DEC_1, 0)).add(used, 0);
    assert_eq!(count(0).day_part(cap, at(DEC_1, 0)), 999 * GB / 31);
    assert_eq!(count(0).day_part(cap, at(DEC_1, 12)), 999 * GB * 2 / 61);
    let last = at(DEC_1 + 30, 23) + Duration::from_secs(3_599);
    assert_eq!(count(998 * GB).day_part(cap, last), 86_400 * GB);
    for (used, is_used) in [(999 * GB - 1, false), (999 * GB, true), (2_000 * GB, true)] {
        assert_eq!(count(used).is_used(cap), is_used);
        assert_eq!(count(used).day_part(cap, last) == 0, is_used);
    }
    let january = count(2_000 * GB).at(at(DEC_1 + 31, 0));
    assert_eq!(january.day_part(cap, at(DEC_1 + 31, 0)), 999 * GB / 31);
    assert_eq!(count(0).day_part(u64::MAX, last), u64::MAX);
}

// Property: the quota of a day comes in 48 parts, one at the start of each half hour: a backlog that takes all it can has
// used at each second what has come and no more, what it leaves of a part stays for the rest of the day, and the last part
// makes the quota of the day. History that waits goes on at the next part that gives it something, else on the next day
// with a quota. Source of truth: docs/spec/flow.md#transfer, by hand for 10 GB a day. Restricted: a cap of 0 is no limit, a
// day with no quota, and history that took more than a part.
#[test]
fn a_day_comes_by_the_half_hour() {
    let day = |history_mb: u64| MonthCount::start(at(DEC_1, 0)).add(0, history_mb * GB / 1_000);
    let s = |of_day: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(DEC_1 * 86_400 + of_day);
    assert_eq!(day(0).quota(CAP), 10 * GB);
    for (of_day, parts) in [(0, 1), (1_799, 1), (1_800, 2), (43_200, 25), (86_399, 48)] {
        assert_eq!(
            day(0).come(CAP, s(of_day)),
            10 * GB * parts / 48,
            "{of_day}"
        );
        assert_eq!(day(9_000).come(CAP, s(of_day)), 10 * GB * parts / 48);
    }
    // 208.3 MB a part.
    assert!(!day(208).waits(CAP, s(0)) && day(209).waits(CAP, s(1_799)));
    assert!(!day(209).waits(CAP, s(1_800)) && !day(5_000).waits(CAP, s(43_200)));
    assert!(day(10_000).waits(CAP, s(86_399)) && !day(10_000).waits(0, s(0)));
    let goes_on = |history_mb, of_day| {
        let at = day(history_mb).goes_on(CAP, s(of_day)).unwrap();
        at - DEC_1 * 86_400
    };
    assert_eq!(goes_on(209, 10), 1_800);
    // Five parts are 1,042 MB: the sixth gives something again.
    assert_eq!(goes_on(1_042, 10), 5 * 1_800);
    assert_eq!(goes_on(10_000, 10), 86_400);
    // A wait for a part of this day is no stop, also for the sixth one, and neither is one for the first of the next day.
    let stops = |history_mb, of_day| day(history_mb).stops(CAP, s(of_day));
    assert!(!stops(208, 10) && !stops(209, 10) && !stops(1_042, 10));
    assert!(stops(10_000, 84_599) && !stops(10_000, 84_600));
    assert_eq!(goes_on(10_000, 84_600), 86_400);
    assert!(!day(10_000).stops(0, s(0)), "a cap of 0 is no limit");
    // The month has used its cap: the next one.
    let used = MonthCount::start(at(DEC_1, 0)).add(CAP, 0);
    assert!(used.waits(CAP, s(0)) && used.stops(CAP, s(86_399)));
    assert_eq!(
        used.goes_on(CAP, s(0)),
        None,
        "live alone takes what a day gives"
    );
    let live = MonthCount {
        live_today: 0,
        ..used
    };
    // It is stopped on every day until the 1st, and only the last half hour before it is a wait of minutes.
    for day in DEC_1..DEC_1 + 31 {
        let count = live.at(at(day, 0));
        for time in [at(day, 0), at(day, 23), last_part(day)] {
            assert_eq!(count.goes_on(CAP, time), Some((DEC_1 + 31) * 86_400));
            assert_eq!(count.stops(CAP, time), time != last_part(DEC_1 + 30));
        }
    }
}

// Property: history waits when the month has used its cap, also with a quota of the day left: a first day that is the last
// one of a month, when live and history share all of it. Below the cap the quota is what the month has left at most.
// Source of truth: docs/spec/flow.md#live-cap ("At the end"), by hand for a cap of 1,000 GB.
#[test]
fn a_used_cap_stops_history() {
    let cap = 1_000 * GB;
    let last = |live, history| MonthCount::start(at(DEC_1 + 30, 0)).add(live * GB, history * GB);
    assert_eq!(last(0, 0).quota(cap), 990 * GB);
    assert_eq!(last(400, 500).quota(cap), 599 * GB);
    let waits = |history| last(400, history).waits(cap, last_part(DEC_1 + 30));
    assert!(!waits(598));
    assert!(waits(599) && last(400, 599).is_used(cap));
}
