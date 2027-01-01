use proptest::prelude::*;

use super::*;

const GB: u64 = 1_000_000_000;
const NOW: i64 = 1_800_000_000_000;

fn day(text: &str) -> Date {
    Date::parse_day(text).unwrap()
}

fn month(value: u32) -> Partition {
    Partition::new(value).unwrap()
}

// Property: a time counts back from today, and from the end of the record when that is earlier: a clock that is ahead takes
// nothing, and a record that stands still keeps what it has. Source of truth: the calendar, by hand.
#[test]
fn a_time_counts_from_the_end_of_the_record() {
    for (today, reached, from) in [
        ("2027-01-15", Some(202_701), "2027-01-15"),
        ("2027-01-15", Some(202_603), "2026-03-31"),
        ("2032-01-15", Some(202_701), "2027-01-31"),
        // an author made up a date, and the clock is behind
        ("2027-01-15", Some(203_001), "2027-01-15"),
        ("2020-01-15", Some(202_701), "2020-01-15"),
        ("2027-01-15", None, "2027-01-15"),
    ] {
        let got = counts_from(day(today), reached.map(month));
        assert_eq!(got, day(from), "{today}, {reached:?}");
    }
}

// Property: at the yes to a size the oldest months go until the rest fits, and no more; none goes that may not. Source of
// truth: the table.
#[test]
fn what_goes_at_the_yes() {
    let old = [(0, 2), (202_401, 30), (202_402, 40)].map(|(m, gb)| (month(m), gb * GB));
    for (used, to) in [
        (500, None),
        (501, Some(0)),
        (502, Some(0)),
        (503, Some(202_401)),
        (532, Some(202_401)),
        (900, Some(202_402)),
    ] {
        assert_eq!(to_fit(500 * GB, used * GB, &old), to.map(month), "{used}");
    }
    assert_eq!(to_fit(500 * GB, 900 * GB, &[]), None);
}

// Property: the three newest months of the calendar and the three newest that the record reached never go for its size, and
// with none that it reached none goes. Source of truth: the table.
#[test]
fn the_newest_never_go() {
    let held = [0, 202_411, 202_412, 202_501, 202_502, 202_503, 203_001].map(|m| (month(m), GB));
    for (reached, today, go) in [
        (&[202_503, 202_502, 202_501][..], "2025-03-09", 3),
        // a new month began, and nothing of it came in yet
        (&[202_503, 202_502, 202_501], "2025-04-01", 3),
        // the record stands still for years, or the clock is ahead
        (&[202_503, 202_502, 202_501], "2031-04-01", 3),
        // the clock is behind
        (&[202_503, 202_502, 202_501], "2025-01-09", 1),
        (&[202_503], "2025-03-09", 3),
        (&[], "2025-03-09", 0),
    ] {
        let reached: Vec<_> = reached.iter().map(|&m| month(m)).collect();
        let got = may_go(&held, &reached, day(today));
        assert_eq!(got, &held[..go], "{reached:?} on {today}");
    }
}

// Property: what goes for the size was said a day before, is no more than was said and than is needed, and is said again
// when the worker was away or the clock was wrong. Source of truth: the table, in hours from the first look.
#[test]
fn what_goes_for_the_size() {
    let small = [202_401, 202_402, 202_403].map(|m| (month(m), GB));
    let large = [202_404, 202_405].map(|m| (month(m), 30 * GB));
    let old = [&small[..], &large].concat();
    let said = |to, hour: i64| Said {
        to: month(to),
        at_ms: NOW + hour * 3_600_000,
    };
    let later = |to, hour| Falls::Later(said(to, hour));
    for (case, used, old, before, falls) in [
        ("it fits", 500, &old[..], None, Falls::Nothing),
        (
            "it fits again, after it was said",
            500,
            &old,
            Some(said(202_403, -30)),
            Falls::Nothing,
        ),
        (
            "the small ones together",
            540,
            &old,
            None,
            later(202_403, 0),
        ),
        ("no more than is needed", 502, &old, None, later(202_402, 0)),
        ("one large one", 540, &old[3..], None, later(202_404, 0)),
        (
            "not yet",
            540,
            &old,
            Some(said(202_403, -23)),
            later(202_403, -23),
        ),
        (
            "now",
            540,
            &old,
            Some(said(202_403, -24)),
            Falls::Now(month(202_403)),
        ),
        (
            "less than was said",
            502,
            &old,
            Some(said(202_403, -24)),
            Falls::Now(month(202_402)),
        ),
        (
            "more than was said",
            540,
            &old,
            Some(said(202_401, -24)),
            Falls::Now(month(202_401)),
        ),
        (
            "said of months that are gone",
            540,
            &old[3..],
            Some(said(202_403, -24)),
            later(202_404, 0),
        ),
        (
            "said long ago",
            540,
            &old,
            Some(said(202_403, -169)),
            later(202_403, 0),
        ),
        (
            "said by a clock that was ahead",
            540,
            &old,
            Some(said(202_403, 1)),
            later(202_403, 0),
        ),
        (
            "only the newest are left",
            540,
            &[],
            None,
            Falls::Stays(40 * GB),
        ),
    ] {
        let got = by_size(500 * GB, used * GB, old, before, NOW);
        assert_eq!(got, falls, "{case}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(20_000))]

    // Property: day by day a record comes down to its size and no further than one month below it, and a day never takes two
    // large months. Source of truth: the sum of the bytes that are left.
    #[test]
    fn a_record_comes_down_to_its_size(
        bytes in prop::collection::vec(1_u64..60, 1..40),
        size in 1_u64..800,
    ) {
        let (size, mut now, mut said) = (size * GB, NOW, None);
        let mut left: Vec<_> = Partition::all().skip(1).zip(bytes.iter().map(|b| b * GB)).collect();
        for _ in 0..200 {
            let used: u64 = left.iter().map(|m| m.1).sum();
            match by_size(size, used, &left, said, now) {
                Falls::Nothing => break,
                Falls::Stays(above) => {
                    prop_assert!(left.is_empty());
                    prop_assert_eq!(above, used - size);
                    break;
                }
                Falls::Later(new) => {
                    prop_assert!(used > size);
                    said = Some(new);
                }
                Falls::Now(to) => {
                    prop_assert!(said.is_some_and(|s| now - s.at_ms >= DAY_MS));
                    let gone: Vec<u64> =
                        left.iter().filter(|m| m.0.start() <= to.start()).map(|m| m.1).collect();
                    let all: u64 = gone.iter().sum();
                    prop_assert!(gone.len() == 1 || all <= size / A_DAY);
                    prop_assert!(used - all + gone.last().unwrap() > size);
                    left.retain(|m| m.0.start() > to.start());
                }
            }
            now += 6 * 3_600_000;
        }
        prop_assert!(left.iter().map(|m| m.1).sum::<u64>() <= size);
    }
}
