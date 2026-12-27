//! The audits of the months that history covered on a NIP-77 relay (docs/spec/collect.md#audit): when a month is due, and
//! which part of it a session asks next. A month is due a day or a week after the last session that compared the set of
//! the relay down to the start of it, an audit or a session of history; the one that is due for longest goes first. A pass
//! over a month goes on where its last session stopped, so a set that is too large for one session takes a few.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use bigbrotr_core::Window;

use super::plan::{self, Relay};

const HOUR_S: u64 = 3_600;
const DAY_S: u64 = 24 * HOUR_S;
/// A month that began this long ago or later is audited once a day (start value), as the one that the clock is in; every
/// other one once a week.
const YOUNG_S: u64 = 30 * DAY_S;

/// The longest time between two passes over a month.
pub(crate) const ROUND_S: u64 = 7 * DAY_S;

/// How long after one pass over `month` the next one is due.
fn period(month: Window, now: u64) -> u64 {
    let young = month.t_from.saturating_add(YOUNG_S) > now || month.contains(now);
    if young { DAY_S } else { ROUND_S }
}

/// The audits of one relay.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Audits {
    /// By the start of a month; a month that is not here is due.
    months: BTreeMap<u64, Month>,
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
    /// It covers the written window.
    Covered(Window),
    /// It covers nothing: the month is asked again in an hour.
    Nothing,
    /// The relay refused the window: it is asked again when the next pass is due.
    Refused,
}

impl Audits {
    /// A session of `started` compared the set of the relay down to the start of `month`.
    pub(crate) fn passed(&mut self, month: Window, started: u64, now: u64) {
        let due = started.saturating_add(period(month, now));
        let m = self.months.entry(month.t_from).or_default();
        *m = Month {
            due: due.max(m.due),
            pass: None,
        };
    }

    /// The window of the audit of `relay` that is due at `now`: the newest covered part that its pass has not asked, of the
    /// month that is due for longest, the newest of them first. A pass with no part left ends, and one older than its
    /// period begins again at the top. `is_removed`: no audit of the month of this start, as it would bring back what a
    /// prune took. `history`: history still asks the relay, so it has its turn.
    pub(crate) fn due(
        &mut self,
        relay: &Relay,
        since: u64,
        is_removed: impl Fn(u64) -> bool,
        history: bool,
        now: u64,
    ) -> Option<Window> {
        if history && now <= self.turn {
            return None;
        }
        let top = plan::newest(relay.class, now);
        // Of each covered month its newest part to ask, `None` for none.
        let mut parts: BTreeMap<u64, Option<Window>> = BTreeMap::new();
        for covered in plan::merged(relay.covered.iter().copied()) {
            let mut at = covered.t_from.max(since);
            while at < covered.t_to.min(top) {
                let month = plan::month(at);
                let part = Window {
                    t_from: at,
                    t_to: self
                        .below(month, now)
                        .min(covered.t_to.min(top).min(month.t_to)),
                };
                // They come from the oldest on.
                let newest = parts.entry(month.t_from).or_default();
                if !part.is_empty() {
                    *newest = Some(part);
                }
                if month.t_to <= at {
                    break;
                }
                at = month.t_to;
            }
        }
        // History compares the set itself on its way down a month, so before its bottom an audit would ask each part
        // again as soon as history covered it.
        let is_whole = |start: u64| {
            let bottom = start.max(since);
            !history || relay.covered.iter().any(|w| w.contains(bottom))
        };
        let mut next: Option<((u64, Reverse<u64>), Window)> = None;
        for (start, part) in parts {
            let m = self.months.entry(start).or_default();
            match part {
                None => {
                    if let Some((at, _)) = m.pass.take() {
                        m.due = at.saturating_add(period(plan::month(start), now));
                    }
                }
                Some(part) if m.due <= now && !is_removed(start) && is_whole(start) => {
                    let place = (m.due, Reverse(start));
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
    fn below(&mut self, month: Window, now: u64) -> u64 {
        let Some(m) = self.months.get_mut(&month.t_from) else {
            return u64::MAX;
        };
        m.pass = (m.pass).filter(|(at, _)| at.saturating_add(period(month, now)) > now);
        m.pass.map_or(u64::MAX, |(_, below)| below)
    }

    /// A session of the pass over `month` wrote nothing: the whole pass begins again in an hour.
    pub(crate) fn again(&mut self, month: Window, now: u64) {
        let due = now.saturating_add(HOUR_S);
        self.months.insert(month.t_from, Month { due, pass: None });
    }

    /// The audit of `asked`, a part of one month, that ran from `started` to `now` ended with `end`.
    pub(crate) fn ended(&mut self, asked: Window, (started, now): (u64, u64), end: End) {
        self.turn = now.saturating_add(now.saturating_sub(started).min(HOUR_S));
        let month = plan::month(asked.t_from);
        let every = period(month, now);
        let m = self.months.entry(month.t_from).or_default();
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
            room: true,
            depth_limit: None,
            covered,
            revisited: None,
            broad_filters: false,
            probed_at: None,
            refused: Vec::new(),
            recovered: Vec::new(),
            walks_history: true,
        }
    }

    fn window(t_from: u64, t_to: u64) -> Window {
        Window { t_from, t_to }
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
                    .entry(plan::month(w.t_from).t_from)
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
        for (at, month) in asked.iter().take(2) {
            let whole = plan::month(*at);
            assert!(month.iter().all(|w| *w == whole), "{at}");
        }
        for w in &asked[&MONTHS[2]] {
            assert_eq!(w.t_from, MONTHS[2]);
        }
    }

    // Property: a session of history that covered a month down to its start counts as a pass of it, so the month waits a
    // whole period; a pass goes on below what its last session covered, before any other month, and over a hole of the
    // coverage; a session that covered nothing puts its month off by an hour and lets the others go first; one that the
    // relay refused, by a period; a month that a prune took is not asked, nor one below `since`. Source of truth:
    // docs/spec/collect.md#audit, by hand.
    #[test]
    fn a_pass_and_its_ends() {
        let [october, november, december] = MONTHS;
        let relay = relay(vec![
            window(october, november + 10 * DAY_S),
            window(november + 12 * DAY_S, NOW),
        ]);
        let mut audits = Audits::default();
        audits.passed(plan::month(december), NOW - DAY_S + 100, NOW);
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
        audits.ended(below, (NOW + 90, NOW + 100), End::Nothing);
        assert_eq!(due(&mut audits, NOW + 100), Some(plan::month(october)));
        audits.ended(plan::month(october), (NOW + 100, NOW + 100), End::Refused);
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
        assert_eq!(audits.months[&november].due, NOW + 7 * DAY_S);

        let mut fresh = Audits::default();
        let is_removed = |m: u64| m == november || m == december;
        let of = |a: &mut Audits, since| a.due(&relay, since, is_removed, false, NOW);
        assert_eq!(of(&mut fresh, 0), Some(plan::month(october)));
        assert_eq!(of(&mut fresh, november), None);
        // History has its turn for as long as the audit took.
        fresh.ended(plan::month(october), (NOW, NOW + 500), End::Nothing);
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
