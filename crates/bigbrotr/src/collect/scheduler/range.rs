//! How many months the next range of a relay takes (docs/spec/collect.md#ranges): one, then twice as many after each
//! range whose whole answer came in one page or one list, and one again after any other end. A range of several months
//! that does not end `ok` says nothing of the relay: its months are asked again, and an answer for one month counts.
//!
//! In RAM only: after a restart each relay starts with one month.

use std::collections::{BTreeSet, HashMap};

use bigbrotr_core::session::Status;
use bigbrotr_core::time::Partition;
use bigbrotr_core::{RelayId, Window};
use bigbrotr_net::actor::Fit;

/// How far the next range of one relay goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Range {
    months: usize,
    /// Half of the shortest range of several months that the relay refused or left in silence since its last probe: no
    /// range is longer.
    most: usize,
    /// The months in which a spot check of a range of several found a served id: each is asked alone, until it is
    /// covered.
    alone: BTreeSet<Partition>,
}

impl Default for Range {
    fn default() -> Range {
        Range {
            months: 1,
            most: usize::MAX,
            alone: BTreeSet::new(),
        }
    }
}

impl Range {
    /// The next range: the newest months of `gap`. Every bottom but that of `gap` is the start of a month.
    pub(crate) fn of(&self, gap: Window) -> Window {
        let mut t_from = gap.t_to;
        for (n, month) in gap.months().take(self.months).enumerate() {
            let alone = self.alone.contains(&month);
            if n > 0 && alone {
                break;
            }
            t_from = month.start().max(gap.t_from);
            if alone {
                break;
            }
        }
        Window { t_from, ..gap }
    }
}

/// The end of a session of history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct End {
    /// The range that the plan gave.
    pub(crate) range: Window,
    /// What the session asked of it in the end: the newest month, when the answer did not fit in one page or one list.
    pub(crate) asked: Window,
    pub(crate) status: Status,
    pub(crate) fit: Fit,
    /// The part of it that the session covers.
    pub(crate) covered: Window,
    /// The months of the ids that the relay served to the spot check of the session.
    pub(crate) holes: BTreeSet<Partition>,
    /// The connection of the relay ended it: an `interrupted` end without it is of our own store.
    pub(crate) own_close: bool,
}

/// The ranges of the relays that had one.
#[derive(Debug, Default)]
pub(crate) struct Ranges(HashMap<RelayId, Range>);

impl Ranges {
    pub(crate) fn of(&self, relay: RelayId) -> Range {
        self.0.get(&relay).cloned().unwrap_or_default()
    }

    /// Folds the end of a session of `relay` that asked it something.
    pub(crate) fn end(&mut self, relay: RelayId, end: End) {
        let months = end.range.months().count();
        let range = self.0.entry(relay).or_default();
        for month in end.covered.months() {
            range.alone.remove(&month);
        }
        if end.status == Status::Ok && end.fit == Fit::Whole && end.covered == end.range {
            // A shorter gap, as that of a recovery, says nothing of a longer range.
            if months >= range.months {
                range.months = months.saturating_mul(2).min(range.most);
            }
            return;
        }
        range.months = 1;
        let refused = end.asked.spans_months()
            && match end.status {
                // Its answer did not fit, our own side stopped it, or the host waits: no word of the length.
                Status::Ok | Status::Saturated | Status::NoCredit | Status::Refused => false,
                Status::Inconsistent => end.holes.is_empty(),
                Status::Interrupted => end.own_close,
                _ => true,
            };
        if refused || end.fit == Fit::Silent {
            range.most = (months / 2).max(1);
        } else if end.asked.spans_months() {
            range.alone.extend(end.holes);
        }
    }

    /// A probe of `relay` ended: the relay is asked long ranges again.
    pub(crate) fn probed(&mut self, relay: RelayId) {
        if let Some(range) = self.0.get_mut(&relay) {
            range.most = usize::MAX;
        }
    }

    /// Drops the ranges of every relay for which `in_registry` is false.
    pub(crate) fn retain(&mut self, in_registry: impl Fn(RelayId) -> bool) {
        self.0.retain(|&relay, _| in_registry(relay));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const RELAY: RelayId = RelayId(7);

    fn month(value: u32) -> Window {
        let seconds = Partition::new(value).unwrap().seconds();
        Window {
            t_from: *seconds.start(),
            t_to: *seconds.end() + 1,
        }
    }

    /// From the start of the month `from` to the end of the month `to`.
    fn months(from: u32, to: u32) -> Window {
        Window {
            t_from: month(from).t_from,
            t_to: month(to).t_to,
        }
    }

    fn ended(asked: Window, status: Status, whole: bool) -> End {
        let covered = if status == Status::Ok {
            asked
        } else {
            Window::EMPTY
        };
        End {
            range: asked,
            asked,
            status,
            fit: if whole { Fit::Whole } else { Fit::Cut },
            covered,
            holes: BTreeSet::new(),
            own_close: true,
        }
    }

    // range::doubles_and_falls_back. Property: a relay with nothing in 84 months and in the partition before 2020 is
    // done in 7 ranges of 1, 2, 4, 8, 16, 32 and 22 months; an answer that does not fit, a refusal and a silence each
    // give one month next, and after a refusal or a silence no range is longer than half of the failed one until a
    // probe. Source of truth: docs/spec/collect.md#ranges; the months counted by hand.
    #[test]
    fn doubles_and_falls_back() {
        let mut ranges = Ranges::default();
        let mut gap = Window {
            t_from: 0,
            t_to: month(202_612).t_to,
        };
        let mut lengths = Vec::new();
        while !gap.is_empty() {
            let asked = ranges.of(RELAY).of(gap);
            lengths.push(asked.months().count());
            ranges.end(RELAY, ended(asked, Status::Ok, true));
            gap.t_to = asked.t_from;
        }
        assert_eq!(lengths, [1, 2, 4, 8, 16, 32, 22]);

        let gap = months(202_001, 202_612);
        let next = |ranges: &Ranges| ranges.of(RELAY).of(gap).months().count();
        assert_eq!(next(&ranges), 64);
        ranges.end(RELAY, ended(gap, Status::Ok, false));
        assert_eq!(next(&ranges), 1);
        for status in [Status::RefusedAuth, Status::Interrupted, Status::Violation] {
            let mut ranges = Ranges::default();
            ranges.end(RELAY, ended(months(202_605, 202_612), Status::Ok, true));
            assert_eq!(next(&ranges), 16);
            ranges.end(RELAY, ended(months(202_605, 202_612), status, false));
            assert_eq!(next(&ranges), 1);
            for want in [2, 4, 4] {
                let asked = ranges.of(RELAY).of(gap);
                ranges.end(RELAY, ended(asked, Status::Ok, true));
                assert_eq!(next(&ranges), want, "{status:?}");
            }
            ranges.probed(RELAY);
            let asked = ranges.of(RELAY).of(gap);
            ranges.end(RELAY, ended(asked, Status::Ok, true));
            assert_eq!(next(&ranges), 8);
        }
        // So does a silence after which the relay gave its newest month.
        let mut ranges = Ranges::default();
        let mut silent = ended(months(202_605, 202_612), Status::Ok, false);
        (silent.asked, silent.covered) = (month(202_612), month(202_612));
        silent.fit = Fit::Silent;
        ranges.end(RELAY, silent);
        assert_eq!((ranges.of(RELAY).months, ranges.of(RELAY).most), (1, 4));
        // Our own stop and the pause of the host say nothing of the length.
        for status in [Status::NoCredit, Status::Refused] {
            let mut ranges = Ranges::default();
            ranges.end(RELAY, ended(months(202_605, 202_612), status, false));
            assert_eq!(ranges.of(RELAY), Range::default());
        }
        // Nor does a check that our own store refused.
        let mut ranges = Ranges::default();
        let mut unproved = ended(months(202_605, 202_612), Status::Interrupted, true);
        unproved.own_close = false;
        ranges.end(RELAY, unproved);
        assert_eq!(ranges.of(RELAY), Range::default());
    }

    // range::a_month_with_a_hole_goes_alone. Property: the months of the ids that a relay served to the check of a
    // range of several months are each asked alone, and the months above and below them in ranges that leave them out;
    // once one is covered it is a month as any other. Source of truth: docs/spec/collect.md#ranges.
    #[test]
    fn a_month_with_a_hole_goes_alone() {
        let mut ranges = Ranges::default();
        let year = months(202_601, 202_612);
        ranges.end(RELAY, ended(year, Status::Ok, true));
        let mut failed = ended(year, Status::Inconsistent, false);
        failed.holes = [202_603, 202_610]
            .map(|m| Partition::new(m).unwrap())
            .into();
        ranges.end(RELAY, failed);
        let mut gap = year;
        let mut asked = Vec::new();
        while !gap.is_empty() {
            let next = ranges.of(RELAY).of(gap);
            ranges.end(RELAY, ended(next, Status::Ok, true));
            asked.push(next);
            gap.t_to = next.t_from;
        }
        let want = [
            month(202_612),
            month(202_611),
            month(202_610),
            months(202_608, 202_609),
            months(202_604, 202_607),
            month(202_603),
            months(202_601, 202_602),
        ];
        assert_eq!(asked, want);
        assert_eq!(ranges.of(RELAY).alone, BTreeSet::new());
    }

    proptest! {
        // Property: a range is the newest part of its gap, never empty for a gap that is not, at most as many months as
        // the relay may be asked, and it ends at a border of a month or at the bottom of the gap. Source of truth:
        // docs/spec/collect.md#ranges.
        #[test]
        fn a_range_is_the_newest_months_of_its_gap(
            t_from in 0_u64..2_000_000_000, length in 1_u64..900_000_000, n in 1_usize..100,
        ) {
            let gap = Window { t_from, t_to: t_from + length };
            let range = Range { months: n, ..Range::default() };
            let asked = range.of(gap);
            prop_assert!(asked.t_to == gap.t_to && asked.t_from >= gap.t_from && !asked.is_empty());
            let count = asked.months().count();
            prop_assert!(count <= n);
            let border = Partition::of(asked.t_from).start() == asked.t_from;
            prop_assert!(asked.t_from == gap.t_from || (border && count == n));
        }
    }
}
