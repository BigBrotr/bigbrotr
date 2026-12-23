//! The history wait (docs/spec/collect.md#history-wait): per relay, a run of failed history sessions and a run of
//! violations, and the wait that each gives by `core::retry`. While a wait runs, the role leaves the relay out of the
//! relays of `plan::next`, so its window closes 10 min after its last session and its last final row (rule 2), and
//! another month gets work. A window that ended `violation` or `inconsistent` waits by itself too, after the other
//! windows of its relay (`turn`).
//! The probes of the class have a `Ladder` of their own, where a failed probe is a failure and a result covers.
//!
//! In RAM only: after a restart no relay waits. No clock and no random: the role passes the time and the spread of
//! each end. This wait shares no state with the failure ladder of the live loop.

use std::collections::HashMap;
use std::time::Duration;

use bigbrotr_core::retry;
use bigbrotr_core::session::Status;
use bigbrotr_core::{Class, RelayId, Window};

use super::plan::{self, Inputs};

/// What an end is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Of {
    /// A session of history (`plan::Assign::History`): the class that the relay had then and the window that it asked.
    /// That class is not always the method of the session: the `refused_size` window of a NIP-77 relay goes by paged
    /// `REQ`.
    History(Class, Window),
    /// A revisit of the recent window (`scheduler::revisit`), with its written window.
    Revisit(Window),
    /// A probe, or a body request that broke the 1% rule and ended no session of its relay.
    Other,
}

/// The end of one history session of a relay. A live recovery is no history session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct End {
    /// When it ended, Unix milliseconds.
    pub(crate) at_ms: u64,
    pub(crate) status: Status,
    pub(crate) of: Of,
    /// Its written window is not empty: it covered a window, also only a part of the one it asked.
    pub(crate) covered: bool,
    /// A close of the failure class on the relay's own history connection ended it: its dial, its socket, silence,
    /// another `CLOSED`, or a body request to this relay that did not go out for such a cause. A stop of collect, the
    /// relay leaving the registry, a body request that credit 0 or a refusal kept from going out, or a body request to
    /// another relay that did not go out is none.
    pub(crate) own_close: bool,
    /// The random part of the wait it gives, in thousandths of the wait (`retry::spread`).
    pub(crate) spread: i32,
}

/// The two runs of every relay that has one, and its failed windows.
#[derive(Debug, Default)]
pub(crate) struct Ladder {
    relays: HashMap<RelayId, Runs>,
    failed: HashMap<RelayId, Vec<Failed>>,
}

/// A window whose last session ended `violation` or `inconsistent`. No session covered a part of it since.
#[derive(Clone, Copy, Debug)]
struct Failed {
    class: Class,
    window: Window,
    /// Its sessions that ended so.
    sessions: u32,
    /// The end of its wait, by that count: what the relay does with its other windows does not shorten it.
    until_ms: u64,
}

#[derive(Debug, Default)]
struct Runs {
    failures: u32,
    first_failure_ms: u64,
    violations: u32,
    /// Those of `violations` that sessions of history added.
    of_history: u32,
    /// The end of the later of the two waits: the relay waits while either runs. A wait never ends earlier than one
    /// already given, also when the clock of an end goes back.
    until_ms: u64,
}

impl Ladder {
    /// Folds the end of a history session of `relay`. A `violation` or `inconsistent` adds one to the violation run
    /// (it covers nothing, docs/spec/collect.md#sessions); else a covered window ends both runs; else an `interrupted`
    /// end by its own close adds one to the failure run. Every other end changes nothing. A revisit that covers a window
    /// leaves the violations of history: its window is newer than theirs, so it says nothing of them.
    pub(crate) fn end(&mut self, relay: RelayId, end: End) {
        let violates = matches!(end.status, Status::Violation | Status::Inconsistent);
        self.window(relay, &end, violates);
        let runs = match (violates, end.status, end.covered, end.own_close) {
            (true, ..) | (_, Status::Interrupted, false, true) => {
                self.relays.entry(relay).or_default()
            }
            (_, _, true, _) => {
                match self.relays.get_mut(&relay) {
                    Some(runs) if matches!(end.of, Of::Revisit(_)) && runs.of_history > 0 => {
                        runs.failures = 0;
                        runs.violations = runs.of_history;
                    }
                    _ => {
                        self.relays.remove(&relay);
                    }
                }
                return;
            }
            _ => return,
        };
        let wait = if violates {
            runs.violations = runs.violations.saturating_add(1);
            if matches!(end.of, Of::History(..)) {
                runs.of_history = runs.of_history.saturating_add(1);
            }
            retry::violation(runs.violations, end.spread)
        } else {
            if runs.failures == 0 {
                runs.first_failure_ms = end.at_ms;
            }
            runs.failures = runs.failures.saturating_add(1);
            let since_first =
                Duration::from_millis(end.at_ms.saturating_sub(runs.first_failure_ms));
            retry::failure(runs.failures, since_first, end.spread)
        };
        runs.until_ms = runs.until_ms.max(after(end.at_ms, wait));
    }

    /// The asked window of `end` among the failed ones of `relay`: a window that failed replaces the part of it that
    /// failed before and counts on from it, and a window with a covered part is no failed one. A revisit asked no failed
    /// window: one that it covers whole is none any more, and one that goes on below it keeps its count and its wait.
    fn window(&mut self, relay: RelayId, end: &End, violates: bool) {
        let (class, window) = match end.of {
            Of::History(class, window) if violates || end.covered => (class, window),
            Of::Revisit(w) => {
                if let Some(failed) = self.failed.get_mut(&relay) {
                    failed.retain(|f| f.window.t_from < w.t_from || w.t_to < f.window.t_to);
                }
                return;
            }
            Of::History(..) | Of::Other => return,
        };
        let failed = self.failed.entry(relay).or_default();
        let mut sessions = 0;
        failed.retain(|f| {
            let apart = f.window.t_to <= window.t_from || window.t_to <= f.window.t_from;
            if !apart {
                sessions = sessions.max(f.sessions);
            }
            apart
        });
        if violates {
            let sessions = sessions.saturating_add(1);
            failed.push(Failed {
                class,
                window,
                sessions,
                until_ms: after(end.at_ms, retry::violation(sessions, end.spread)),
            });
        }
        if failed.is_empty() {
            self.failed.remove(&relay);
        }
    }

    /// Leaves in `relay` what the plan may ask it at `now_ms`: its failed windows count as covered while it has another
    /// window to ask; with none left, all but the one whose wait ended first. A window that failed while the relay had
    /// another class is no failed one any more (docs/spec/collect.md#history-wait).
    pub(crate) fn turn(&mut self, relay: &mut plan::Relay, inputs: &Inputs, now_ms: u64) {
        let Some(failed) = self.failed.get_mut(&relay.id) else {
            return;
        };
        failed.retain(|f| f.class == relay.class);
        let covered = std::mem::take(&mut relay.covered);
        let mut due: Vec<&Failed> = failed.iter().filter(|f| f.until_ms <= now_ms).collect();
        due.sort_by_key(|f| f.until_ms);
        for turn in std::iter::once(None).chain(due.into_iter().map(|f| Some(f.window))) {
            relay.covered = failed
                .iter()
                .map(|f| f.window)
                .filter(|w| Some(*w) != turn)
                .chain(covered.iter().copied())
                .collect();
            if plan::left(relay, inputs).is_some() {
                return;
            }
        }
    }

    /// Whether a failed window of `relay` lies between `covered` and `top`, the top of its range: the cursor stays above
    /// that window, as history asks nothing between the cursor and the clock (docs/spec/collect.md#recovery-windows).
    pub(crate) fn failed_above(&self, relay: RelayId, covered: Window, top: u64) -> bool {
        self.failed.get(&relay).is_some_and(|failed| {
            failed
                .iter()
                .any(|f| covered.t_to <= f.window.t_from && f.window.t_from < top)
        })
    }

    /// Whether a wait of `relay` runs at `now_ms`: then the role leaves it out of the plan's relays. A wait that
    /// ends at `now_ms` runs no more.
    pub(crate) fn waits(&self, relay: RelayId, now_ms: u64) -> bool {
        self.relays
            .get(&relay)
            .is_some_and(|runs| now_ms < runs.until_ms)
    }

    /// The failures of `relay` in a row; 0: no run.
    pub(crate) fn failures(&self, relay: RelayId) -> u32 {
        self.relays.get(&relay).map_or(0, |runs| runs.failures)
    }

    /// Drops the runs of every relay for which `in_registry` is false: a relay that leaves the registry loses them,
    /// and starts with none when it comes back.
    pub(crate) fn retain(&mut self, in_registry: impl Fn(RelayId) -> bool) {
        self.relays.retain(|&relay, _| in_registry(relay));
        self.failed.retain(|&relay, _| in_registry(relay));
    }
}

/// The end of a `wait` that starts at `at_ms`.
fn after(at_ms: u64, wait: Duration) -> u64 {
    at_ms.saturating_add(u64::try_from(wait.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::{HashMap, HashSet};
    use std::time::Duration;

    use bigbrotr_core::retry;
    use bigbrotr_core::session::Status;
    use bigbrotr_core::{Class, RelayId, Window};
    use proptest::prelude::*;

    use super::{End, Ladder, Of};
    use crate::collect::scheduler::plan::{self, Assign, Inputs, Open, Relay};
    use crate::collect::scheduler::ways::Ways;

    const DAY: u64 = 86_400;
    /// 2026-12-15 12:00 UTC.
    const NOW: u64 = 1_797_336_000;
    /// 2026-11-01 00:00 UTC, and the starts of the 4 months before it: October 31 days, September 30, August 31,
    /// July 31.
    const NOV: u64 = 1_793_491_200;
    const OCT: u64 = NOV - 31 * DAY;
    const SEP: u64 = OCT - 30 * DAY;
    const AUG: u64 = SEP - 31 * DAY;
    const JUL: u64 = AUG - 31 * DAY;
    const JUN: u64 = JUL - 30 * DAY;
    const MAY: u64 = JUN - 31 * DAY;
    /// The months of `five_relays`, in their order.
    const MONTHS: [(u64, u64); 5] = [(SEP, OCT), (AUG, SEP), (JUL, AUG), (JUN, JUL), (MAY, JUN)];
    /// The plan runs every 30 s for 2 h.
    const STEP_S: u64 = 30;
    const STEPS: u64 = 240;

    /// How a history session ends, in the words of docs/spec/collect.md#history-wait and #sessions. The test maps
    /// each to the fields of `End` (`end_of`) as the role does; the model of `waits_match_retry` reads the kind.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Kind {
        /// Failures: the relay's own history connection closed, nothing covered.
        Dial,
        Lost,
        Silence,
        Closed,
        OwnUnsent,
        /// Violations.
        Violation,
        UnservedAbove,
        Inconsistent,
        /// Covering ends.
        Ok,
        Saturated,
        UnservedBelow,
        PartialLost,
        PartialRefused,
        PartialNoCredit,
        /// Ends that add nothing and end nothing.
        Refused,
        NoCredit,
        RefusedAuth,
        RefusedSize,
        RefusedAge,
        OtherUnsent,
        Stopped,
        /// No history session: the role never passes it.
        LiveRecovery,
    }

    const KINDS: [Kind; 22] = [
        Kind::Dial,
        Kind::Lost,
        Kind::Silence,
        Kind::Closed,
        Kind::OwnUnsent,
        Kind::Violation,
        Kind::UnservedAbove,
        Kind::Inconsistent,
        Kind::Ok,
        Kind::Saturated,
        Kind::UnservedBelow,
        Kind::PartialLost,
        Kind::PartialRefused,
        Kind::PartialNoCredit,
        Kind::Refused,
        Kind::NoCredit,
        Kind::RefusedAuth,
        Kind::RefusedSize,
        Kind::RefusedAge,
        Kind::OtherUnsent,
        Kind::Stopped,
        Kind::LiveRecovery,
    ];

    /// The `End` that the role passes for a session that ended as `kind`; `None` for no history session.
    fn end_of(kind: Kind, at_ms: u64, spread: i32) -> Option<End> {
        let (status, covered, own_close) = match kind {
            Kind::Dial | Kind::Lost | Kind::Silence | Kind::Closed | Kind::OwnUnsent => {
                (Status::Interrupted, false, true)
            }
            Kind::Violation | Kind::UnservedAbove => (Status::Violation, false, false),
            Kind::Ok | Kind::UnservedBelow => (Status::Ok, true, false),
            Kind::Saturated => (Status::Saturated, true, false),
            Kind::PartialLost => (Status::Interrupted, true, true),
            Kind::PartialRefused => (Status::Refused, true, false),
            Kind::PartialNoCredit => (Status::NoCredit, true, false),
            Kind::Refused => (Status::Refused, false, false),
            Kind::NoCredit => (Status::NoCredit, false, false),
            Kind::RefusedAuth => (Status::RefusedAuth, false, false),
            Kind::RefusedSize => (Status::RefusedSize, false, false),
            Kind::RefusedAge => (Status::RefusedAge, false, false),
            Kind::Inconsistent => (Status::Inconsistent, false, false),
            Kind::OtherUnsent | Kind::Stopped => (Status::Interrupted, false, false),
            Kind::LiveRecovery => return None,
        };
        Some(End {
            at_ms,
            status,
            of: Of::History(Class::Paged, MONTH_OF_SEP),
            covered,
            own_close,
            spread,
        })
    }

    fn fail(at_ms: u64, spread: i32) -> End {
        end_of(Kind::Lost, at_ms, spread).unwrap()
    }

    fn violate(at_ms: u64, spread: i32) -> End {
        end_of(Kind::Violation, at_ms, spread).unwrap()
    }

    fn cover(at_ms: u64) -> End {
        end_of(Kind::Ok, at_ms, 0).unwrap()
    }

    fn ms(d: Duration) -> u64 {
        u64::try_from(d.as_millis()).unwrap()
    }

    /// A paged relay whose history range is the one month `[from, to)`.
    fn month_relay(id: u32, served: u64, from: u64, to: u64) -> Relay {
        Relay {
            id: RelayId(id),
            class: Class::Paged,
            cursor: Some(to),
            served,
            wanted: 0,
            depth_limit: Some(from),
            covered: Vec::new(),
            broad_filters: false,
            probed_at: None,
            refused: Vec::new(),
            recovered: Vec::new(),
            walks_history: true,
        }
    }

    /// SplitMix64: one seed gives one run of spreads.
    fn draw(state: &mut u64) -> u64 {
        *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = *state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// What one run of the role over `plan::next` gave.
    #[derive(Debug, Default)]
    struct Run {
        sessions: HashMap<RelayId, u64>,
        /// Each session: the second since `NOW`, the relay, the bottom of its window.
        asked: Vec<(u64, u32, u64)>,
        closed: Vec<Window>,
        /// The relays at the end.
        relays: Vec<Relay>,
    }

    /// The role over `plan::next`, every 30 s for 2 h from `NOW` (`run_for`).
    fn run(
        relays: &[Relay],
        slots: usize,
        ladder: Option<&mut Ladder>,
        kind: impl Fn(RelayId) -> Option<Kind>,
        spread: impl FnMut() -> i32,
    ) -> Run {
        run_for(STEPS, relays, slots, ladder, |r, _| kind(r), spread)
    }

    /// The role over `plan::next`, every 30 s for `steps` steps from `NOW`: with `ladder`, it drops the runs of relays
    /// out of the registry, leaves the waiting relays out of the plan's relays, and gives each other one its `turn`;
    /// with none it gives the plan every relay. Every session ends at once: as `kind(relay, window)`, or covering its
    /// window when `kind` names no end. `spread` gives the spread of each end.
    fn run_for(
        steps: u64,
        relays: &[Relay],
        slots: usize,
        mut ladder: Option<&mut Ladder>,
        kind: impl Fn(RelayId, Window) -> Option<Kind>,
        mut spread: impl FnMut() -> i32,
    ) -> Run {
        let mut state = relays.to_vec();
        let mut open: Vec<Open> = Vec::new();
        let mut out = Run::default();
        for i in 0..steps {
            let clock = NOW + i * STEP_S;
            let mut planned = state.clone();
            if let Some(l) = ladder.as_deref_mut() {
                let registry: HashSet<RelayId> = state.iter().map(|r| r.id).collect();
                l.retain(|id| registry.contains(&id));
                planned.retain(|r| !l.waits(r.id, clock * 1_000));
            }
            let mut input = Inputs {
                clock,
                since: 0,
                relays: Vec::new(),
                open: open.clone(),
                credit: 1 << 30,
                ways: Ways::free(slots),
                nip77: true,
                wanted_start: 1_000_000,
                memory: u64::MAX,
                floor: 0,
                density: Vec::new(),
            };
            if let Some(l) = ladder.as_deref_mut() {
                for r in &mut planned {
                    l.turn(r, &input, clock * 1_000);
                }
            }
            input.relays = planned;
            for step in plan::next(&input) {
                match step {
                    Assign::Close(w) => {
                        open.retain(|o| o.window != w);
                        out.closed.push(w);
                    }
                    Assign::Open(w) => open.push(Open {
                        window: w,
                        relays: Vec::new(),
                        idle_since: clock,
                    }),
                    Assign::History { relay, window, .. } => {
                        *out.sessions.entry(relay).or_default() += 1;
                        out.asked.push((clock - NOW, relay.0, window.t_from));
                        let o = open
                            .iter_mut()
                            .find(|o| {
                                o.window.t_from <= window.t_from && window.t_to <= o.window.t_to
                            })
                            .unwrap();
                        o.idle_since = clock;
                        let k = kind(relay, window).unwrap_or(Kind::Ok);
                        let mut end = end_of(k, clock * 1_000, spread()).unwrap();
                        let r = state.iter_mut().find(|r| r.id == relay).unwrap();
                        end.of = Of::History(r.class, window);
                        if end.covered {
                            r.covered.push(window);
                            let top = plan::top(r.cursor, None, clock);
                            let held = ladder.as_deref();
                            if !held.is_some_and(|l| l.failed_above(relay, window, top)) {
                                r.cursor = Some(window.t_from);
                            }
                        }
                        if let Some(l) = ladder.as_deref_mut() {
                            l.end(relay, end);
                        }
                    }
                }
            }
        }
        out.relays = state;
        out
    }

    /// Relays 1 to 5, the poorest first, each with its gap in a month of history of its own: one month more than may be
    /// open at once.
    fn five_relays() -> Vec<Relay> {
        (1..)
            .zip(MONTHS)
            .map(|(id, (from, to))| month_relay(id, u64::from(id), from, to))
            .collect()
    }

    /// The spread of each end of a run.
    type Spread = Box<dyn FnMut() -> i32>;

    /// The spreads of a run: the shortest waits, none, the longest, and two random runs.
    fn spreads() -> Vec<(&'static str, Spread)> {
        let random = |seed: u64| -> Spread {
            let mut s = seed;
            Box::new(move || i32::try_from(draw(&mut s) % 401).unwrap() - 200)
        };
        vec![
            ("-20%", Box::new(|| -200)),
            ("0", Box::new(|| 0)),
            ("+20%", Box::new(|| 200)),
            ("random 1", random(1)),
            ("random 2", random(2)),
        ]
    }

    /// The sessions in 2 h of a relay that ends each one at once and then waits `wait(n, since the first end)` ms
    /// after its end number `n`, at the plan's steps of 30 s: the bound of the test, counted apart from the ladder.
    fn sessions_by_hand(wait: impl Fn(u32, u64) -> u64) -> u64 {
        let (mut at, mut n) = (0, 0);
        while at < STEPS * STEP_S * 1_000 {
            n += 1;
            let free = at + wait(u32::try_from(n).unwrap(), at);
            at = free.div_ceil(STEP_S * 1_000) * STEP_S * 1_000;
        }
        n
    }

    fn check_freed(name: &str, got: &Run, most: u64) {
        let sessions = |id| got.sessions.get(&RelayId(id)).copied().unwrap_or(0);
        for (id, (from, to)) in (1..).zip(&MONTHS[..4]) {
            let n = sessions(id);
            assert!(n <= most, "{name}: relay {id}: {n} sessions, most {most}");
            assert!(
                got.closed
                    .iter()
                    .any(|c| *from <= c.t_from && c.t_to <= *to),
                "{name}: no window of relay {id} closed: {:?}",
                got.closed
            );
        }
        assert_eq!(sessions(5), 1, "{name}: the fifth gets its one window");
    }

    // Property: four relays that fail at once at every history session, each in its own month of history, wait by the
    // failure ladder: their windows close, a fifth relay gets the fifth month, and each of the four gets at most 16
    // sessions in 2 h (the ladder by hand at -20% spread gives 15), at every spread and with 1 free slot. With no
    // ladder: 240 each, no window closes, none for the fifth.
    // Source of truth: docs/spec/collect.md#history-wait, #backoff (the failure ladder table), #scheduler rule 2.
    #[test]
    fn down_relays_free_months() {
        let by_hand = sessions_by_hand(|n, at| {
            let base = if at < 3_600_000 {
                (2_000 << (n - 1).min(20)).min(900_000)
            } else {
                3_600_000
            };
            base * 4 / 5
        });
        assert_eq!(by_hand, 15);
        let failing = |r: RelayId| (r.0 != 5).then_some(Kind::Dial);
        for slots in [100, 1] {
            for (name, spread) in spreads() {
                let mut ladder = Ladder::default();
                let got = run(&five_relays(), slots, Some(&mut ladder), failing, spread);
                check_freed(&format!("{name}, {slots} slots"), &got, 16);
            }
        }

        let without = run(&five_relays(), 100, None, failing, || 0);
        let each = (1..=4).map(|id| (RelayId(id), STEPS)).collect();
        assert_eq!(without.sessions, each, "the fifth waits for ever");
        assert!(without.closed.is_empty());
    }

    // Property: the same with `violation` and with `inconsistent` ends: at most 4 sessions each in 2 h (15 min doubling,
    // -20% spread: by hand 4), the windows close and the fifth relay gets its month. Source of truth:
    // docs/spec/collect.md#history-wait, #backoff (the violation wait: 15 min doubling up to 24 h).
    #[test]
    fn violating_relays_free_months() {
        let by_hand = sessions_by_hand(|n, _| (900_000 << (n - 1).min(10)).min(86_400_000) * 4 / 5);
        assert_eq!(by_hand, 4);
        for kind in [Kind::UnservedAbove, Kind::Inconsistent] {
            let violating = |r: RelayId| (r.0 != 5).then_some(kind);
            for slots in [100, 1] {
                for (name, spread) in spreads() {
                    let mut ladder = Ladder::default();
                    let got = run(&five_relays(), slots, Some(&mut ladder), violating, spread);
                    check_freed(&format!("{kind:?}, {name}, {slots} slots"), &got, 4);
                }
            }
            let without = run(&five_relays(), 100, None, violating, || 0);
            let each = (1..=4).map(|id| (RelayId(id), STEPS)).collect();
            assert_eq!(without.sessions, each);
        }
    }

    /// The steps of 24 h.
    const DAY_STEPS: u64 = DAY / STEP_S;

    // Property (#2513): a relay that fails its check at every session, with one window or with four, gets 7 sessions in
    // 24 h, each after the wait of the one before; the four windows take turns. Another relay in the same month gets its
    // session at once. Source of truth: the violation wait of docs/spec/collect.md#backoff by hand: 15 min, doubled at
    // each session, so sessions at 0 min, 15 min, 45 min, 1 h 45, 3 h 45, 7 h 45 and 15 h 45, and the next at 31 h 45;
    // docs/spec/collect.md#history-wait.
    #[test]
    fn relay_that_always_fails_its_check() {
        let at = [0, 900, 2_700, 6_300, 13_500, 27_900, 56_700];
        for (from, months) in [(OCT, [OCT; 7]), (JUL, [OCT, SEP, AUG, JUL, OCT, SEP, AUG])] {
            let relays = [month_relay(1, 0, from, NOV), month_relay(2, 1, OCT, NOV)];
            let fails = |r: RelayId, _| (r.0 == 1).then_some(Kind::Inconsistent);
            let mut ladder = Ladder::default();
            let got = run_for(DAY_STEPS, &relays, 100, Some(&mut ladder), fails, || 0);
            let mut want: Vec<(u64, u32, u64)> =
                at.into_iter().zip(months).map(|(s, m)| (s, 1, m)).collect();
            want.insert(1, (0, 2, OCT));
            assert_eq!(got.asked, want);
        }
    }

    // Property (#2513): a relay that fails the check of one window finishes its other windows first; the failed one is
    // asked again when none is left, each time after its own wait, which the covered windows do not shorten; the cursor
    // stays above it until a session covers it, so nothing is lost. Two failed windows take turns: the one that fails
    // for good does not hold the other. Source of truth: docs/spec/collect.md#history-wait; the violation wait by hand
    // (15 min doubling), the plan's steps of 30 s, one session of a relay at each.
    #[test]
    fn failed_window_after_the_others() {
        let october = Window {
            t_from: OCT,
            t_to: NOV,
        };
        let relay = month_relay(1, 0, JUL, NOV);
        let left_of = |r: &Relay| {
            let input = Inputs {
                clock: NOW,
                since: 0,
                relays: Vec::new(),
                open: Vec::new(),
                credit: 1,
                ways: Ways::free(1),
                nip77: true,
                wanted_start: 1_000_000,
                memory: u64::MAX,
                floor: 0,
                density: Vec::new(),
            };
            plan::left(r, &input)
        };
        // October fails 4 times: after the 3 other months at 990 s, then 30 min, 1 h and 2 h after each time.
        let want = [
            (0, 1, OCT),
            (900, 1, SEP),
            (930, 1, AUG),
            (960, 1, JUL),
            (990, 1, OCT),
            (2_790, 1, OCT),
            (6_390, 1, OCT),
            (13_590, 1, OCT),
        ];
        for (steps, sessions, cursor, left) in
            [(60, 5, NOV, Some(october)), (DAY_STEPS, 8, OCT, None)]
        {
            let failed = Cell::new(0);
            let kind = |_, w: Window| {
                (w == october && failed.replace(failed.get() + 1) < 4).then_some(Kind::Inconsistent)
            };
            let mut ladder = Ladder::default();
            let relays = std::slice::from_ref(&relay);
            let got = run_for(steps, relays, 100, Some(&mut ladder), kind, || 0);
            assert_eq!(got.asked, want[..sessions]);
            assert_eq!(got.relays[0].cursor, Some(cursor));
            assert_eq!(left_of(&got.relays[0]), left);
        }

        // October always fails, September once: its second session comes before the third of October.
        let failed = Cell::new(0);
        let kind = |_, w: Window| {
            (w == october || failed.replace(failed.get() + 1) < 1).then_some(Kind::Violation)
        };
        let mut ladder = Ladder::default();
        let relays = [month_relay(1, 0, SEP, NOV)];
        let got = run_for(STEPS, &relays, 100, Some(&mut ladder), kind, || 0);
        let want = [
            (0, 1, OCT),
            (900, 1, SEP),
            (2_700, 1, OCT),
            (6_300, 1, SEP),
            (6_330, 1, OCT),
        ];
        assert_eq!(got.asked, want);
        // A relay that leaves the registry loses its failed windows too.
        assert!(ladder.failed_above(RelayId(1), MONTH_OF_SEP, NOV));
        ladder.retain(|_| false);
        assert!(!ladder.failed_above(RelayId(1), MONTH_OF_SEP, NOV));
    }

    // Property: a NIP-77 relay whose `refused_size` window always fails its paged walk finishes its older months first:
    // the failed window is a failed one like any, also when the session asked it by another method than that of the
    // class. It is asked again after them, by its own wait, 7 times in 24 h. Source of truth:
    // docs/spec/collect.md#history-wait ("a relay that fails one window finishes all others"), #history-asks (the paged
    // `REQ`); the violation wait by hand (15 min doubling), the plan's steps of 30 s, one session of the relay at each.
    #[test]
    fn failed_paged_walk_of_a_nip77_relay() {
        let mut relay = month_relay(1, 0, JUL, NOV);
        relay.class = Class::Nip77;
        relay.refused = vec![plan::Refused {
            status: Status::RefusedSize,
            top: NOV,
            started_ms: 0,
        }];
        let kind = |_, w: Window| (w.t_from == OCT).then_some(Kind::Violation);
        let mut ladder = Ladder::default();
        let relays = std::slice::from_ref(&relay);
        let got = run_for(DAY_STEPS, relays, 100, Some(&mut ladder), kind, || 0);
        let older = [(900, 1, SEP), (930, 1, AUG), (960, 1, JUL)];
        let october = [0, 990, 2_790, 6_390, 13_590, 27_990, 56_790].map(|s| (s, 1, OCT));
        let mut want = vec![october[0]];
        want.extend(older);
        want.extend(&october[1..]);
        assert_eq!(got.asked, want);
    }

    // Property: a window that failed under one class is a window as any other once the class of the relay
    // changed: the new method asks it at once, before the older months, and the cursor passes it. The violation run and
    // its wait stay: 3 failures give 1 h. Source of truth: docs/spec/collect.md#history-wait; the wait by hand.
    #[test]
    fn failed_windows_go_with_the_class() {
        let october = Window {
            t_from: OCT,
            t_to: NOV,
        };
        let id = RelayId(1);
        let mut ladder = Ladder::default();
        for _ in 0..3 {
            let of = Of::History(Class::Nip77, october);
            let end = violate(NOW * 1_000, 0);
            ladder.end(id, End { of, ..end });
        }
        let turn = |ladder: &mut Ladder, class: Class| {
            let input = Inputs {
                clock: NOW,
                since: 0,
                relays: Vec::new(),
                open: Vec::new(),
                credit: 1,
                ways: Ways::free(1),
                nip77: true,
                wanted_start: 1_000_000,
                memory: u64::MAX,
                floor: 0,
                density: Vec::new(),
            };
            let mut relay = month_relay(1, 0, JUL, NOV);
            relay.class = class;
            ladder.turn(&mut relay, &input, NOW * 1_000);
            plan::left(&relay, &input).unwrap().t_to
        };
        assert_eq!(turn(&mut ladder, Class::Nip77), OCT);
        assert!(ladder.failed_above(id, MONTH_OF_SEP, NOV));
        assert_eq!(turn(&mut ladder, Class::Paged), NOV);
        assert!(!ladder.failed_above(id, MONTH_OF_SEP, NOV));
        let over = (NOW + 3_600) * 1_000;
        assert!(ladder.waits(id, over - 1) && !ladder.waits(id, over));
    }

    const MONTH_OF_SEP: Window = Window {
        t_from: SEP,
        t_to: OCT,
    };

    // Property: an `ok` revisit ends no violation of history, so the third failed month waits 1 h, and leaves a failed
    // window that goes on below it a failed one, but not one that it covers whole; it ends the violations of the revisits,
    // the failures, and all of a relay whose history failed nothing. Source of truth: docs/spec/collect.md#history-wait;
    // the waits by hand (15 min doubling).
    #[test]
    fn revisits_beside_failed_months() {
        let window = |t_from, t_to| Window { t_from, t_to };
        let revisit = window(NOV - 2 * DAY, NOV);
        let (id, at) = (RelayId(1), NOW * 1_000);
        let mut ladder = Ladder::default();
        let month = |w| End {
            of: Of::History(Class::Nip77, w),
            ..violate(at, 0)
        };
        let ok = End {
            of: Of::Revisit(revisit),
            ..cover(at)
        };
        let bad = End {
            of: Of::Revisit(window(NOV, NOV)),
            ..violate(at, 0)
        };
        // The end of the wait that `end` gives, after its first `n` − 1 of the run.
        let waits = |ladder: &mut Ladder, end: End, n: u32| {
            ladder.end(id, end);
            let over = at + ms(retry::violation(n, 0));
            assert!(ladder.waits(id, over - 1) && !ladder.waits(id, over), "{n}");
        };
        waits(&mut ladder, month(window(OCT, NOV)), 1);
        ladder.end(id, ok);
        assert!(ladder.failed_above(id, MONTH_OF_SEP, NOV));
        waits(&mut ladder, month(MONTH_OF_SEP), 2);
        ladder.end(id, ok);
        waits(&mut ladder, bad, 3);
        ladder.end(id, fail(at, 0));
        ladder.end(id, ok);
        assert_eq!(ladder.failures(id), 0);
        waits(&mut ladder, month(window(AUG, SEP)), 3);
        ladder.end(id, cover(at));
        assert!(!ladder.waits(id, at));

        // The failed window lies in the last 48 h.
        waits(&mut ladder, month(window(NOV - DAY, NOV)), 1);
        ladder.end(id, ok);
        assert!(!ladder.failed_above(id, window(OCT, NOV - DAY), NOV));
        ladder.end(id, cover(at));
        waits(&mut ladder, bad, 1);
        waits(&mut ladder, bad, 2);
        ladder.end(id, ok);
        assert!(!ladder.waits(id, at));
        waits(&mut ladder, bad, 1);
    }

    // Property: after 12 failures and 3 violations a covering session ends both runs: the relay is in the plan's
    // relays at once and gets its session, and its next failure waits 2 s and its next violation 15 min, the first
    // steps. Each wait ends at its exact millisecond. Source of truth: docs/spec/collect.md#history-wait ("Only a
    // history session of the relay that covers a window ends both runs"), #backoff (the first steps of both waits).
    #[test]
    fn relay_returns() {
        let a = RelayId(1);
        let mut ladder = Ladder::default();
        let mut at = NOW * 1_000;
        for n in 1..=12 {
            ladder.end(a, fail(at, 0));
            let wait = ms(retry::failure(
                n,
                Duration::from_millis(at - NOW * 1_000),
                0,
            ));
            assert!(
                ladder.waits(a, at + wait - 1) && !ladder.waits(a, at + wait),
                "failure {n}"
            );
            at += wait;
        }
        for n in 1..=3 {
            ladder.end(a, violate(at, 0));
            let wait = ms(retry::violation(n, 0));
            assert!(
                ladder.waits(a, at + wait - 1) && !ladder.waits(a, at + wait),
                "violation {n}"
            );
            at += wait;
        }
        assert!(!ladder.waits(a, at));
        ladder.end(a, cover(at));
        assert!(!ladder.waits(a, at));

        let relay = month_relay(1, 0, SEP, OCT);
        let clock = at / 1_000;
        let mut planned = vec![relay];
        planned.retain(|r| !ladder.waits(r.id, clock * 1_000));
        let input = Inputs {
            clock,
            since: 0,
            relays: planned,
            open: Vec::new(),
            credit: 1,
            ways: Ways::free(1),
            nip77: true,
            wanted_start: 1_000_000,
            memory: u64::MAX,
            floor: 0,
            density: Vec::new(),
        };
        assert!(
            plan::next(&input)
                .iter()
                .any(|s| matches!(s, Assign::History { relay, .. } if *relay == a))
        );

        ladder.end(a, fail(at, 0));
        assert!(ladder.waits(a, at + 1_999) && !ladder.waits(a, at + 2_000));
        ladder.end(a, cover(at + 2_000));
        ladder.end(a, violate(at + 2_000, 0));
        assert!(ladder.waits(a, at + 2_000 + 899_999) && !ladder.waits(a, at + 2_000 + 900_000));
    }

    // Property (the time limits at their edges): the wait of the failure run is the first-hour ladder up to 1 h less
    // 1 ms after the first failure, 1 h from 1 h, and 6 h from 24 h; the violation wait stops at 24 h; a spread past
    // ±20% is clamped. Source of truth: docs/spec/collect.md#backoff, the ladder table, written out here in seconds.
    #[test]
    fn ladder_edges() {
        let a = RelayId(1);
        let t0 = NOW * 1_000;
        let wait_after = |gaps: &[u64]| {
            let mut ladder = Ladder::default();
            let mut at = t0;
            ladder.end(a, fail(at, 0));
            for g in gaps {
                at += g;
                ladder.end(a, fail(at, 0));
            }
            let mut probe = at;
            while ladder.waits(a, probe) {
                probe += 1_000;
            }
            (probe - at) / 1_000
        };
        // 10 failures in the first hour: 2 s doubled up to 15 min.
        let first_hour = [60_000; 9];
        assert_eq!(wait_after(&first_hour), 900);
        assert_eq!(wait_after(&[3_599_999]), 4);
        assert_eq!(wait_after(&[3_600_000]), 3_600);
        assert_eq!(wait_after(&[86_399_999]), 3_600);
        assert_eq!(wait_after(&[86_400_000]), 21_600);

        let mut ladder = Ladder::default();
        let mut at = t0;
        for _ in 0..12 {
            ladder.end(a, violate(at, 1_000));
            at += 200_000_000;
        }
        let last = at - 200_000_000;
        assert!(ladder.waits(a, last + 103_679_999) && !ladder.waits(a, last + 103_680_000));
    }

    // Property (hostile): a relay that never covers a window never ends its run: failing at the end of each wait for
    // 30 days, its wait is 6 h ±20% from the second day on, never the 2 s of a new run; a relay that alternates
    // failures and violations keeps both runs, and waits by the later of the two; a relay that alternates failures
    // and covered windows waits 2 s each time. Source of truth: docs/spec/collect.md#history-wait.
    #[test]
    fn hostile_relays() {
        let a = RelayId(1);
        let t0 = NOW * 1_000;
        let mut ladder = Ladder::default();
        let mut rng = 7;
        let mut at = t0;
        while at < t0 + 30 * DAY * 1_000 {
            let spread = i32::try_from(draw(&mut rng) % 401).unwrap() - 200;
            ladder.end(a, fail(at, spread));
            let mut wait = 1_000;
            while ladder.waits(a, at + wait) {
                wait += 1_000;
            }
            if at >= t0 + DAY * 1_000 {
                assert!(
                    (17_280_000..=25_920_000).contains(&wait),
                    "{wait} ms at day {}",
                    (at - t0) / 86_400_000
                );
            }
            at += wait;
        }

        let mut ladder = Ladder::default();
        ladder.end(a, fail(t0, 0));
        ladder.end(a, violate(t0 + 2_000, 0));
        ladder.end(a, fail(t0 + 902_000, 0));
        // Failure 2 at 902 s: 4 s; violation 1 ended at 902 s: the failure wait is the later.
        assert!(ladder.waits(a, t0 + 905_999) && !ladder.waits(a, t0 + 906_000));
        ladder.end(a, violate(t0 + 906_000, 0));
        // Violation 2: 30 min.
        assert!(
            ladder.waits(a, t0 + 906_000 + 1_799_999) && !ladder.waits(a, t0 + 906_000 + 1_800_000)
        );

        let mut ladder = Ladder::default();
        for i in 0..100 {
            let at = t0 + i * 10_000;
            ladder.end(a, fail(at, 0));
            assert!(ladder.waits(a, at + 1_999) && !ladder.waits(a, at + 2_000));
            ladder.end(a, cover(at + 5_000));
        }

        // A clock that goes back: the wait already given still holds.
        let mut ladder = Ladder::default();
        ladder.end(a, violate(t0, 0));
        ladder.end(a, fail(t0 - 3_600_000, 0));
        assert!(ladder.waits(a, t0 + 899_999));
    }

    // Property (the races): after a restart (a new ladder: the runs are in RAM) a waiting relay is in the plan at
    // once, and its next failure waits 2 s. A relay that leaves the registry during its wait loses its runs and
    // starts again with none; the end of a session that ran while it left is dropped at the next step when it is
    // still out, and kept when it came back first. A class change during the wait keeps the wait.
    // Source of truth: docs/spec/collect.md#history-wait ("per relay and in RAM"), issue #1437 ("A relay that leaves
    // the registry loses its entry").
    #[test]
    fn restart_and_registry_change() {
        let (a, b) = (RelayId(1), RelayId(2));
        let t0 = NOW * 1_000;
        let mut ladder = Ladder::default();
        for i in 0..5 {
            ladder.end(a, violate(t0 + i, 0));
        }
        assert!(ladder.waits(a, t0 + 3_600_000));

        let mut restarted = Ladder::default();
        assert!(!restarted.waits(a, t0 + 1));
        restarted.end(a, fail(t0 + 1, 0));
        assert!(!restarted.waits(a, t0 + 2_001));

        ladder.end(b, fail(t0, 0));
        ladder.retain(|id| id != a);
        assert!(!ladder.waits(a, t0 + 1), "a left: its runs are gone");
        assert!(ladder.waits(b, t0 + 1), "b stays");
        ladder.end(a, fail(t0 + 1, 0));
        assert!(!ladder.waits(a, t0 + 2_001), "back: a new run");

        // The end of a session that ran while `a` left.
        ladder.end(a, violate(t0 + 3_000, 0));
        ladder.retain(|id| id != a);
        assert!(!ladder.waits(a, t0 + 3_001));
        ladder.end(a, violate(t0 + 4_000, 0));
        ladder.retain(|_| true);
        assert!(
            ladder.waits(a, t0 + 4_001),
            "it came back first: the wait holds"
        );

        // The class of a waiting relay changes: the plan still leaves it out.
        let mut relay = month_relay(1, 0, SEP, OCT);
        relay.class = Class::Nip77;
        let mut planned = vec![relay];
        planned.retain(|r| !ladder.waits(r.id, t0 + 5_000));
        assert!(planned.is_empty());
    }

    type Ended = (u64, Kind, i32);

    /// The model: every end folded again from the start, by kind, with `core::retry`. The run of a relay is its ends
    /// since its last covering end or its last registry leave; it is out while `at + wait` of a failure or violation
    /// of that run is in the future.
    #[derive(Default)]
    struct Model {
        /// Each end as (time, kind, spread), or `None` for a registry leave.
        log: Vec<(RelayId, Option<Ended>)>,
    }

    impl Model {
        fn run(&self, relay: RelayId) -> Vec<Ended> {
            self.log
                .iter()
                .filter(|(r, _)| *r == relay)
                .rev()
                .map_while(|(_, e)| {
                    e.filter(|(_, k, _)| {
                        !matches!(
                            k,
                            Kind::Ok
                                | Kind::Saturated
                                | Kind::UnservedBelow
                                | Kind::PartialLost
                                | Kind::PartialRefused
                                | Kind::PartialNoCredit
                        )
                    })
                })
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect()
        }

        fn failures(&self, relay: RelayId) -> Vec<Ended> {
            let mut run = self.run(relay);
            run.retain(|(_, k, _)| {
                matches!(
                    k,
                    Kind::Dial | Kind::Lost | Kind::Silence | Kind::Closed | Kind::OwnUnsent
                )
            });
            run
        }

        fn until(&self, relay: RelayId) -> u64 {
            let (run, failures) = (self.run(relay), self.failures(relay));
            let violations = run.iter().filter(|(_, k, _)| {
                matches!(
                    k,
                    Kind::Violation | Kind::UnservedAbove | Kind::Inconsistent
                )
            });
            let first = failures.first().map_or(0, |f| f.0);
            let by_failure = failures.iter().zip(1..).map(|((at, _, s), n)| {
                at + ms(retry::failure(
                    n,
                    Duration::from_millis(at.saturating_sub(first)),
                    *s,
                ))
            });
            let by_violation = violations
                .zip(1..)
                .map(|((at, _, s), n)| at + ms(retry::violation(n, *s)));
            by_failure.chain(by_violation).max().unwrap_or(0)
        }
    }

    /// The clock steps of the proptest: inside a wait, across the first hour, across a day.
    const GAPS_MS: [u64; 10] = [
        0, 1, 999, 2_000, 30_000, 900_000, 3_600_000, 3_600_001, 21_600_000, 86_400_000,
    ];

    proptest! {
        // Property: over random ends of 3 relays (every kind of #history-wait), registry leaves and clock steps that
        // cross 1 h and 24 h of a run, a relay waits exactly while a wait of the model runs, checked at each step and
        // at the last millisecond of the model's wait and the one after, and has the failures of the model. No failure:
        // `ok`, `refused`, `no_credit`, `violation`, unserved ids, an `unsent` id of another holder, a stop, a live
        // recovery. Hostile: a run of only failures and violations never ends, however long. Source of truth:
        // docs/spec/collect.md#history-wait; the model folds the ends again with `core::retry` (the waits of
        // docs/spec/collect.md#backoff).
        #[test]
        fn waits_match_retry(
            events in prop::collection::vec(
                (0..GAPS_MS.len(), 0..30_000u64, 1..=3u32, 0..KINDS.len() + 1, -300..300i32),
                1..200,
            ),
        ) {
            let mut ladder = Ladder::default();
            let mut model = Model::default();
            let mut at = NOW * 1_000;
            for (gap, jitter, relay, kind, spread) in events {
                at += GAPS_MS[gap] + jitter;
                let relay = RelayId(relay);
                if kind == KINDS.len() {
                    ladder.retain(|id| id != relay);
                    model.log.push((relay, None));
                } else if let Some(end) = end_of(KINDS[kind], at, spread) {
                    ladder.end(relay, end);
                    model.log.push((relay, Some((at, KINDS[kind], spread))));
                }
                for r in (1..=3).map(RelayId) {
                    let until = model.until(r);
                    prop_assert_eq!(ladder.waits(r, at), at < until, "{:?} at {}", r, at);
                    let failures = usize::try_from(ladder.failures(r)).unwrap();
                    prop_assert_eq!(failures, model.failures(r).len(), "{:?} at {}", r, at);
                    if until > at {
                        prop_assert!(ladder.waits(r, until - 1) && !ladder.waits(r, until), "{:?}", r);
                    }
                }
            }
        }
    }
}
