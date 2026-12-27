//! When collect chooses which relays are live under `transfer_per_month` (docs/spec/flow.md#live-cap): at its start and
//! once a UTC day; and at once when live takes more than the day has, or when the cap is used. Pure: the history runner
//! gives it the count of the month, the clock and what each relay costs, and closes and opens the live sockets.

use std::collections::BTreeSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::RelayId;
use bigbrotr_store::transfer::MonthCount;

use crate::config::live_cap::{Priced, live, out_of_live};

/// The time over which the live bytes are measured, and the time after a choice before the measure starts: a relay that
/// opens again asks its gap first (start value).
const PACE: Duration = Duration::from_secs(3_600);
const DAY_S: u64 = 86_400;

/// The live bytes of its UTC day at a time.
#[derive(Clone, Copy, Debug)]
struct Mark {
    at: SystemTime,
    live: u64,
}

impl Mark {
    /// The live bytes of a day at the mean since this mark, with `live` bytes of the same UTC day at `at`; `None`: the
    /// mark is too young.
    fn pace(&self, at: SystemTime, live: u64) -> Option<u64> {
        let s = at.duration_since(self.at).ok().filter(|d| *d >= PACE)?;
        let gained = u128::from(live.saturating_sub(self.live));
        let day = gained * u128::from(DAY_S) / u128::from(s.as_secs().max(1));
        Some(u64::try_from(day).unwrap_or(u64::MAX))
    }
}

/// The choice that holds.
#[derive(Debug)]
pub(super) struct Choice {
    /// The relays out of live; before the first choice of this run those of the last run.
    out: BTreeSet<RelayId>,
    /// The relays that it chose from.
    of: BTreeSet<RelayId>,
    at: SystemTime,
    /// The UTC day that it holds for; `None`: this run has not chosen yet.
    day: Option<u64>,
    /// The first measure of live after it, and the last.
    first: Option<Mark>,
    last: Option<Mark>,
}

impl Choice {
    /// `out`: the relays that the last run left out of live.
    pub(super) fn new(out: BTreeSet<RelayId>) -> Choice {
        Choice {
            out,
            of: BTreeSet::new(),
            at: UNIX_EPOCH,
            day: None,
            first: None,
            last: None,
        }
    }

    /// Whether to choose again now, with `left` bytes of the cap for a day; and the measured live bytes of a day, when
    /// they are known.
    pub(super) fn due(
        &mut self,
        count: &MonthCount,
        left: u64,
        now: SystemTime,
    ) -> Option<Option<u64>> {
        let Some(day) = self.day else {
            return Some(None);
        };
        if count.day != day {
            let end = UNIX_EPOCH + Duration::from_secs((day + 1) * DAY_S);
            let of_day = self.first.filter(|_| count.day == day + 1);
            return Some(of_day.and_then(|m| m.pace(end, count.live_last_day)));
        }
        if left == 0 {
            return (self.out.len() < self.of.len()).then_some(None);
        }
        let mark = Mark {
            at: now,
            live: count.live_today,
        };
        let Some(last) = self.last else {
            if now >= self.at + PACE {
                (self.first, self.last) = (Some(mark), Some(mark));
            }
            return None;
        };
        let pace = last.pace(now, count.live_today)?;
        self.last = Some(mark);
        (pace > left).then_some(Some(pace))
    }

    /// The choice from `relays` for the UTC day `day`. When live was measured above what the live ones of them count for
    /// together (`pace`), each counts for more in the same measure.
    pub(super) fn choose(
        &mut self,
        mut relays: Vec<Priced>,
        (left, pace): (u64, Option<u64>),
        day: u64,
        now: SystemTime,
    ) {
        let counted = live(relays.iter().filter(|r| !self.is_out(r.relay)));
        if let Some(pace) = pace.filter(|p| *p > counted && counted > 0) {
            for r in &mut relays {
                let more = u128::from(r.day) * u128::from(pace) / u128::from(counted);
                r.day = u64::try_from(more).unwrap_or(u64::MAX);
            }
        }
        *self = Choice {
            out: out_of_live(&relays, left, &self.out),
            of: relays.iter().map(|r| r.relay).collect(),
            at: now,
            day: Some(day),
            first: None,
            last: None,
        };
    }

    /// Whether `relay` is out of live. One that came after the choice is, while any is: the bytes of the day are given.
    pub(super) fn is_out(&self, relay: RelayId) -> bool {
        let is_new = self.day.is_some() && !self.of.contains(&relay);
        self.out.contains(&relay) || (is_new && !self.out.is_empty())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::collections::BTreeMap;

    use bigbrotr_core::Class;

    use super::*;

    /// 2026-11-01, 00:00 UTC: a month of 30 days, then one of 31.
    const NOVEMBER: u64 = 20_758;
    const STEP_S: u64 = 30;

    /// A network whose relays send `true_day` bytes a day each, though the seed list says `said_day`, for `days` days
    /// under `cap`; collect starts again at the seconds of `restarts`. History takes what the quota of each day leaves.
    struct Net {
        relays: u32,
        said_day: u64,
        true_day: fn(u32, u64) -> u64,
        cap: u64,
        days: u64,
        restarts: Vec<u64>,
    }

    /// The bytes of each month, and the seconds at which the relays out of live changed, each with their number.
    fn run(net: &Net) -> (Vec<u64>, Vec<(u64, usize)>) {
        let from = UNIX_EPOCH + Duration::from_secs(NOVEMBER * DAY_S);
        let mut count = MonthCount::start(from);
        let mut choice = Choice::new(BTreeSet::new());
        let (mut months, mut changes) = (vec![0], Vec::new());
        let mut measured = BTreeMap::new();
        for s in (0..net.days * DAY_S).step_by(usize::try_from(STEP_S).unwrap()) {
            let now = from + Duration::from_secs(s);
            if net.restarts.contains(&s) {
                choice = Choice::new(choice.out);
            }
            let next = count.at(now);
            if next.used < count.used {
                months.push(0);
            }
            count = next;
            let left = count.day_part(net.cap, now);
            let of = |r: u32| (net.true_day)(r, s / DAY_S);
            if let Some(pace) = choice.due(&count, left, now) {
                let was = choice.out.clone();
                let priced = (1..=net.relays).map(|r| Priced {
                    relay: RelayId(r),
                    day: *measured.get(&r).unwrap_or(&net.said_day),
                    class: Some(Class::Nip77),
                    alone: f64::from(r) / 1_000.0,
                    seed: None,
                });
                choice.choose(priced.collect(), (left, pace), count.day, now);
                if was != choice.out {
                    changes.push((s, choice.out.len()));
                }
            }
            let is_live = |r: &u32| !choice.is_out(RelayId(*r));
            // A live session closes each day, and says what it took.
            if s % DAY_S == DAY_S / 2 {
                measured.extend((1..=net.relays).filter(is_live).map(|r| (r, of(r))));
            }
            let live: u64 = (1..=net.relays).filter(is_live).map(of).sum();
            let live = live * STEP_S / DAY_S;
            let wants = if count.spent(net.cap) { 0 } else { live / 2 };
            count = count.add(live, wants);
            *months.last_mut().unwrap() = count.used;
        }
        (months, changes)
    }

    // Property: whatever the relays send, the bytes of each month stay under the cap, live stays on part of the relays to
    // its end, and the relays out of live change at most once a day but on the first two. The seed list says a tenth of
    // what they send, or ten times it; they send three times as much from the tenth day on; collect starts again five
    // times. Source of truth: the sums of the bytes here, against the cap.
    #[test]
    fn the_cap_holds_for_a_month() {
        const GB: u64 = 1_000_000_000;
        for (name, said_day, true_day) in [
            ("as said", GB, (|_, _| GB) as fn(u32, u64) -> u64),
            ("ten times less", 10 * GB, |_, _| GB),
            ("ten times more", GB / 10, |_, _| GB),
            ("more from the tenth day", GB, |_, day| {
                if day < 10 { GB } else { 3 * GB }
            }),
        ] {
            for restarts in [vec![], vec![40_020, 86_400, 200_010, 300_000, 900_000]] {
                let net = Net {
                    relays: 100,
                    said_day,
                    true_day,
                    cap: 1_000 * GB,
                    days: 61,
                    restarts: restarts.clone(),
                };
                let (months, changes) = run(&net);
                let said = format!("{name}, {restarts:?}: {months:?} {changes:?}");
                assert_eq!(months.len(), 2, "{said}");
                assert!(months.iter().all(|m| *m <= net.cap), "{said}");
                // The cap is used, not feared: live and the history beside it take most of it.
                assert!(months.iter().all(|m| *m >= net.cap / 10 * 8), "{said}");
                assert!(changes.iter().all(|(_, out)| *out < 100), "{said}");
                let mut days: Vec<u64> = changes.iter().map(|(s, _)| s / DAY_S).collect();
                days.retain(|d| *d > 1 && !restarts.iter().any(|r| r / DAY_S == *d));
                let all = days.len();
                days.dedup();
                assert_eq!(days.len(), all, "{said}");
                assert!(changes.len() <= 12, "{said}");
            }
        }
    }

    // Property: a cap that is used takes every relay out of live at the next look, a relay that comes then too, and the
    // first look of the next month brings them back. Source of truth: docs/spec/flow.md#live-cap.
    #[test]
    fn a_used_cap_waits_for_the_month() {
        let at = |s: u64| UNIX_EPOCH + Duration::from_secs(NOVEMBER * DAY_S + s);
        let priced = || {
            vec![Priced {
                relay: RelayId(1),
                day: 1_000,
                class: None,
                alone: 0.0,
                seed: None,
            }]
        };
        let mut choice = Choice::new(BTreeSet::new());
        let cap = 1_000_000;
        let mut count = MonthCount::start(at(0));
        let look = |choice: &mut Choice, count: &MonthCount, now| {
            let left = count.day_part(cap, now);
            let due = choice.due(count, left, now);
            if let Some(pace) = due {
                choice.choose(priced(), (left, pace), count.day, now);
            }
            due.is_some()
        };
        assert!(look(&mut choice, &count, at(0)));
        assert!(!choice.is_out(RelayId(1)) && !choice.is_out(RelayId(2)));
        count = count.add(cap, 0);
        assert!(look(&mut choice, &count, at(30)));
        assert!(choice.is_out(RelayId(1)) && choice.is_out(RelayId(2)));
        assert!(!look(&mut choice, &count, at(60)));
        let december = at(30 * DAY_S);
        assert!(look(&mut choice, &count.at(december), december));
        assert!(!choice.is_out(RelayId(1)) && !choice.is_out(RelayId(2)));
    }
}
