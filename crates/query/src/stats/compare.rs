//! `compare`: the items of a page against those with the same keys in another period (docs/spec/api.md#res-stats, "As a
//! file, and against another period").

use std::collections::BTreeMap;

use bigbrotr_core::doc::{Against, Compare, MonthCoverage, Period, ShownCoverage};

use super::ask::{FIRST_MONTH, first_day, next_month};
use super::headline::{coverage_changed, relative};
use crate::denominator::{month_name, month_of};

/// The first day of the period of an item, and the rest of its key.
pub(super) type Key = (u16, u16);

/// The period that each item of an answer stands against.
#[derive(Clone, Copy)]
pub(super) struct Comparison {
    compare: Compare,
    /// That of the items.
    period: Period,
}

/// The number of an item that stands for its question, and the last insert day in it.
#[derive(Clone, Copy)]
pub(super) struct Value {
    pub(super) of: f64,
    pub(super) as_of: u16,
}

impl Comparison {
    pub(super) fn of(compare: Option<Compare>, period: Period) -> Option<Comparison> {
        compare.map(|compare| Comparison { compare, period })
    }

    /// The keys that those of the page stand against.
    pub(super) fn others(self, page: impl Iterator<Item = Key>) -> Vec<Key> {
        page.filter_map(|(start, of)| Some((other(self.compare, self.period, start)?, of)))
            .collect()
    }

    /// The item `key` against the one of `others`; `covered`: the relays that covered the month of a first day.
    pub(super) fn against<C: Clone>(
        self,
        (key, value): (Key, Value),
        others: &BTreeMap<Key, (Value, C)>,
        covered: impl Fn(u16) -> Option<ShownCoverage>,
    ) -> Against<C> {
        let start = other(self.compare, self.period, key.0);
        let found = start.and_then(|start| Some((start, others.get(&(start, key.1))?)));
        let has_ended = |start: u16, value: Value| self.last_day(start) <= value.as_of;
        let change =
            found.filter(|(start, (then, _))| has_ended(key.0, value) && has_ended(*start, *then));
        let coverage = covered(key.0).zip(start.and_then(&covered));
        Against {
            compared: found.map(|(_, (_, item))| item.clone()),
            change: change.and_then(|(_, (then, _))| relative(then.of, value.of)),
            coverage_changed: start.is_some()
                && coverage.is_none_or(|(a, b)| coverage_changed(&a, &b)),
        }
    }

    /// The last day of the period that begins on `start`.
    fn last_day(self, start: u16) -> u16 {
        match self.period {
            Period::Day => start,
            Period::Week => start.saturating_add(6),
            Period::Month => first_day(next_month(month_of(start))).saturating_sub(1),
        }
    }
}

/// The first day of the period that the one beginning on `start` stands against. `None` before 1970, and for the 29th of
/// February, which the year before does not have. A week stands against the one of 52 weeks before.
pub(super) fn other(compare: Compare, period: Period, start: u16) -> Option<u16> {
    match (compare, period) {
        (Compare::Previous, Period::Day) => start.checked_sub(1),
        (Compare::Previous, Period::Week) => start.checked_sub(7),
        (Compare::Year, Period::Week) => start.checked_sub(364),
        (_, Period::Month) => other_month(compare, month_of(start)).map(first_day),
        (Compare::Year, Period::Day) => {
            let month = month_of(start);
            let before = other_month(compare, month)?;
            let day = first_day(before) + (start - first_day(month));
            (month_of(day) == before).then_some(day)
        }
    }
}

fn other_month(compare: Compare, month: u32) -> Option<u32> {
    let before = match compare {
        Compare::Previous if month % 100 == 1 => month - 89,
        Compare::Previous => month - 1,
        Compare::Year => month - 100,
    };
    (before >= FIRST_MONTH).then_some(before)
}

/// The months that an answer reads, YYYYMM: those of its range and those that they stand against.
pub(super) struct Months {
    range: (u32, u32),
    others: (u32, u32),
}

impl Months {
    pub(super) fn of(range: (u32, u32), compare: Option<Compare>) -> Months {
        let other = |month| {
            compare
                .and_then(|by| other_month(by, month))
                .unwrap_or(month)
        };
        Months {
            range,
            others: (other(range.0), other(range.1)),
        }
    }

    /// The first and the last one.
    pub(super) fn span(&self) -> (u32, u32) {
        (self.others.0, self.range.1)
    }

    pub(super) fn has(&self, month: u32) -> bool {
        [self.range, self.others]
            .iter()
            .any(|(from, to)| (from..=to).contains(&&month))
    }
}

/// The first and the last first day of `keys`.
pub(super) fn ends(keys: &[Key]) -> (u16, u16) {
    let starts = || keys.iter().map(|(start, _)| *start);
    (
        starts().min().unwrap_or(u16::MAX),
        starts().max().unwrap_or(0),
    )
}

/// The condition that `key`, a tuple of SQL whose first value `start` makes of a first day, is one of `keys`.
pub(super) fn is_one_of<T: ToString>(key: &str, keys: &[Key], start: impl Fn(u16) -> T) -> String {
    let keys: Vec<String> = keys
        .iter()
        .map(|(first, of)| format!("({}, {of})", start(*first).to_string()))
        .collect();
    format!(" AND {key} IN ({})", keys.join(", "))
}

/// The relays that covered the month of the first day `start`.
pub(super) fn covered(months: &[MonthCoverage], start: u16) -> Option<ShownCoverage> {
    let name = month_name(month_of(start));
    let month = months.iter().find(|c| c.month == name)?;
    Some(ShownCoverage {
        relays_covered: month.relays_covered,
        relays_collected: month.relays_collected,
        low_coverage: month.low_coverage,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    // Property: a period stands against the one before, or against the same one a year before: the month over a new year,
    // the day by its date, the week by 52 weeks, so that it begins on a Monday too. The 29th of February has no such day in
    // the year before, and the first periods of 1970 have none before them. Source of truth: `date -u -d <day> +%s` /
    // 86400.
    #[test]
    fn the_other_period() {
        use Compare::{Previous, Year};
        for (compare, period, start, want) in [
            // 2026-11-01 and 2026-10-01, 2025-11-01
            (Previous, Period::Month, 20_758, Some(20_727)),
            (Year, Period::Month, 20_758, Some(20_393)),
            // 2026-01-01 and 2025-12-01
            (Previous, Period::Month, 20_454, Some(20_423)),
            // 2026-11-30, a Monday: the day, the week and the year before
            (Previous, Period::Day, 20_787, Some(20_786)),
            (Year, Period::Day, 20_787, Some(20_422)),
            (Previous, Period::Week, 20_787, Some(20_780)),
            (Year, Period::Week, 20_787, Some(20_423)),
            // 2024-02-28, 2024-02-29 and 2024-03-01
            (Year, Period::Day, 19_781, Some(19_416)),
            (Year, Period::Day, 19_782, None),
            (Year, Period::Day, 19_783, Some(19_417)),
            (Previous, Period::Day, 0, None),
            (Previous, Period::Week, 4, None),
            (Previous, Period::Month, 0, None),
            (Year, Period::Month, 334, None),
            (Year, Period::Month, 365, Some(0)),
        ] {
            assert_eq!(other(compare, period, start), want, "{compare:?} {start}");
        }
    }

    // Property: an item has a change only when both periods have ended by the last insert day of their numbers, the other
    // value is there and is not 0; the coverage of the two months is told apart whatever the values are, and months of
    // which none is known are not the same, but where the calendar has no other period. Source of truth:
    // docs/spec/api.md#res-stats, "As a file, and against another period", with its example 0.16 and 0.14.
    #[test]
    fn change_of_two_ended_periods() {
        let c = Comparison::of(Some(Compare::Previous), Period::Month).unwrap();
        let (october, november) = (20_727, 20_758);
        let value = |of, as_of| Value { of, as_of };
        let of = |relays_covered| {
            Some(ShownCoverage {
                relays_covered,
                relays_collected: 100,
                low_coverage: false,
            })
        };
        let against = |now: Value, then: Option<Value>, covered: [Option<ShownCoverage>; 2]| {
            let others = then.map(|then| ((october, 1), (then, "october")));
            let others = others.into_iter().collect();
            c.against(((november, 1), now), &others, |start| {
                covered[usize::from(start == november)]
            })
        };
        // 2026-11-30 is the day 20,787
        let ended = against(
            value(0.14, 20_787),
            Some(value(0.16, 20_787)),
            [of(80), of(85)],
        );
        assert!((ended.change.unwrap() + 0.125).abs() < 1e-12);
        assert_eq!(ended.compared, Some("october"));
        assert!(!ended.coverage_changed, "5 points are no other coverage");
        for (now, then, compared) in [
            (
                value(0.14, 20_786),
                Some(value(0.16, 20_787)),
                Some("october"),
            ),
            (
                value(0.14, 20_787),
                Some(value(0.16, 20_756)),
                Some("october"),
            ),
            (
                value(0.14, 20_787),
                Some(value(0.0, 20_787)),
                Some("october"),
            ),
            (value(0.14, 20_787), None, None),
        ] {
            let not = against(now, then, [of(80), of(86)]);
            assert_eq!((not.change, not.compared), (None, compared));
            assert!(not.coverage_changed, "6 points");
        }
        let one = value(1.0, 20_787);
        assert!(against(one, Some(one), [None, of(80)]).coverage_changed);
        assert!(against(one, Some(one), [of(80), None]).coverage_changed);
        // 2024-02-29 has no other day, so no coverage to stand against
        let year = Comparison::of(Some(Compare::Year), Period::Day).unwrap();
        let none = BTreeMap::<Key, (Value, ())>::new();
        assert!(
            !year
                .against(((19_782, 1), one), &none, |_| of(80))
                .coverage_changed
        );
    }

    // Property: an answer reads the months of its range and those that they stand against, and none between the two.
    // Source of truth: the months by hand.
    #[test]
    fn months_of_both_periods() {
        let months = Months::of((202_611, 202_612), Some(Compare::Year));
        assert_eq!(months.span(), (202_511, 202_612));
        let has = |m| months.has(m);
        assert_eq!(
            [
                202_510, 202_511, 202_512, 202_601, 202_610, 202_611, 202_612, 202_701
            ]
            .map(has),
            [false, true, true, false, false, true, true, false]
        );
        let alone = Months::of((197_001, 202_612), None);
        assert_eq!(alone.span(), (197_001, 202_612));
        // a range that holds no first day of a month
        let none = Months::of((202_612, 202_611), Some(Compare::Previous));
        assert!([202_610, 202_611, 202_612].iter().all(|m| !none.has(*m)));
    }
}
