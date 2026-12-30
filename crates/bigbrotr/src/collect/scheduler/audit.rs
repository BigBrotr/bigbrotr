//! The audits of the months that history covered on a NIP-77 relay (docs/spec/collect.md#audit): when a month is due, and
//! which part of it a session asks next. A month is due a day or a week after the last session that compared the set of
//! the relay down to the start of it, an audit or a session of history; the one that is due for longest goes first. A pass
//! over a month goes on where its last session stopped, so a set that is too large for one session takes a few.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use bigbrotr_core::Window;
use bigbrotr_core::session::Status;
use bigbrotr_core::time::Partition;

use super::plan::{self, Relay};

const HOUR_S: u64 = 3_600;
const DAY_S: u64 = 24 * HOUR_S;
/// A month that began this long ago or later is audited once a day (start value), as the one that the clock is in; every
/// other one once a week.
const YOUNG_S: u64 = 30 * DAY_S;

/// The longest time between two passes over a month.
pub(crate) const ROUND_S: u64 = 7 * DAY_S;

/// How long after one pass over `month` the next one is due.
fn period(month: Partition, now: u64) -> u64 {
    let young = month.start().saturating_add(YOUNG_S) > now || month == Partition::of(now);
    if young { DAY_S } else { ROUND_S }
}

/// The audits of one relay.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Audits {
    /// A month that is not here is due.
    months: BTreeMap<Partition, Month>,
    /// No audit starts up to this second: the history of the relay has its turn, as after a revisit
    /// (docs/spec/collect.md#recent-walk).
    turn: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Month {
    due: u64,
    /// The pass that runs: its start, and the second below which it has asked nothing.
    pass: Option<(u64, u64)>,
}

/// How a session on a part of a month ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum End {
    /// It ended `ok` and covers the written window.
    Covered(Window),
    /// It proves nothing: the month is asked again in an hour.
    Nothing,
    /// The relay refused the window: it is asked again when the next pass is due.
    Refused,
}

impl End {
    /// The end of an audit that ended `status` and covered `written`: one that is not `ok` proves nothing gone, also of
    /// the pieces that it finished.
    pub(crate) fn of(status: Status, written: Window) -> End {
        match status {
            Status::Ok if !written.is_empty() => End::Covered(written),
            Status::RefusedAge | Status::RefusedAuth | Status::RefusedSize => End::Refused,
            _ => End::Nothing,
        }
    }
}

impl Audits {
    /// A session of `started` compared the set of the relay down to the start of `month`.
    pub(crate) fn passed(&mut self, month: Partition, started: u64, now: u64) {
        let due = started.saturating_add(period(month, now));
        let m = self.months.entry(month).or_default();
        *m = Month {
            due: due.max(m.due),
            pass: None,
        };
    }

    /// The window of the audit of `relay` that is due at `now`: the newest covered part that its pass has not asked, of the
    /// month that is due for longest, the newest of them first. A pass with no part left ends, and one older than its
    /// period begins again at the top. `is_removed`: no audit of this month, as it would bring back what a prune
    /// took. `history`: history still asks the relay, so it has its turn.
    pub(crate) fn due(
        &mut self,
        relay: &Relay,
        since: u64,
        is_removed: impl Fn(Partition) -> bool,
        history: bool,
        now: u64,
    ) -> Option<Window> {
        if history && now <= self.turn {
            return None;
        }
        let top = plan::newest(relay.class, now);
        // Of each covered month its newest part to ask, `None` for none.
        let mut parts: BTreeMap<Partition, Option<Window>> = BTreeMap::new();
        for covered in plan::merged(relay.covered.iter().copied()) {
            let covered = Window {
                t_from: covered.t_from.max(since),
                t_to: covered.t_to.min(top),
            };
            for month in covered.months() {
                let (first, last) = month.seconds().into_inner();
                let below = self.below(month, now).min(last.saturating_add(1));
                let part = Window {
                    t_from: covered.t_from.max(first),
                    t_to: covered.t_to.min(below),
                };
                // The covered windows come from the oldest on.
                let newest = parts.entry(month).or_default();
                if !part.is_empty() {
                    *newest = Some(part);
                }
            }
        }
        // History compares the set itself on its way down a month, so before its bottom an audit would ask each part
        // again as soon as history covered it.
        let is_whole = |month: Partition| {
            let bottom = month.start().max(since);
            !history || relay.covered.iter().any(|w| w.contains(bottom))
        };
        let mut next: Option<((u64, Reverse<u64>), Window)> = None;
        for (month, part) in parts {
            let m = self.months.entry(month).or_default();
            match part {
                None => {
                    if let Some((at, _)) = m.pass.take() {
                        m.due = at.saturating_add(period(month, now));
                    }
                }
                Some(part) if m.due <= now && !is_removed(month) && is_whole(month) => {
                    let place = (m.due, Reverse(month.start()));
                    if next.is_none_or(|(first, _)| place < first) {
                        next = Some((place, part));
                    }
                }
                Some(_) => {}
            }
        }
        next.map(|(_, part)| part)
    }

    /// The second below which the pass over `month` has asked nothing.
    fn below(&mut self, month: Partition, now: u64) -> u64 {
        let Some(m) = self.months.get_mut(&month) else {
            return u64::MAX;
        };
        let Some((at, below)) = m.pass else {
            return u64::MAX;
        };
        let end = at.saturating_add(period(month, now));
        if end > now {
            return below;
        }
        // Its next pass is due from then on, so a month that takes longer than its period holds up no other one.
        *m = Month {
            due: end.max(m.due),
            pass: None,
        };
        u64::MAX
    }

    /// An audit of an earlier run that `started` then covered `w`, a part of a month: its pass goes on below. Called for
    /// the oldest first, after `passed`. So a restart counts no part of a month twice in `sessions.compared`.
    pub(crate) fn covered(&mut self, w: Window, started: u64, now: u64) {
        let month = Partition::of(w.t_from);
        let m = self.months.entry(month).or_default();
        if started.saturating_add(period(month, now)) < m.due {
            return;
        }
        // A pass goes down, so a part above the last one is of the next pass.
        let of_pass = m.pass.filter(|(_, below)| w.t_to <= *below);
        m.pass = Some((of_pass.map_or(started, |(at, _)| at), w.t_from));
    }

    /// The audit that covered `w` wrote nothing: its pass goes on from the top of `w`, in an hour.
    pub(crate) fn again(&mut self, w: Window, now: u64) {
        let m = self.months.entry(Partition::of(w.t_from)).or_default();
        *m = Month {
            due: now.saturating_add(HOUR_S),
            pass: Some((m.pass.map_or(now, |(at, _)| at), w.t_to)),
        };
    }

    /// The audit of `asked`, a part of one month, that ran from `started` to `now` ended with `end`.
    pub(crate) fn ended(&mut self, asked: Window, (started, now): (u64, u64), end: End) {
        self.turn = now.saturating_add(now.saturating_sub(started).min(HOUR_S));
        let month = Partition::of(asked.t_from);
        let every = period(month, now);
        let m = self.months.entry(month).or_default();
        match end {
            End::Covered(w) => m.pass = Some((m.pass.map_or(started, |(at, _)| at), w.t_from)),
            End::Nothing => m.due = now.saturating_add(HOUR_S),
            End::Refused => {
                *m = Month {
                    due: now.saturating_add(every),
                    pass: None,
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::{Class, RelayId};

    use super::super::range::Range;
    use super::*;

    /// 2026-12-15 00:00 UTC.
    const NOW: u64 = 1_797_292_800;
    /// The starts of October, November and December 2026.
    const MONTHS: [u64; 3] = [1_790_812_800, 1_793_491_200, 1_796_083_200];

    fn relay(covered: Vec<Window>) -> Relay {
        Relay {
            id: RelayId(1),
            class: Class::Nip77,
            top: covered.last().map(|w| w.t_to),
            served: 0,
            depth_limit: None,
            covered,
            present: Vec::new(),
            revisited: None,
            rest: None,
            denied: None,
            broad_filters: false,
            probed_at: None,
            refused: Vec::new(),
            recovered: Vec::new(),
            range: Range::default(),
            walks_history: true,
            sync: None,
        }
    }

    fn window(t_from: u64, t_to: u64) -> Window {
        Window { t_from, t_to }
    }

    /// The whole month that holds `at`.
    fn month(at: u64) -> Window {
        let (first, last) = Partition::of(at).seconds().into_inner();
        window(first, last + 1)
    }

    /// The windows that `days` of steps of the plan give, one each 30 s, when each session covers what it asked and lasts
    /// a minute, by the start of their month.
    fn asked(audits: &mut Audits, relay: &mut Relay, days: u64) -> BTreeMap<u64, Vec<Window>> {
        let (mut asked, mut free) = (BTreeMap::<u64, Vec<Window>>::new(), 0);
        for now in (NOW..NOW + days * DAY_S).step_by(30) {
            // The revisits cover the newest seconds.
            relay.covered[0].t_to = now - 900;
            if now < free {
                continue;
            }
            if let Some(w) = audits.due(relay, 0, |_| false, false, now) {
                asked
                    .entry(Partition::of(w.t_from).start())
                    .or_default()
                    .push(w);
                free = now + 60;
                audits.ended(w, (now, free), End::Covered(w));
            }
        }
        asked
    }

    // Property (`audit::schedule_by_age`): in 8 days a relay with 3 covered months gets one audit a day of the month that
    // the clock is in and one a week of each older month, each of the whole covered month, and none of a month that
    // history has not covered. Source of truth: docs/spec/collect.md#scheduler, the table of "Revisits and audit", by hand.
    #[test]
    fn schedule_by_age() {
        let mut relay = relay(vec![window(MONTHS[0], NOW)]);
        let asked = asked(&mut Audits::default(), &mut relay, 8);
        let times: Vec<(u64, usize)> = asked.iter().map(|(m, of)| (*m, of.len())).collect();
        assert_eq!(times, [(MONTHS[0], 2), (MONTHS[1], 2), (MONTHS[2], 8)]);
        for (at, of) in asked.iter().take(2) {
            assert!(of.iter().all(|w| *w == month(*at)), "{at}");
        }
        for w in &asked[&MONTHS[2]] {
            assert_eq!(w.t_from, MONTHS[2]);
        }
    }

    // Property: a month whose pass takes longer than its period does not hold up the others: with 10 days of sessions for
    // the month that the clock is in, each older month still gets one pass a week, so two in 15 days.
    // Source of truth: docs/spec/collect.md#audit-schedule ("The month that is due for longest goes first"), by hand.
    #[test]
    fn a_long_pass_stops_no_month() {
        let relay = relay(vec![window(MONTHS[0], NOW)]);
        let mut audits = Audits::default();
        let mut whole = BTreeMap::<u64, u32>::new();
        for now in (NOW..NOW + 15 * DAY_S).step_by(600) {
            let Some(w) = audits.due(&relay, 0, |_| false, false, now) else {
                continue;
            };
            let least = if w.t_from == MONTHS[2] {
                850
            } else {
                month(w.t_from).t_to
            };
            let part = window(w.t_from.max(w.t_to.saturating_sub(least)), w.t_to);
            audits.ended(w, (now, now + 600), End::Covered(part));
            *whole.entry(w.t_from).or_default() += u32::from(part.t_from == w.t_from);
        }
        assert_eq!(
            whole,
            BTreeMap::from([(MONTHS[0], 2), (MONTHS[1], 2), (MONTHS[2], 0)])
        );
    }

    // Property: a pass goes on over a restart below its last part, also over a hole of the coverage, and its time is that of
    // its first part; the parts of a pass that was given up, or that ended before the last whole one, count for nothing.
    // An audit whose rows were not read is asked again from its own top, and what is above it is not. Source of truth:
    // docs/spec/collect.md#audit-schedule, by hand.
    #[test]
    fn a_pass_goes_on_over_a_restart() {
        let november = MONTHS[1];
        let day = |n: u64| november + n * DAY_S;
        let relay = relay(vec![window(november, day(10)), window(day(12), MONTHS[2])]);
        let due = |a: &mut Audits, now| a.due(&relay, 0, |_| false, false, now);
        let mut audits = Audits::default();
        // A pass that was given up, then the one that runs.
        for (w, started) in [
            (window(day(5), day(10)), NOW - 9 * DAY_S),
            (window(day(20), MONTHS[2]), NOW - 500),
            (window(day(12), day(20)), NOW - 300),
            (window(day(4), day(10)), NOW - 100),
        ] {
            audits.covered(w, started, NOW);
        }
        let rest = window(november, day(4));
        assert_eq!(due(&mut audits, NOW), Some(rest));
        // Its rows were not read, before or after the pass was seen to be whole.
        for looked in [false, true] {
            audits.ended(rest, (NOW, NOW + 10), End::Covered(rest));
            if looked {
                assert_eq!(due(&mut audits, NOW + 10), None);
            }
            audits.again(rest, NOW + 10);
            assert_eq!(due(&mut audits, NOW + 10), None);
            assert_eq!(due(&mut audits, NOW + 10 + HOUR_S), Some(rest));
        }
        audits.ended(rest, (NOW + HOUR_S, NOW + HOUR_S), End::Covered(rest));
        assert_eq!(due(&mut audits, NOW + HOUR_S), None);

        let mut audits = Audits::default();
        audits.passed(Partition::of(november), NOW - DAY_S, NOW);
        audits.covered(window(day(20), MONTHS[2]), NOW - 2 * DAY_S, NOW);
        assert_eq!(due(&mut audits, NOW), None);
        let next = NOW + 6 * DAY_S;
        assert_eq!(due(&mut audits, next), Some(window(day(12), MONTHS[2])));
    }

    // Property: a session of history that covered a month down to its start counts as a pass of it, so the month waits a
    // whole period; a pass goes on below what its last session covered, before any other month, and over a hole of the
    // coverage; a session that covered nothing, or that did not end `ok`, puts its month off by an hour and lets the
    // others go first; one that the relay refused, by a period; a month that a prune took is not asked, nor one below
    // `since`. Source of truth: docs/spec/collect.md#audit, by hand.
    #[test]
    fn a_pass_and_its_ends() {
        let [october, november, december] = MONTHS;
        let relay = relay(vec![
            window(october, november + 10 * DAY_S),
            window(november + 12 * DAY_S, NOW),
        ]);
        let mut audits = Audits::default();
        audits.passed(Partition::of(december), NOW - DAY_S + 100, NOW);
        let due = |a: &mut Audits, now| a.due(&relay, 0, |_| false, false, now);
        let top = window(november + 12 * DAY_S, december);
        assert_eq!(due(&mut audits, NOW), Some(top));
        let half = window(november + 20 * DAY_S, december);
        audits.ended(top, (NOW, NOW + 60), End::Covered(half));
        let rest = window(top.t_from, half.t_from);
        assert_eq!(due(&mut audits, NOW + 60), Some(rest));
        audits.ended(rest, (NOW + 60, NOW + 90), End::Covered(rest));
        let below = window(november, november + 10 * DAY_S);
        assert_eq!(due(&mut audits, NOW + 90), Some(below), "below the hole");
        // One that the room for bodies cut covers its newest part and proves nothing gone there.
        let cut = End::of(Status::NoCredit, window(november + DAY_S, below.t_to));
        audits.ended(below, (NOW + 90, NOW + 100), cut);
        assert_eq!(due(&mut audits, NOW + 100), Some(month(october)));
        let refused = End::of(Status::RefusedSize, window(december, december));
        audits.ended(month(october), (NOW + 100, NOW + 100), refused);
        let newest = window(december, NOW + 101 - 600);
        assert_eq!(
            due(&mut audits, NOW + 101).map(|w| w.t_from),
            Some(newest.t_from)
        );
        audits.ended(newest, (NOW + 101, NOW + 102), End::Covered(newest));
        assert_eq!(due(&mut audits, NOW + 102), None);
        assert_eq!(due(&mut audits, NOW + 100 + HOUR_S), Some(below));
        audits.ended(below, (NOW + 5_000, NOW + 5_001), End::Covered(below));
        // The pass counts from its first session.
        assert_eq!(due(&mut audits, NOW + 101 + DAY_S - 1), None);
        assert!(due(&mut audits, NOW + 101 + DAY_S).is_some_and(|w| w.t_from == december));
        assert_eq!(audits.months[&Partition::of(november)].due, NOW + 7 * DAY_S);

        let mut fresh = Audits::default();
        let is_removed = |m: Partition| [november, december].contains(&m.start());
        let of = |a: &mut Audits, since| a.due(&relay, since, is_removed, false, NOW);
        assert_eq!(of(&mut fresh, 0), Some(month(october)));
        assert_eq!(of(&mut fresh, november), None);
        // History has its turn for as long as the audit took.
        fresh.ended(month(october), (NOW, NOW + 500), End::Nothing);
        let at = |a: &mut Audits, now| a.due(&relay, 0, |_| false, true, now).is_some();
        assert!(!at(&mut fresh, NOW + 1_000) && at(&mut fresh, NOW + 1_001));
        // A month that history is still on its way down waits; with no history left it is asked as it is.
        let on_its_way = self::relay(vec![window(december + DAY_S, NOW)]);
        let of = |history| Audits::default().due(&on_its_way, 0, |_| false, history, NOW);
        assert_eq!(of(true), None);
        assert_eq!(of(false).map(|w| w.t_from), Some(december + DAY_S));
        let since = Audits::default().due(&on_its_way, december + DAY_S, |_| false, true, NOW);
        assert_eq!(since.map(|w| w.t_from), Some(december + DAY_S));
    }
}
