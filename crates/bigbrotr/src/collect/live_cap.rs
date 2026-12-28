//! When collect chooses which relays are live under `transfer_per_month` (docs/spec/flow.md#live-cap): at its start and
//! once a UTC day; and at once when live takes more than the day has, or when the cap is used. Pure: the history runner
//! gives it the count of the month, the clock and what each relay costs, and closes and opens the live sockets.

use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::RelayId;
use bigbrotr_store::transfer::MonthCount;

use crate::config::live_cap::{Priced, live, out_of_live};

/// The time over which the live bytes are measured, and the time after a choice before the measure starts: a relay that
/// opens again asks its gap first (start value).
const PACE: Duration = Duration::from_secs(3_600);
const DAY_S: u64 = 86_400;
/// So long a relay out of live keeps the number that a measure of live gave it; and after so long with no relay live, one
/// is live again to be measured (start value).
const OLD_DAYS: u64 = 7;

/// What each relay sends live in a day, and whether it was measured. `said`: the word of the seed list for each. A relay
/// that is not in `measured` sends its word in the proportion of what the measured ones send to their words, so a list
/// that is old or wrong for this installation is right after the first measures.
pub(super) fn day_bytes(
    said: &[(RelayId, u64)],
    measured: &HashMap<RelayId, u64>,
) -> HashMap<RelayId, (u64, bool)> {
    let known = said
        .iter()
        .filter_map(|(r, day)| Some((*measured.get(r)?, *day)));
    let (sent, word) = known.fold((0_u128, 0_u128), |(sent, word), (m, day)| {
        (sent + u128::from(m), word + u128::from(day))
    });
    let of_word = |day: u64| match (sent, word) {
        (0, _) | (_, 0) => day,
        _ => u64::try_from(u128::from(day).saturating_mul(sent) / word).unwrap_or(u64::MAX),
    };
    let day = |r: &RelayId, day: u64| match measured.get(r) {
        Some(m) => (*m, true),
        None => (of_word(day), false),
    };
    said.iter().map(|(r, d)| (*r, day(r, *d))).collect()
}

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
    /// What relays out of live count for by a measure of live above the sum, each with the UTC day of it: their own
    /// sessions, which ended before it, cannot show it.
    kept: HashMap<RelayId, (u64, u64)>,
    /// The UTC day of the last choice before which a relay was live, or of the first one of this run.
    live_on: Option<u64>,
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
            kept: HashMap::new(),
            live_on: None,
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
        // A clock that went back: the hours start again.
        if now < self.last.map_or(self.at, |m| m.at) {
            (self.at, self.first, self.last) = (now, None, None);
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

    /// Whether one of `relays` came after a choice that took none out: no sum holds its bytes yet. So it is at the first
    /// start of an installation, whose relays come one by one.
    pub(super) fn is_short(&self, mut relays: impl Iterator<Item = RelayId>) -> bool {
        self.day.is_some() && self.out.is_empty() && relays.any(|r| !self.of.contains(&r))
    }

    /// The choice from `relays` for the UTC day `day`. When live was measured above what the live ones of them count for
    /// together (`pace`), each counts for more in the same measure, and those out of live keep that for `OLD_DAYS`. A
    /// second choice of one day follows a measure that was too high, so it takes no relay in to be measured: only the
    /// first one of a day does. With no relay live for `OLD_DAYS` it takes in one that was measured before too.
    pub(super) fn choose(
        &mut self,
        mut relays: Vec<Priced>,
        (left, pace): (u64, Option<u64>),
        day: u64,
        now: SystemTime,
    ) {
        let counted = live(relays.iter().filter(|r| !self.is_out(r.relay)));
        let above = pace.filter(|p| *p > counted && counted > 0);
        self.kept.retain(|_, (_, since)| day < *since + OLD_DAYS);
        let live_on = match self.live_on {
            Some(last) if relays.iter().all(|r| self.is_out(r.relay)) => last,
            _ => day,
        };
        let is_same = self.day == Some(day);
        let is_second = is_same && pace.is_some();
        for r in &mut relays {
            if let Some(pace) = above {
                let more = u128::from(r.day) * u128::from(pace) / u128::from(counted);
                r.day = u64::try_from(more).unwrap_or(u64::MAX);
            }
            match self.kept.get(&r.relay) {
                Some((bytes, _)) if *bytes >= r.day => r.day = *bytes,
                _ if above.is_some() => _ = self.kept.insert(r.relay, (r.day, day)),
                _ => {}
            }
            r.is_measured = is_second || (r.is_measured && day < live_on + OLD_DAYS);
        }
        let out = out_of_live(&relays, left, &self.out);
        let mut kept = std::mem::take(&mut self.kept);
        kept.retain(|relay, _| out.contains(relay));
        // Relays that came and changed nothing do not put the measure of the day off.
        let (at, first, last) = match is_same && !is_second && out.is_empty() {
            true => (self.at, self.first, self.last),
            false => (now, None, None),
        };
        *self = Choice {
            out,
            of: relays.iter().map(|r| r.relay).collect(),
            at,
            day: Some(day),
            first,
            last,
            kept,
            live_on: Some(live_on),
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

    /// The bytes that a relay sends live on a day of the run.
    type TrueDay = fn(u32, u64) -> u64;

    /// A network whose relays send `true_day` bytes a day each, though the seed list says `said_day`, for `days` days
    /// under `cap`; collect starts again at the seconds of `restarts`. History takes what the quota gives it.
    struct Net {
        relays: u32,
        said_day: u64,
        true_day: TrueDay,
        cap: u64,
        days: u64,
        restarts: Vec<u64>,
    }

    /// The live sessions of a run: a relay has a new one each day, and one ends when the relay leaves live and at a stop.
    struct Sessions {
        true_day: TrueDay,
        open: BTreeMap<RelayId, u64>,
        /// The end of each closed one, its seconds and its bytes.
        closed: HashMap<RelayId, Vec<(u64, u64, u64)>>,
    }

    impl Sessions {
        fn close(&mut self, relay: RelayId, now: u64) {
            let Some(from) = self.open.remove(&relay) else {
                return;
            };
            let days = from / DAY_S..=now / DAY_S;
            let bytes = days.map(|d| {
                let s = now.min((d + 1) * DAY_S) - from.max(d * DAY_S);
                (self.true_day)(relay.0, d) / DAY_S * s
            });
            let row = (now, now - from, bytes.sum());
            self.closed.entry(relay).or_default().push(row);
        }

        /// `Store::live_day_bytes`: the mean of the sessions that ended in the 7 days before the last end of each relay.
        fn measured(&self) -> HashMap<RelayId, u64> {
            let day = |rows: &Vec<(u64, u64, u64)>| {
                let last = rows.last()?.0;
                let of = rows.iter().filter(|(end, _, _)| end + 7 * DAY_S > last);
                let (s, bytes) = of.fold((0, 0), |(s, b), row| (s + row.1, b + row.2));
                (s >= 3_600).then(|| bytes / s * DAY_S)
            };
            let rows = self.closed.iter();
            rows.filter_map(|(r, rows)| Some((*r, day(rows)?)))
                .collect()
        }
    }

    /// The bytes of each month, the seconds at which the relays out of live changed, each with their number, and how often
    /// the relay that moved most left live or came back.
    fn run(net: &Net) -> (Vec<u64>, Vec<(u64, usize)>, usize) {
        let from = UNIX_EPOCH + Duration::from_secs(NOVEMBER * DAY_S);
        let mut count = MonthCount::start(from);
        let mut choice = Choice::new(BTreeSet::new());
        let (mut months, mut changes) = (vec![0], Vec::new());
        let mut moves: HashMap<RelayId, usize> = HashMap::new();
        let mut sessions = Sessions {
            true_day: net.true_day,
            open: BTreeMap::new(),
            closed: HashMap::new(),
        };
        let said: Vec<_> = (1..=net.relays)
            .map(|r| (RelayId(r), net.said_day))
            .collect();
        let mut live = 0;
        for s in (0..net.days * DAY_S).step_by(usize::try_from(STEP_S).unwrap()) {
            let now = from + Duration::from_secs(s);
            let is_stop = net.restarts.contains(&s);
            for (relay, start) in sessions.open.clone() {
                if is_stop || s >= start + DAY_S {
                    sessions.close(relay, s);
                    sessions.open.insert(relay, s);
                }
            }
            if is_stop {
                choice = Choice::new(choice.out);
            }
            let next = count.at(now);
            if next.used < count.used {
                months.push(0);
            }
            count = next;
            let left = count.day_part(net.cap, now);
            let due = choice.due(&count, left, now);
            if let Some(pace) = due {
                let was = choice.out.clone();
                let days = day_bytes(&said, &sessions.measured());
                let priced = days.into_iter().map(|(relay, (day, is_measured))| Priced {
                    relay,
                    day,
                    is_measured,
                    class: Some(Class::Nip77),
                    alone: f64::from(relay.0) / 1_000.0,
                    seed: None,
                });
                choice.choose(priced.collect(), (left, pace), count.day, now);
                if was != choice.out {
                    changes.push((s, choice.out.len()));
                    for relay in was.symmetric_difference(&choice.out) {
                        *moves.entry(*relay).or_default() += 1;
                    }
                }
                for (relay, _) in &said {
                    if choice.is_out(*relay) {
                        sessions.close(*relay, s);
                    } else {
                        sessions.open.entry(*relay).or_insert(s);
                    }
                }
            }
            if due.is_some() || s % DAY_S == 0 {
                let day = |r: &RelayId| (net.true_day)(r.0, s / DAY_S);
                live = sessions.open.keys().map(day).sum::<u64>() * STEP_S / DAY_S;
            }
            let wants = if count.waits(net.cap, now) {
                0
            } else {
                live / 2
            };
            count = count.add(live, wants);
            *months.last_mut().unwrap() = count.used;
        }
        (months, changes, moves.into_values().max().unwrap_or(0))
    }

    // Property: a relay with a measure sends that; one with none what the seed list says, in the proportion that the
    // measured ones show; with no measure at all the list alone. Source of truth: docs/spec/flow.md#live-cap, the numbers
    // by hand. Restricted: a measured relay for which the list says 0.
    #[test]
    fn day_bytes_cases() {
        let said = [(RelayId(1), 100), (RelayId(2), 50), (RelayId(3), 10)];
        let of = |measured: &[(u32, u64)]| {
            let measured = measured.iter().map(|(r, m)| (RelayId(*r), *m)).collect();
            let days = day_bytes(&said, &measured);
            [1, 2, 3].map(|r| days[&RelayId(r)])
        };
        assert_eq!(of(&[]), [(100, false), (50, false), (10, false)]);
        assert_eq!(of(&[(1, 10)]), [(10, true), (5, false), (1, false)]);
        assert_eq!(
            of(&[(1, 100), (2, 200)]),
            [(100, true), (200, true), (20, false)]
        );
        assert_eq!(of(&[(3, 0)]), [(100, false), (50, false), (0, true)]);
        let zero = day_bytes(
            &[(RelayId(1), 0), (RelayId(2), 7)],
            &[(RelayId(1), 9)].into(),
        );
        assert_eq!(zero[&RelayId(2)], (7, false));
    }

    // Property: whatever the relays send, the bytes of each month stay under the cap, and live is never off all relays for
    // more than a day. No relay goes in and out again and again: the relays out of live change at most once a day but on the
    // first two and on one day of a week, and each leaves or comes back at most six times in two months with no restart.
    // The seed list says a tenth of what they send, or ten times it; they send three times as much from the tenth day on;
    // collect starts again five times. Source of truth: the sums of the bytes here, against the cap. Restricted: a cap
    // that holds no relay.
    #[test]
    fn the_cap_holds_for_a_month() {
        const GB: u64 = 1_000_000_000;
        let nets: [(&str, u64, TrueDay); 4] = [
            ("as said", GB, |_, _| GB),
            ("ten times less", 10 * GB, |_, _| GB),
            ("ten times more", GB / 10, |_, _| GB),
            ("more from the tenth day", GB, |_, day| {
                if day < 10 { GB } else { 3 * GB }
            }),
        ];
        for (name, said_day, true_day) in nets {
            for restarts in [vec![], vec![40_020, 86_400, 200_010, 300_000, 900_000]] {
                let net = Net {
                    relays: 100,
                    said_day,
                    true_day,
                    cap: 1_000 * GB,
                    days: 61,
                    restarts: restarts.clone(),
                };
                let (months, changes, most) = run(&net);
                let said = format!("{name}, {restarts:?}: {months:?} {changes:?} {most}");
                assert_eq!(months.len(), 2, "{said}");
                assert!(months.iter().all(|m| *m <= net.cap), "{said}");
                // The cap is used, not feared: live and the history beside it take most of it.
                assert!(months.iter().all(|m| *m >= net.cap / 10 * 8), "{said}");
                let is_short = |w: &[(u64, usize)]| w[0].1 < 100 || w[1].0 - w[0].0 <= DAY_S;
                assert!(changes.windows(2).all(is_short), "{said}");
                assert!(changes.last().is_none_or(|(_, out)| *out < 100), "{said}");
                let mut days: Vec<u64> = changes.iter().map(|(s, _)| s / DAY_S).collect();
                days.retain(|d| *d > 1 && !restarts.iter().any(|r| r / DAY_S == *d));
                let twice = days.windows(2).filter(|d| d[0] == d[1]).map(|d| d[0]);
                let twice: Vec<u64> = twice.collect();
                assert!(twice.windows(2).all(|d| d[1] >= d[0] + 7), "{said}");
                // A stop forgets what the relays out of live keep, so each one can cost a relay two moves more.
                let of_stops = if restarts.is_empty() { 0 } else { 2 };
                assert!(most <= 6 + of_stops, "{said}");
            }
        }
        // One relay sends more than the day has: one is live for two hours of a week, to be measured, until the days that
        // are left have room for it.
        let (months, changes, _) = run(&Net {
            relays: 5,
            said_day: GB,
            true_day: |_, _| 100 * GB,
            cap: 1_000 * GB,
            days: 61,
            restarts: Vec::new(),
        });
        let said = format!("{months:?} {changes:?}");
        assert!(months.iter().all(|m| *m <= 1_000 * GB), "{said}");
        let days: BTreeSet<u64> = changes.iter().map(|(s, _)| s / DAY_S).collect();
        assert!(changes.len() <= 2 * days.len() + 1, "{said}");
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
                is_measured: false,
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

    /// Relays 1 to `n` with `day` bytes a day each by the seed list alone.
    fn said(n: u32, day: u64) -> Vec<Priced> {
        let priced = |r| Priced {
            relay: RelayId(r),
            day,
            is_measured: false,
            class: None,
            alone: 0.0,
            seed: usize::try_from(r).ok(),
        };
        (1..=n).map(priced).collect()
    }

    // Property: at the first start of an installation the registry has no relay, and they come in the minutes after: the
    // relays that are live never take more than the day has by the seed list. A relay that comes and fits puts the measure
    // of the day off by no second. Source of truth: docs/spec/flow.md#live-cap ("What a relay sends"), the sums by hand.
    #[test]
    fn relays_that_come_one_by_one() {
        let at = |s: u64| UNIX_EPOCH + Duration::from_secs(NOVEMBER * DAY_S + s);
        let (left, day) = (10_000, 1_000);
        let count = MonthCount::start(at(0));
        let mut choice = Choice::new(BTreeSet::new());
        for (step, relays) in (0..=30_u32).enumerate() {
            let now = at(u64::try_from(step).unwrap() * STEP_S);
            let relays = said(relays, day);
            let ids = || relays.iter().map(|r| r.relay);
            if let Some(pace) = choice.due(&count, left, now) {
                choice.choose(relays.clone(), (left, pace), count.day, now);
            } else if choice.is_short(ids()) {
                choice.choose(relays.clone(), (left, None), count.day, now);
            }
            let live = ids().filter(|r| !choice.is_out(*r)).count();
            assert!(live <= 10 && live >= ids().count().min(8), "{step}: {live}");
        }
        let mut choice = Choice::new(BTreeSet::new());
        choice.choose(said(1, day), (left, None), count.day, at(0));
        assert!(choice.due(&count, left, at(3_600)).is_none());
        assert!(choice.is_short([RelayId(2)].into_iter()));
        choice.choose(said(2, day), (left, None), count.day, at(3_630));
        assert_eq!(
            choice.due(&count.add(9_000, 0), left, at(7_200)),
            Some(Some(216_000))
        );
    }

    // Property: a clock that jumps ahead and comes back stops no measure for longer than its two hours. Source of truth:
    // docs/spec/flow.md#live-cap ("When it changes"), by hand. Hostile: ahead by 20 hours of the same day.
    #[test]
    fn a_clock_that_comes_back() {
        let at = |s: u64| UNIX_EPOCH + Duration::from_secs(NOVEMBER * DAY_S + s);
        let count = MonthCount::start(at(0));
        let mut choice = Choice::new(BTreeSet::new());
        choice.choose(said(1, 1_000), (10_000, None), count.day, at(20 * 3_600));
        for h in 0..2 {
            assert_eq!(choice.due(&count, 10_000, at(h * 3_600)), None, "{h}");
        }
        assert!(
            choice
                .due(&count.add(9_000, 0), 10_000, at(2 * 3_600))
                .is_some()
        );
    }
}
