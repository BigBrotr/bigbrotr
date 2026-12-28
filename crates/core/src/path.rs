//! The pace of new connections that the path of the network carries (docs/spec/collect.md#learned-pace): the rule, with
//! no clock and no I/O. The census feeds it (`bigbrotr_census::pacer`), both roles open at what it gives.

use std::collections::VecDeque;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// A tick of the counts.
const TICK_S: u64 = 10;
/// The ticks of a round of the census.
const TICKS: usize = 30;
/// The opens of this many ticks before a break made it.
const BEFORE: usize = 6;
/// So long no pace is above half of one that broke, and a row that no probe renewed counts for so long.
pub const KEEP_MS: i64 = 86_400_000;
/// So long what the last probe said counts for the path of now: three rounds, each of which renews it.
pub const SAID_MS: i64 = 900_000;
/// This many dials tell whether the path still takes them.
const FRESH_MIN: u64 = 20;
/// And this many, of which `SURE_IN_20` in 20 passed, that a canary which fails has relays that are down: of a path that
/// takes 5 dials in 8 one such row in a thousand passes.
const SURE: u64 = 40;
const SURE_IN_20: u64 = 17;
/// After so many rounds in a row that fail at the lowest pace the path is full.
const FULL_ROUNDS: u32 = 2;

/// The gap between two opens of collect over all its addresses: 3/4 of the pace `per_second` of the host
/// (docs/spec/config.md#resources).
pub fn collect_gap(per_second: u32) -> Duration {
    gap(per_second, 3)
}

/// The gap between two opens of the census, and of a `relay add` of more than one URL: 1/4 of the pace.
pub fn census_gap(per_second: u32) -> Duration {
    gap(per_second, 1)
}

/// ⌈4,000 / (`quarters` × `per_second`)⌉ ms. Whole milliseconds, rounded up: 66.67 ms cut to whole nanoseconds lets
/// 16 opens into one second where the part is 15.
fn gap(per_second: u32, quarters: u64) -> Duration {
    Duration::from_millis(4_000_u64.div_ceil(quarters.saturating_mul(per_second.max(1).into())))
}

/// Attempts, and those that reached their relay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tried {
    pub asked: u64,
    pub passed: u64,
}

impl Tried {
    pub fn add(&mut self, passed: bool) {
        self.asked += 1;
        self.passed += u64::from(passed);
    }

    fn plus(self, other: Tried) -> Tried {
        Tried {
            asked: self.asked + other.asked,
            passed: self.passed + other.passed,
        }
    }

    fn since(self, before: Tried) -> Option<Tried> {
        Some(Tried {
            asked: self.asked.checked_sub(before.asked)?,
            passed: self.passed.checked_sub(before.passed)?,
        })
    }

    /// `part` of the attempts or more passed.
    fn passes(self, part: u64) -> bool {
        self.asked > 0 && self.passed * part >= self.asked
    }
}

/// What the dials of a process did since its start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Opens {
    /// The opens that took a turn in the pace.
    pub turns: u64,
    /// The TCP connections by family. An answer of the relay that its port is closed passed the network too.
    pub v4: Tried,
    pub v6: Tried,
    /// The dials of collect to relays whose dial before did not fail, and the checks of relays that were up: a relay that
    /// is down counts once.
    pub fresh: Tried,
    /// The live sockets that are connected now.
    pub live: u32,
}

impl Opens {
    /// What they did after `before`; all of them when the process is a new one.
    pub fn since(self, before: Opens) -> Opens {
        let later = || {
            Some(Opens {
                turns: self.turns.checked_sub(before.turns)?,
                v4: self.v4.since(before.v4)?,
                v6: self.v6.since(before.v6)?,
                fresh: self.fresh.since(before.fresh)?,
                live: self.live,
            })
        };
        later().unwrap_or(self)
    }

    /// With those of another process.
    #[must_use]
    pub fn plus(self, other: Opens) -> Opens {
        Opens {
            turns: self.turns + other.turns,
            v4: self.v4.plus(other.v4),
            v6: self.v6.plus(other.v6),
            fresh: self.fresh.plus(other.fresh),
            live: self.live + other.live,
        }
    }
}

/// What a probe of the canary says of the path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Path {
    #[default]
    Works,
    Broken,
    /// IPv4 alone: the translation of a carrier holds no IPv6. IPv6 alone is never a break: many hosts have none that
    /// works.
    BrokenV4,
}

/// The pace under a key that broke the path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Learned {
    /// New connections a second of the whole host.
    pub pace: u32,
    /// The pace that broke the path last, and when.
    pub broke: u32,
    pub broke_at_ms: i64,
}

/// What the census keeps of the path in PostgreSQL. With no row the pace is the key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    pub learned: Option<Learned>,
    /// What the last probe said.
    pub path: Path,
    /// The connections that collect held open while the path took no new one at the lowest pace: about as many as the
    /// network holds.
    pub holds: Option<u32>,
}

impl Kept {
    /// What the row that a probe left at `renewed_ms` says at `now_ms`. Not renewed for `SAID_MS`, as the census does not
    /// run: nothing of the path of now; for `KEEP_MS`: nothing. A clock that was set back by more counts the same.
    pub fn at(row: Option<(i64, Kept)>, now_ms: i64) -> Kept {
        let Some((renewed_ms, kept)) = row else {
            return Kept::default();
        };
        let is_old = |ms: i64| now_ms.abs_diff(renewed_ms) >= ms.unsigned_abs();
        Kept {
            learned: kept.learned.filter(|_| !is_old(KEEP_MS)),
            ..if is_old(SAID_MS) {
                Kept::default()
            } else {
                kept
            }
        }
    }

    /// The pace of the host under the key.
    pub fn pace(&self, key: u32) -> u32 {
        self.learned.map_or(key, |l| l.pace.min(key)).max(1)
    }
}

/// The learner of the census.
#[derive(Debug)]
pub struct Learner {
    key: u32,
    /// The quarters of the pace that the roles of the installation can use: 4 with collect, 1 without.
    quarters: u64,
    kept: Kept,
    /// The last ticks since the pace is what it is, the oldest first.
    ticks: VecDeque<Opens>,
    fresh: Tried,
    /// The rounds in a row that failed at the lowest pace.
    full: u32,
}

impl Learner {
    /// From what the last run kept. `collects`: collect runs in this installation.
    pub fn new(key: u32, collects: bool, kept: Kept) -> Learner {
        Learner {
            key,
            quarters: if collects { 4 } else { 1 },
            kept,
            ticks: VecDeque::new(),
            fresh: Tried::default(),
            full: 0,
        }
    }

    pub fn kept(&self) -> Kept {
        self.kept
    }

    pub fn pace(&self) -> u32 {
        self.kept.pace(self.key)
    }

    /// The opens of all roles in one tick. Whether a probe is due at once: under half of `FRESH_MIN` dials passed, on a
    /// path that worked. A path that was broken works again once half of the opens of a tick pass: the next probe comes at
    /// the end of a round, and collect goes on with the first dial that passes.
    pub fn tick(&mut self, opens: Opens) -> bool {
        let of = match self.kept.path {
            Path::BrokenV4 => opens.v4,
            Path::Broken | Path::Works => opens.v4.plus(opens.v6),
        };
        if self.kept.path != Path::Works && of.passes(2) {
            (self.kept.path, self.kept.holds) = (Path::Works, None);
        }
        self.ticks.push_back(opens);
        if self.ticks.len() > TICKS {
            self.ticks.pop_front();
        }
        self.fresh = self.fresh.plus(opens.fresh);
        if self.fresh.asked < FRESH_MIN {
            return false;
        }
        !std::mem::take(&mut self.fresh).passes(2) && self.kept.path == Path::Works
    }

    /// Whether the path carries the dials of the roles, whatever the canary says: a canary that fails beside them has
    /// relays that are down. A path that takes too few still lets more than half of them through, as the pace is at most
    /// twice what it took. The dials to relays that are down again and again pass on no path, so they do not count.
    fn dials_pass(&self, path: Path) -> bool {
        let of = |t: &Opens| match path {
            Path::BrokenV4 => t.v4,
            Path::Broken | Path::Works => t.fresh,
        };
        let last = self.ticks.iter().rev().map(of);
        let last = last.fold(Tried::default(), |last, t| match last.asked < SURE {
            true => last.plus(t),
            false => last,
        });
        last.asked >= SURE && last.passed * 20 >= last.asked * SURE_IN_20
    }

    /// The probe at the end of a round at `at_ms`.
    pub fn round(&mut self, path: Path, at_ms: i64) {
        self.kept.path = path;
        if path == Path::Works || self.dials_pass(path) {
            (self.full, self.kept.holds) = (0, None);
            self.raise(at_ms);
        } else if self.pace() > 1 {
            self.broke(path, at_ms);
        } else {
            self.at_the_lowest(path);
        }
    }

    /// A path that takes nothing new at the lowest pace, but carries what is open, is up and full: no pace helps.
    fn at_the_lowest(&mut self, path: Path) {
        let live = self.ticks.back().map_or(0, |t| t.live);
        let all = (self.ticks.iter()).fold(Tried::default(), |all, t| all.plus(t.v4).plus(t.v6));
        if path != Path::Broken || live == 0 || all.passes(2) {
            self.full = 0;
            return;
        }
        self.full += 1;
        if self.full >= FULL_ROUNDS {
            self.kept.holds = Some(live);
        }
    }

    /// A probe at `at_ms` that found the path broken: down to one connection a second at once, for half the pace can
    /// break it again before it is whole. Only opens at the pace break a path, and then the dials fail: with fewer of them
    /// before the failure the line is down, and with dials that pass the relays of the canary are.
    pub fn broke(&mut self, path: Path, at_ms: i64) {
        let of = |t: &Opens| match path {
            Path::BrokenV4 => t.v4,
            Path::Broken | Path::Works => t.v4.plus(t.v6),
        };
        self.kept.path = path;
        let broke = self.pace();
        if path == Path::Works || broke == 1 || self.dials_pass(path) {
            return;
        }
        // The break is after the last tick in which a quarter passed: a broken path still lets some through. A pace
        // far over the path has no such tick, but its first.
        let last = (self.ticks.iter()).rposition(|t| of(t).passes(4));
        let Some(last) = last.or_else(|| self.ticks.iter().position(|t| of(t).passed > 0)) else {
            return;
        };
        let turns: Vec<u64> = (self.ticks.range(last.saturating_sub(BEFORE - 1)..=last))
            .map(|t| t.turns)
            .collect();
        // Two ticks together: collect counts at its own tick, whose rows come here one time late and one time double.
        let ticks = turns.len().min(2);
        let used = turns.windows(ticks).map(|w| w.iter().sum::<u64>()).max();
        if !self.at_the_pace(used.unwrap_or(0), ticks) {
            return;
        }
        self.kept.learned = Some(Learned {
            pace: 1,
            broke,
            broke_at_ms: at_ms,
        });
        self.ticks.clear();
    }

    /// Whether `turns` in `ticks` are half of what the roles can open at the pace.
    fn at_the_pace(&self, turns: u64, ticks: usize) -> bool {
        let ticks = u64::try_from(ticks).unwrap_or(u64::MAX);
        turns * 2 * 4 >= u64::from(self.pace()) * TICK_S * ticks * self.quarters
    }

    /// Twice the pace after a round that used half of it: opens that did not go out prove nothing. `KEEP_MS` after the
    /// last break it is the key again, used or not: with few relays no round uses half of it, and a line that was bad
    /// for one evening is not slow for good.
    fn raise(&mut self, at_ms: i64) {
        // As many ms ahead: the clock was set back.
        let ends = |l: Learned| at_ms.abs_diff(l.broke_at_ms) >= KEEP_MS.unsigned_abs();
        if self.kept.learned.is_some_and(ends) {
            self.kept.learned = None;
            self.ticks.clear();
            return;
        }
        let turns = self.ticks.iter().map(|t| t.turns).sum();
        let used = self.at_the_pace(turns, TICKS);
        let Some(l) = self.kept.learned.as_mut().filter(|_| used) else {
            return;
        };
        let pace = l.pace.saturating_mul(2).min(l.broke / 2).max(l.pace);
        if pace == l.pace {
            return;
        }
        if pace >= self.key {
            self.kept.learned = None;
        } else {
            l.pace = pace;
        }
        self.ticks.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tick with `turns` opens, all IPv4, of which `passed` passed; collect dialled each for the first time.
    fn tick(turns: u64, passed: u64) -> Opens {
        let v4 = Tried {
            asked: turns,
            passed,
        };
        Opens {
            turns,
            v4,
            fresh: v4,
            live: 300,
            ..Opens::default()
        }
    }

    fn feed(l: &mut Learner, ticks: usize, turns: u64, passed: u64) -> bool {
        (0..ticks).fold(false, |due, _| l.tick(tick(turns, passed)) || due)
    }

    const DAY: i64 = KEEP_MS;

    // Property: what each probe does to the pace, from a first start with the key 20. Source of truth: the rule of
    // docs/spec/collect.md#learned-pace, each case worked out here by hand: 200 turns in a tick are 20 a second.
    #[test]
    fn a_path_that_breaks_goes_down_at_once_and_comes_back_by_doubling() {
        let mut l = Learner::new(20, true, Kept::default());
        assert!(!feed(&mut l, 2, 200, 190), "a path that takes them");
        assert!(
            feed(&mut l, 1, 200, 12),
            "under half passed: a probe is due"
        );
        l.broke(Path::Broken, 30_000);
        let broke = Learned {
            pace: 1,
            broke: 20,
            broke_at_ms: 30_000,
        };
        assert_eq!(l.kept().learned, Some(broke));
        assert!(!feed(&mut l, 26, 10, 2), "a path that is known to fail");
        l.round(Path::Broken, 300_000);
        assert_eq!(
            l.kept().learned,
            Some(broke),
            "nor does a failed round change it"
        );

        // Up once a round; never above half of 20 in the first 24 h; then to the key, where nothing is kept.
        let mut at = 300_000;
        for pace in [2, 4, 8, 10, 10] {
            let turns = u64::from(l.pace()) * 10;
            feed(&mut l, TICKS, turns, turns);
            at += 300_000;
            l.round(Path::Works, at);
            assert_eq!(l.pace(), pace);
        }
        feed(&mut l, TICKS, 100, 90);
        l.round(Path::Works, 30_000 + DAY - 1);
        assert_eq!(l.pace(), 10);
        l.round(Path::Works, 30_000 + DAY);
        assert_eq!((l.pace(), l.kept()), (20, Kept::default()));
    }

    // Property: what one bad evening taught ends 24 h after the last break, with the first probe that passes, also
    // where too few relays are left to use the pace; a probe that fails then keeps it, and a second break starts the 24
    // h again. Source of truth: the rule of docs/spec/collect.md#learned-pace, the clock that this test moves.
    #[test]
    fn a_bad_evening_ends_by_itself() {
        let evening = |at_ms| {
            let mut l = Learner::new(20, true, Kept::default());
            feed(&mut l, 2, 200, 190);
            feed(&mut l, 1, 200, 12);
            l.broke(Path::Broken, at_ms);
            assert_eq!(l.pace(), 1);
            l
        };
        let mut l = evening(0);
        // 40 relays connect again in 40 s; then nothing opens, each round for a day.
        feed(&mut l, 4, 10, 10);
        for at in (300_000..DAY).step_by(300_000) {
            feed(&mut l, TICKS, 0, 0);
            l.round(Path::Works, at);
            assert_eq!(l.pace(), 1, "{at}");
        }
        l.round(Path::Broken, DAY);
        assert_eq!(l.pace(), 1, "the path fails now");
        l.round(Path::Works, DAY + 300_000);
        assert_eq!(l.kept(), Kept::default());
        let mut l = evening(DAY - 1);
        l.round(Path::Works, DAY + 1);
        assert_eq!(l.pace(), 1);
        l.round(Path::Works, 2 * DAY - 1);
        assert_eq!(l.pace(), 20);
        // The break has the time of a clock that was a year ahead, and is right now.
        let mut l = evening(400 * DAY);
        l.round(Path::Works, 35 * DAY);
        assert_eq!(l.pace(), 20);
        // One hour ahead: the 24 h are 25.
        let mut l = evening(3_600_000);
        l.round(Path::Works, 0);
        assert_eq!(l.pace(), 1);
    }

    // Property: what the last probe said is kept beside the pace, whatever caused it: a line that is down breaks no pace,
    // and yet no new connection goes.
    #[test]
    fn the_last_probe_is_kept() {
        let mut l = Learner::new(20, true, Kept::default());
        l.broke(Path::Broken, 1);
        let down = Kept {
            path: Path::Broken,
            ..Kept::default()
        };
        assert_eq!((l.kept(), l.pace()), (down, 20));
        l.round(Path::BrokenV4, 2);
        assert_eq!(l.kept().path, Path::BrokenV4);
        l.round(Path::Works, 3);
        assert_eq!(l.kept(), Kept::default());
    }

    // Property: half of the dials of a tick that pass end a break before the next probe, and what it holds with it, but
    // not what the break taught; a tick with fewer, or with none, ends nothing, nor do dials over IPv6 end a break of IPv4.
    // Source of truth: docs/spec/collect.md#learned-pace, "The path works again", by hand.
    #[test]
    fn dials_that_pass_end_a_break() {
        let mut l = Learner::new(20, true, Kept::default());
        feed(&mut l, 2, 200, 190);
        feed(&mut l, 1, 200, 12);
        l.broke(Path::Broken, 1);
        feed(&mut l, 1, 0, 0);
        feed(&mut l, 1, 10, 4);
        assert_eq!(l.kept().path, Path::Broken);
        feed(&mut l, 1, 10, 5);
        assert_eq!((l.kept().path, l.pace()), (Path::Works, 1));
        let mut l = Learner::new(1, true, Kept::default());
        for at in [1, 2] {
            feed(&mut l, TICKS, 10, 1);
            l.round(Path::Broken, at);
        }
        assert_eq!(l.kept().holds, Some(300));
        feed(&mut l, 1, 10, 9);
        assert_eq!(l.kept(), Kept::default());
        l.round(Path::BrokenV4, 3);
        l.tick(Opens {
            v6: Tried {
                asked: 9,
                passed: 9,
            },
            ..tick(3, 0)
        });
        assert_eq!(l.kept().path, Path::BrokenV4);
        feed(&mut l, 1, 3, 3);
        assert_eq!(l.kept().path, Path::Works);
    }

    // Property: a round raises the pace only when the opens of the round went out at half of it or more, counted from
    // the last change; a second break under the first one holds the pace under its own half.
    #[test]
    fn only_a_pace_that_was_used_is_proven() {
        let learned = |pace, broke| Kept {
            learned: Some(Learned {
                pace,
                broke,
                broke_at_ms: 0,
            }),
            ..Kept::default()
        };
        let mut l = Learner::new(20, true, learned(4, 20));
        feed(&mut l, TICKS, 19, 19);
        l.round(Path::Works, 1);
        assert_eq!(l.pace(), 4, "1.9 a second");
        feed(&mut l, TICKS, 20, 20);
        l.round(Path::Works, 1);
        assert_eq!(l.pace(), 8);
        l.round(Path::Works, 1);
        assert_eq!(l.pace(), 8, "no open since the change");
        feed(&mut l, 3, 80, 80);
        feed(&mut l, 1, 80, 5);
        l.broke(Path::Broken, 5);
        assert_eq!(
            l.kept(),
            Kept {
                learned: Some(Learned {
                    pace: 1,
                    broke: 8,
                    broke_at_ms: 5
                }),
                path: Path::Broken,
                ..Kept::default()
            }
        );
        for pace in [2, 4, 4] {
            feed(&mut l, TICKS, 100, 100);
            l.round(Path::Works, 6);
            assert_eq!(l.pace(), pace);
        }
        // Without collect the census has a quarter of the pace, and half of that proves it.
        let mut alone = Learner::new(20, false, learned(4, 20));
        feed(&mut alone, TICKS, 5, 5);
        alone.round(Path::Works, 1);
        assert_eq!(alone.pace(), 8);
    }

    // Property: a failed probe is no break when no opens at the pace came before it: the line is down, or the relays
    // of the canary are. A key far over the path breaks it in its first tick, with few of its opens through.
    #[test]
    fn a_line_that_is_down_is_no_break() {
        let broken = |ticks: &[(usize, u64, u64)], path| {
            let mut l = Learner::new(20, true, Kept::default());
            for (n, turns, passed) in ticks {
                feed(&mut l, *n, *turns, *passed);
            }
            l.broke(path, 1);
            l.pace() == 1
        };
        assert!(!broken(&[], Path::Broken), "no open at all");
        assert!(
            !broken(&[(30, 200, 0)], Path::Broken),
            "down from the start"
        );
        assert!(
            !broken(&[(28, 9, 8), (2, 200, 0)], Path::Broken),
            "a calm hour, then down"
        );
        assert!(
            !broken(&[(3, 200, 190), (10, 9, 8), (5, 9, 0)], Path::Broken),
            "a wave long before"
        );
        assert!(!broken(&[(3, 200, 190)], Path::Works));
        assert!(
            broken(&[(2, 200, 190), (20, 200, 12)], Path::Broken),
            "long after the break"
        );
        assert!(
            broken(&[(2, 200, 190), (5, 40, 0)], Path::Broken),
            "nothing passes any more"
        );
        assert!(
            broken(&[(1, 10_000, 320)], Path::Broken),
            "in the first tick"
        );
        // The counts of collect come late and double.
        assert!(broken(
            &[(1, 0, 0), (1, 200, 190), (3, 50, 2)],
            Path::Broken
        ));
        // No network of a host translates IPv6: it goes on beside a broken IPv4.
        let two = |v4| Opens {
            v6: Tried {
                asked: 100,
                passed: 100,
            },
            ..tick(200, v4)
        };
        let mut l = Learner::new(20, true, Kept::default());
        for t in [two(190), two(190), two(3), two(3)] {
            l.tick(t);
        }
        l.broke(Path::BrokenV4, 1);
        assert_eq!(l.pace(), 1);
    }

    // Property: a canary that fails while the dials to relays that were up pass, as its own relays are down, breaks no pace,
    // at the end of a round and inside one, however many opens went out; a pace that broke before goes up beside it. The
    // dials to relays that are down again and again count for nothing. A path that lets 5 in 8 or 4 in 5 of them through
    // at 2 a second is broken, and so is one with too few of them to tell. Source of truth: docs/spec/collect.md#learned-pace,
    // "Down in one step" (34 of 40), by hand.
    #[test]
    fn a_canary_that_fails_alone_breaks_no_pace() {
        let mut l = Learner::new(20, true, Kept::default());
        for round in 1..=3 {
            feed(&mut l, TICKS, 200, 190);
            l.round(Path::Broken, round * 300_000);
            assert_eq!(l.pace(), 20, "round {round}");
        }
        feed(&mut l, 5, 200, 190);
        l.broke(Path::Broken, 1_000_000);
        assert_eq!(l.pace(), 20);
        let dead = |fresh| Opens {
            fresh: Tried {
                asked: 40,
                passed: fresh,
            },
            ..tick(200, 110)
        };
        for (fresh, pace) in [(38, 20), (20, 1)] {
            let mut l = Learner::new(20, true, Kept::default());
            (0..5).for_each(|_| _ = l.tick(dead(fresh)));
            l.broke(Path::Broken, 1);
            assert_eq!(l.pace(), pace, "{fresh} of 40");
        }
        let learned = Learned {
            pace: 1,
            broke: 20,
            broke_at_ms: 0,
        };
        let kept = Kept {
            learned: Some(learned),
            ..Kept::default()
        };
        let mut l = Learner::new(20, true, kept);
        feed(&mut l, TICKS, 10, 9);
        l.round(Path::Broken, 1);
        assert_eq!(l.pace(), 2);
        for (dials, pace) in [
            ([(20, 20), (24, 15)], 1),
            ([(20, 20), (40, 32)], 1),
            ([(20, 20), (40, 33)], 1),
            ([(0, 0), (39, 39)], 1),
            ([(20, 10), (40, 34)], 4),
        ] {
            let learned = Some(Learned { pace: 2, ..learned });
            let kept = Kept { learned, ..kept };
            let mut l = Learner::new(20, true, kept);
            let none = [(0, 0); TICKS - 2];
            for (asked, passed) in none.into_iter().chain(dials) {
                let fresh = Tried { asked, passed };
                l.tick(Opens {
                    fresh,
                    ..tick(20, 13)
                });
            }
            l.round(Path::Broken, 2);
            assert_eq!(l.pace(), pace, "{dials:?}");
        }
    }

    // Property: the count of open connections is the reason after two failed rounds in a row at the lowest pace while
    // they stay open and most new ones fail; not with the line down, not where only the canary fails, and not after a
    // round that passed.
    #[test]
    fn a_full_path_names_its_connections() {
        let after = |live: u32, passed: u64, rounds: &[Path]| {
            let mut l = Learner::new(1, true, Kept::default());
            for path in rounds {
                for _ in 0..TICKS {
                    l.tick(Opens {
                        live,
                        ..tick(10, passed)
                    });
                }
                l.round(*path, 1);
            }
            l.kept().holds
        };
        let (works, broken) = (Path::Works, Path::Broken);
        assert_eq!(after(320, 1, &[broken]), None);
        assert_eq!(after(320, 1, &[broken, broken]), Some(320));
        assert_eq!(after(320, 1, &[broken, broken, works]), None);
        assert_eq!(after(0, 0, &[broken, broken]), None);
        assert_eq!(after(320, 9, &[broken, broken]), None);
        assert_eq!(after(320, 1, &[Path::BrokenV4, Path::BrokenV4]), None);
    }

    // Property: a probe is due when under half of 20 dials passed, counted over ticks, and once for them; the key and
    // what a run before kept give the first pace.
    #[test]
    fn dials_that_fail_ask_for_a_probe() {
        let mut l = Learner::new(20, true, Kept::default());
        assert!(!l.tick(tick(19, 0)));
        assert!(l.tick(tick(1, 0)));
        assert!(!l.tick(tick(19, 0)), "counted anew");
        assert!(!l.tick(tick(1, 10)), "half passed");
        let kept = |pace| Kept {
            learned: Some(Learned {
                pace,
                broke: 40,
                broke_at_ms: 0,
            }),
            ..Kept::default()
        };
        assert_eq!(kept(8).pace(20), 8);
        assert_eq!(kept(8).pace(5), 5, "the key is the ceiling");
        assert_eq!(Kept::default().pace(20), 20);
        assert_eq!(Kept::at(None, 5), Kept::default());
        assert_eq!(Kept::at(Some((5, kept(8))), 5 + DAY - 1), kept(8));
        assert_eq!(Kept::at(Some((5, kept(8))), 5 + DAY), Kept::default());
        // A census that renewed nothing for 15 min says nothing of the path of now; the pace that it learned stays.
        let said = Kept {
            path: Path::Broken,
            holds: Some(320),
            ..kept(8)
        };
        assert_eq!(Kept::at(Some((5, said)), 5 + 899_999), said);
        assert_eq!(Kept::at(Some((5, said)), 5 + 900_000), kept(8));
        // The row has the time of a clock that was ahead.
        assert_eq!(Kept::at(Some((5 + 2 * DAY, said)), 5), Kept::default());
        // A lower key than what was learned holds, and goes: the path took more than it.
        let mut l = Learner::new(5, true, kept(8));
        feed(&mut l, TICKS, 50, 50);
        l.round(Path::Works, 1);
        assert_eq!(l.kept(), Kept::default());
    }

    // Property: every value that `config check` takes, 1 to 1,000, gives the census a gap of ⌈4,000 / value⌉
    // ms and collect one of ⌈4,000 / (3 × value)⌉ ms, never zero, so no role that dials at the gap of its file runs
    // unpaced (`Table::pace` reads a zero gap as no pace). Source of truth: the formula of
    // docs/spec/config.md#resources, checked by the definition of the ceiling: the smallest whole m with m × parts >=
    // 4,000.
    #[test]
    fn gaps_never_zero() {
        let ceiling = |m: u128, parts: u128| m * parts >= 4_000 && (m - 1) * parts < 4_000;
        for value in 1..=1_000_u32 {
            let census = census_gap(value).as_millis();
            let collect = collect_gap(value).as_millis();
            assert!(
                census > 0 && ceiling(census, value.into()),
                "{value}: {census} ms"
            );
            assert!(
                collect > 0 && ceiling(collect, 3 * u128::from(value)),
                "{value}: {collect} ms"
            );
        }
        assert_eq!(census_gap(1), Duration::from_secs(4));
        assert_eq!(census_gap(5), Duration::from_millis(800));
        assert_eq!(census_gap(1_000), Duration::from_millis(4));
    }

    // Property: the counts of a process that started again are all new.
    #[test]
    fn counts_since() {
        let (a, b) = (tick(5, 5), tick(9, 6));
        assert_eq!(
            b.since(a),
            Opens {
                live: 300,
                ..tick(4, 1)
            }
        );
        assert_eq!(a.since(b), a);
        assert_eq!(a.plus(a).turns, 10);
    }
}
