//! One step of the history plan (docs/spec/collect.md#scheduler, #limits): from a snapshot of the relays and the credit,
//! the history sessions to start. No I/O and no clock of its own: the role reads the inputs, calls `next` and starts the
//! sessions in order.
//!
//! What history still asks a relay is `left` alone (docs/spec/collect.md#history-asks): `next` takes each range from
//! it, and a relay that it gives nothing is done. How many months of it a session asks is `Range`.

use std::collections::{BTreeSet, HashSet};

use bigbrotr_core::session::Status;
use bigbrotr_core::time::Partition;
use bigbrotr_core::{Class, RelayId, Window};
use bigbrotr_store::alias::Registry;
use bigbrotr_store::coverage::Refused;
use bigbrotr_store::pg::rows::endpoint::Step1;
use bigbrotr_store::pg::{RelayEndpoint, State};

use super::range::Range;
use super::ways::Ways;

/// A NIP-77 session asks no second younger than this, twice the 300 s that strfry keeps an ephemeral event and lists it
/// (docs/spec/collect.md#settled-top; start value).
const SETTLED_TOP_S: u64 = 600;

/// One relay as the plan sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Relay {
    pub(crate) id: RelayId,
    pub(crate) class: Class,
    /// The top of its first history session, where its range ends (`History::top`). `None` before that session: history
    /// starts at the clock.
    pub(crate) top: Option<u64>,
    /// Bytes this relay served in the last 24 h.
    pub(crate) served: u64,
    /// `wanted` has room for a NIP-77 session of it (`share::starts`).
    pub(crate) room: bool,
    /// `relay_status.depth_limit`: no history below it until the next probe.
    pub(crate) depth_limit: Option<u64>,
    /// The written windows of its closed `req` and `neg` sessions. A written window is exactly what the session
    /// covers (docs/spec/collect.md#sessions), so none of it is asked again.
    pub(crate) covered: Vec<Window>,
    /// The highest top that a revisit covered.
    pub(crate) revisited: Option<u64>,
    /// `relay_status.broad_filters_refused` is true: the relay gets no paged `REQ` walk (docs/spec/collect.md#class).
    pub(crate) broad_filters: bool,
    /// `relay_status.probed_at`, Unix milliseconds: a refused window that started before it is asked once more.
    pub(crate) probed_at: Option<i64>,
    /// Its history sessions that ended `refused_age`, `refused_auth` or `refused_size`.
    pub(crate) refused: Vec<Refused>,
    /// The asked windows `[since, t_to)` of its closed live recoveries: history asks them too
    /// (docs/spec/collect.md#recovery-windows).
    pub(crate) recovered: Vec<Window>,
    /// How far its next range goes.
    pub(crate) range: Range,
    /// False for a path relay whose history the reference of its endpoint walks (`walked_by_reference`).
    pub(crate) walks_history: bool,
}

/// A snapshot of what the plan reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Inputs {
    /// Now, Unix seconds.
    pub(crate) clock: u64,
    /// `[collect] since` as a `created_at`; 0 for `"all"`.
    pub(crate) since: u64,
    pub(crate) relays: Vec<Relay>,
    /// The relays with a history session, also one that waits for its local set: a relay has one at a time.
    pub(crate) busy: HashSet<RelayId>,
    /// The history credit of the governor; at 0 no history session starts (docs/spec/flow.md#governor).
    pub(crate) credit: u64,
    /// The relays that a session can start on now, and the free places of the history pool: a relay whose session would
    /// wait for a new connection gets none.
    pub(crate) ways: Ways,
    /// New NIP-77 sessions may start: the governor's `neg` is `may_start` (docs/spec/flow.md#neg). With `false` a
    /// NIP-77 relay gets only the paged `REQ` of the top of a `refused_size` window, which adds no `wanted` row.
    pub(crate) nip77: bool,
}

/// A history session to start: `relay` on `window`, by the method of `class`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Start {
    pub(crate) relay: RelayId,
    pub(crate) window: Window,
    pub(crate) class: Class,
}

/// The next step of the plan. Credit goes first to the relays in a visit, then to the others, each in order of bytes
/// served in 24 h, fewest first (rule 3), to a relay that a session can start on now (`Ways::fits`); each relay gets the
/// newest part of what `left` gives it, as long as its `Range`. No relay waits for the range of another. A NIP-77 relay
/// without the broad-filters flag gets a window whose top is the top of a `refused_size` window by paged `REQ`, one month
/// of it (docs/spec/collect.md#history-asks), also while new NIP-77 sessions are held (`Inputs::nip77`), when it gets no
/// other session.
pub(crate) fn next(inputs: &Inputs) -> Vec<Start> {
    if inputs.credit == 0 {
        return Vec::new();
    }
    let mut queue: Vec<&Relay> = inputs
        .relays
        .iter()
        .filter(|r| match r.class {
            Class::Live => false,
            Class::Nip77 => r.room,
            Class::Paged => true,
        })
        .filter(|r| !inputs.busy.contains(&r.id))
        .collect();
    queue.sort_by_key(|r| (!inputs.ways.visits(r.id), r.served, r.id));
    let mut ways = inputs.ways.clone();
    let mut starts = Vec::new();
    for relay in queue {
        if !ways.fits(relay.id) {
            continue;
        }
        let Some(gap) = left(relay, inputs) else {
            continue;
        };
        let by_req = relay.class == Class::Nip77
            && !relay.broad_filters
            && relay
                .refused
                .iter()
                .any(|r| r.status == Status::RefusedSize && r.top == gap.t_to);
        if relay.class == Class::Nip77 && !by_req && !inputs.nip77 {
            continue;
        }
        let (window, class) = if by_req {
            (Range::default().of(gap), Class::Paged)
        } else {
            (relay.range.of(gap), relay.class)
        };
        starts.push(Start {
            relay: relay.id,
            window,
            class,
        });
        ways.take(relay.id);
    }
    starts
}

/// What history still asks `relay`: the newest stretch that no covered window holds of what it asks (`asks`), whole
/// (docs/spec/collect.md#history-asks, #recovery-windows). `None`: the relay is done.
pub(crate) fn left(relay: &Relay, inputs: &Inputs) -> Option<Window> {
    gaps(&asks(relay, inputs), &relay.covered).pop()
}

/// The months of `created_at` that history asks, and those of them with no second left to ask. Each relay counts its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Months {
    pub(crate) all: usize,
    pub(crate) done: usize,
}

impl std::ops::AddAssign for Months {
    fn add_assign(&mut self, more: Months) {
        self.all += more.all;
        self.done += more.done;
    }
}

/// The months of `relay`, by the same rule as `left`.
pub(crate) fn months(relay: &Relay, inputs: &Inputs) -> Months {
    let asks = asks(relay, inputs);
    let of = |windows: &[Window]| -> BTreeSet<Partition> {
        windows.iter().flat_map(|w| w.months()).collect()
    };
    let (all, open) = (of(&asks).len(), of(&gaps(&asks, &relay.covered)).len());
    Months {
        all,
        done: all - open,
    }
}

/// What history asks `relay`, asked or not: its range and each of its recovery windows, sorted, each run that overlaps or
/// touches as one. The range goes from `top`, the start of its first history session, down to
/// `since`, the depth limit and the highest top of a refused window that stops history; a recovery window is clipped
/// to the same bottom and to the clock, and on a NIP-77 relay it waits until its end is settled (`newest`): asked up to
/// there, the rest would be one more session at each step. A `refused_auth` or `refused_size` window that started
/// before `probed_at` stops nothing: a new probe asks it once more. Nothing is asked of a relay that walks no history
/// (`Relay::walks_history`).
fn asks(relay: &Relay, inputs: &Inputs) -> Vec<Window> {
    if !relay.walks_history {
        return Vec::new();
    }
    let stop = relay
        .refused
        .iter()
        .filter(|r| stops(r, relay))
        .map(|r| r.top)
        .max()
        .unwrap_or(0);
    let bottom = inputs.since.max(relay.depth_limit.unwrap_or(0)).max(stop);
    let newest = newest(relay.class, inputs.clock);
    let range = Window {
        t_from: bottom,
        // Never above the clock.
        t_to: relay.top.map_or(newest, |t| t.min(newest)),
    };
    let settled = |w: &&Window| relay.class != Class::Nip77 || w.t_to <= newest;
    let recovered = relay.recovered.iter().filter(settled).map(|w| Window {
        t_from: w.t_from.max(bottom),
        t_to: w.t_to.min(newest),
    });
    merged(std::iter::once(range).chain(recovered))
}

/// The `active` path relays of `registry` whose history the reference of their endpoint walks
/// (docs/spec/collect.md#one-walk): step 1 of the alias test found the host catch-all below their parent path, and they
/// had no test of their own yet. One that a test left `active` is no copy, and walks. The reference is that of the alias
/// test (`alias::Registry`).
pub(crate) fn walked_by_reference(registry: &[RelayEndpoint]) -> HashSet<RelayId> {
    let references = Registry::new(registry);
    registry
        .iter()
        .filter(|r| r.relay.state == State::Active && r.alias.at_ms.is_none())
        .filter(|r| {
            let catch_all = r
                .row
                .as_ref()
                .is_some_and(|e| matches!(e.step1, Step1::CatchAll(_)));
            let reference = r.key.as_ref().and_then(|k| references.reference(k));
            catch_all && reference.is_some_and(|x| x.relay.id != r.relay.id)
        })
        .map(|r| r.relay.id)
        .collect()
}

/// A refused window stops history at and below its top: `refused_age` always; `refused_auth` from its start until the
/// next probe; `refused_size` so, on a relay with the broad-filters flag (docs/spec/collect.md#history-asks).
fn stops(r: &Refused, relay: &Relay) -> bool {
    let since_probe = relay.probed_at.is_none_or(|p| r.started_ms >= p);
    match r.status {
        Status::RefusedAge => true,
        Status::RefusedAuth => since_probe,
        Status::RefusedSize => since_probe && relay.broad_filters,
        _ => false,
    }
}

/// The top of the newest window that a session of a relay of `class` asks: the clock, and for NIP-77 the last settled
/// second before it (docs/spec/collect.md#settled-top).
pub(crate) fn newest(class: Class, clock: u64) -> u64 {
    match class {
        Class::Nip77 => clock.saturating_sub(SETTLED_TOP_S),
        Class::Paged | Class::Live => clock,
    }
}

/// Sorted, with each run of windows that overlap or touch as one; empty windows left out.
pub(super) fn merged(windows: impl Iterator<Item = Window>) -> Vec<Window> {
    let mut spans: Vec<Window> = windows.filter(|c| !c.is_empty()).collect();
    spans.sort_by_key(|c| c.t_from);
    let mut out: Vec<Window> = Vec::with_capacity(spans.len());
    for c in spans {
        match out.last_mut() {
            Some(m) if c.t_from <= m.t_to => m.t_to = m.t_to.max(c.t_to),
            _ => out.push(c),
        }
    }
    out
}

/// The stretches of `asked` that no covered window holds, the oldest first. History walks from the newest back
/// (docs/spec/collect.md#scheduler).
fn gaps(asked: &[Window], covered: &[Window]) -> Vec<Window> {
    let covered = merged(covered.iter().copied());
    let mut gaps = Vec::new();
    for part in asked {
        let mut at = part.t_from;
        let from = covered.partition_point(|c| c.t_to <= at);
        for c in covered[from..].iter().take_while(|c| c.t_from < part.t_to) {
            if at < c.t_from {
                gaps.push(Window {
                    t_from: at,
                    t_to: c.t_from,
                });
            }
            at = c.t_to;
        }
        if at < part.t_to {
            gaps.push(Window {
                t_from: at,
                t_to: part.t_to,
            });
        }
    }
    gaps
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashMap, HashSet};

    use bigbrotr_core::session::Status;
    use bigbrotr_core::{Class, RelayId, Window};
    use bigbrotr_net::actor::Fit;
    use bigbrotr_net::addr::Reach;
    use bigbrotr_store::pg::rows::endpoint::{Endpoint, Random, Scheme, Step1};
    use bigbrotr_store::pg::{
        AliasColumns, EndpointKey, Network, Registered, RelayEndpoint, State,
    };
    use proptest::prelude::*;

    use super::super::range::{End, Range, Ranges};
    use super::{
        Inputs, Months, Refused, Relay, Start, Ways, left, months, next, walked_by_reference,
    };

    const DAY: u64 = 86_400;
    /// 2026-12-15 12:00 UTC.
    const NOW: u64 = 1_797_336_000;
    /// 2026-12-01 and 2026-11-01 00:00 UTC.
    const DEC: u64 = 1_796_083_200;
    const NOV: u64 = 1_793_491_200;

    /// The start, the year and the month of the UTC month of `t`, counted day by day from 1970 with the Gregorian leap
    /// rule: written apart from the civil-date algorithm of the plan, so a month boundary is checked against a second
    /// source.
    fn calendar(t: u64) -> (u64, u64, u64) {
        let leap =
            |y: u64| y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400));
        let mut start = 0;
        let mut year = 1970;
        loop {
            for m in 1..=12 {
                let days = match m {
                    2 if leap(year) => 29,
                    2 => 28,
                    4 | 6 | 9 | 11 => 30,
                    _ => 31,
                };
                if t < start + days * DAY {
                    return (start, year, m);
                }
                start += days * DAY;
            }
            year += 1;
        }
    }

    /// The start of the UTC month of `t`.
    fn month_start(t: u64) -> u64 {
        calendar(t).0
    }

    /// 2020-01-01 00:00 UTC, the end of partition 0 (docs/spec/data.md#partitions).
    const Y2020: u64 = 1_577_836_800;

    /// The start of the scheduler month of `t`: 0 before 2020, as partition 0 holds every second there, else the UTC
    /// month of `month_start` (docs/spec/collect.md#scheduler, rule 2).
    fn plan_month(t: u64) -> u64 {
        if t < Y2020 { 0 } else { month_start(t) }
    }

    fn w(t_from: u64, t_to: u64) -> Window {
        Window { t_from, t_to }
    }

    fn relay(id: u32, class: Class, served: u64) -> Relay {
        Relay {
            id: RelayId(id),
            class,
            top: None,
            served,
            room: true,
            depth_limit: None,
            covered: Vec::new(),
            revisited: None,
            broad_filters: false,
            probed_at: None,
            refused: Vec::new(),
            recovered: Vec::new(),
            range: Range::default(),
            walks_history: true,
        }
    }

    fn inputs(relays: Vec<Relay>) -> Inputs {
        Inputs {
            clock: NOW,
            since: 0,
            relays,
            busy: HashSet::new(),
            credit: 1 << 30,
            ways: Ways::free(100),
            nip77: true,
        }
    }

    fn sessions(starts: &[Start]) -> Vec<(RelayId, Window)> {
        starts.iter().map(|s| (s.relay, s.window)).collect()
    }

    /// The seconds that history asks `r`, read from docs/spec/collect.md#history-asks and #recovery-windows, as windows
    /// that may overlap: its range, from the top of its first history session (with none, the clock) down to `since`,
    /// its depth limit and the top of each refused window that stops it, and each recovery window above that bottom, up
    /// to the clock. For NIP-77 the last 10 minutes are no part of it, nor a recovery window that ends in them. A
    /// refused window stops history: `refused_age` always, `refused_auth` when it started at or after `probed_at`,
    /// `refused_size` so on a relay with the broad-filters flag.
    fn asked_seconds(r: &Relay, inputs: &Inputs) -> Vec<Window> {
        let mut bottom = inputs.since.max(r.depth_limit.unwrap_or(0));
        for f in &r.refused {
            let after_probe = r.probed_at.is_none_or(|p| f.started_ms >= p);
            let stop = match f.status {
                Status::RefusedAge => true,
                Status::RefusedAuth => after_probe,
                Status::RefusedSize => after_probe && r.broad_filters,
                _ => false,
            };
            if stop {
                bottom = bottom.max(f.top);
            }
        }
        let neg = r.class == Class::Nip77;
        let end = inputs.clock - if neg { 600 } else { 0 };
        let top = r.top.unwrap_or(end).min(end);
        let mut out = vec![w(bottom, top)];
        for v in &r.recovered {
            if !neg || v.t_to <= end {
                out.push(w(v.t_from.max(bottom), v.t_to.min(end)));
            }
        }
        out.retain(|a| !a.is_empty());
        out
    }

    /// Whether history asks `r` any second that no covered window holds: a sweep over `asked_seconds`. None of a relay
    /// that walks no history (docs/spec/collect.md#one-walk).
    fn asks(r: &Relay, inputs: &Inputs) -> bool {
        r.walks_history
            && asked_seconds(r, inputs)
                .iter()
                .any(|a| !all_covered(&r.covered, a.t_from, a.t_to))
    }

    /// The union of `windows` holds every second of `[from, to)`: a sweep over the windows, not the merge of the plan.
    fn all_covered(windows: &[Window], from: u64, to: u64) -> bool {
        let mut at = from;
        while at < to {
            match windows
                .iter()
                .filter(|c| c.contains(at))
                .map(|c| c.t_to)
                .max()
            {
                Some(end) => at = end,
                None => return false,
            }
        }
        true
    }

    /// SplitMix64, the random source of the simulated runs: one proptest seed gives one run.
    fn draw(state: &mut u64) -> u64 {
        *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = *state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// The rules that every step must keep, read from docs/spec/collect.md#scheduler and #limits, checked on the
    /// sessions that `inputs` gave.
    fn check_step(inputs: &Inputs, starts: &[Start]) {
        let by_id: HashMap<RelayId, &Relay> = inputs.relays.iter().map(|r| (r.id, r)).collect();
        let mut started = HashSet::new();
        for Start {
            relay,
            window,
            class,
        } in starts
        {
            assert!(inputs.credit > 0, "a session at credit 0");
            let r = by_id[relay];
            assert!(r.walks_history, "history for {relay:?}, which walks none");
            let size_top = r
                .refused
                .iter()
                .any(|f| f.status == Status::RefusedSize && f.top == window.t_to);
            let by_req = r.class == Class::Nip77 && !r.broad_filters && size_top;
            if by_req {
                assert_eq!(*class, Class::Paged, "a refused_size window by NIP-77");
            } else {
                assert_eq!(*class, r.class);
            }
            assert!(
                inputs.nip77 || *class != Class::Nip77,
                "a NIP-77 session while they are held"
            );
            assert_ne!(r.class, Class::Live, "history for a live relay");
            assert!(
                r.class != Class::Nip77 || r.room,
                "NIP-77 credit with no room in `wanted`"
            );
            assert!(
                !inputs.busy.contains(relay) && started.insert(*relay),
                "two sessions of {relay:?}"
            );
            assert!(!window.is_empty());
            // A session of one month, but for a relay whose last ranges were answered whole.
            if by_req || r.range == Range::default() {
                assert_eq!(
                    plan_month(window.t_from),
                    plan_month(window.t_to - 1),
                    "{window:?} spans months"
                );
            }
            let asked = asked_seconds(r, inputs);
            // Each second, not one window of `asked`: a gap can span two recovery windows that overlap.
            assert!(
                all_covered(&asked, window.t_from, window.t_to),
                "{window:?} outside what history asks, {asked:?}"
            );
            for c in &r.covered {
                assert!(
                    c.is_empty() || c.t_to <= window.t_from || window.t_to <= c.t_from,
                    "{window:?} asks again the covered {c:?}"
                );
            }
            for a in asked.iter().filter(|a| a.t_to > window.t_to) {
                assert!(
                    all_covered(&r.covered, a.t_from.max(window.t_to), a.t_to),
                    "{window:?} is not the newest gap of {asked:?}"
                );
            }
        }
        assert!(started.len() <= inputs.ways.places());
        for r in &inputs.relays {
            assert_eq!(
                left(r, inputs).is_some(),
                asks(r, inputs),
                "`left` of {r:?} against the seconds left"
            );
        }
    }

    proptest! {
        // Property: over a simulated run (random relays, classes, coverage, tops, depth limits, `since`, credit, sessions
        // that end ok, interrupted or with a part of their window, a clock that crosses months), every step keeps the rules
        // of `check_step`: no window is asked that a closed session covered, a relay has one session at a time and each
        // asks its newest gap. While there is credit and a place, a relay with work and no session gets one, whatever the
        // others do. Source of truth: docs/spec/collect.md#scheduler, #sessions (a written window is covered), #limits.
        #[test]
        fn every_step_keeps_the_rules(
            seed in any::<u64>(),
            relays in 0..14_usize,
            start in 1_600_000_000_u64..2_400_000_000,
        ) {
            let mut rng = seed;
            let mut clock = start;
            let mut state: Vec<Relay> = (0..relays)
                .map(|i| {
                    let class = [Class::Nip77, Class::Paged, Class::Live][usize::try_from(draw(&mut rng) % 3).unwrap()];
                    let mut r = relay(u32::try_from(i).unwrap(), class, draw(&mut rng) % 4);
                    r.room = draw(&mut rng).is_multiple_of(2);
                    if draw(&mut rng).is_multiple_of(3) {
                        r.top = Some(clock - draw(&mut rng) % (400 * DAY));
                    }
                    if draw(&mut rng).is_multiple_of(4) {
                        r.depth_limit = Some(clock - draw(&mut rng) % (300 * DAY));
                    }
                    for _ in 0..draw(&mut rng) % 5 {
                        let to = clock - draw(&mut rng) % (500 * DAY);
                        r.covered.push(w(to.saturating_sub(draw(&mut rng) % (60 * DAY)), to));
                    }
                    r
                })
                .collect();
            let mut since = clock - draw(&mut rng) % (900 * DAY);
            let mut running: Vec<(RelayId, Window)> = Vec::new();
            for _ in 0..40 {
                let input = Inputs {
                    clock,
                    since,
                    relays: state.clone(),
                    busy: running.iter().map(|(r, _)| *r).collect(),
                    credit: if draw(&mut rng).is_multiple_of(8) { 0 } else { 1 << 30 },
                    ways: Ways::free(usize::try_from(draw(&mut rng) % 6).unwrap()),
                    nip77: !draw(&mut rng).is_multiple_of(4),
                };
                let starts = next(&input);
                check_step(&input, &starts);
                if input.credit > 0 && starts.len() < input.ways.places() {
                    let got: HashSet<RelayId> = starts.iter().map(|s| s.relay).collect();
                    for r in &input.relays {
                        let may = match r.class {
                            Class::Paged => true,
                            Class::Nip77 => r.room && input.nip77,
                            Class::Live => false,
                        };
                        let waits = may && asks(r, &input) && !input.busy.contains(&r.id);
                        prop_assert_eq!(waits, got.contains(&r.id), "{:?}", r);
                    }
                }
                running.extend(sessions(&starts));
                clock += draw(&mut rng) % 1_500 + if draw(&mut rng).is_multiple_of(10) { 20 * DAY } else { 0 };
                let mut still = Vec::new();
                for (id, win) in running.drain(..) {
                    if draw(&mut rng).is_multiple_of(2) {
                        still.push((id, win));
                        continue;
                    }
                    let r = state.iter_mut().find(|r| r.id == id).unwrap();
                    let written = match draw(&mut rng) % 3 {
                        0 => Some(win),
                        1 => Some(w(win.t_from + draw(&mut rng) % (win.t_to - win.t_from), win.t_to)),
                        _ => None,
                    };
                    if let Some(c) = written {
                        r.covered.push(c);
                        r.top.get_or_insert(c.t_to);
                    }
                }
                running = still;
                if draw(&mut rng).is_multiple_of(10) {
                    since = clock - draw(&mut rng) % (900 * DAY);
                }
            }
        }
    }

    // Property: a relay in its visit gets its next session before a relay that served fewer bytes; with nothing left to
    // ask, or out of its visit, it does not keep the place from that relay. Source of truth: docs/spec/collect.md#scheduler
    // rule 3 (one free place, the relay that gets it by hand). Restricted: one place.
    #[test]
    fn visit_goes_first() {
        let got = |rich: Reach, done: bool| {
            let mut first = relay(1, Class::Paged, 900);
            if done {
                first.covered = vec![w(0, NOW)];
            }
            let mut input = inputs(vec![first, relay(2, Class::Paged, 10)]);
            input.ways = Ways::new(1);
            input.ways.add(RelayId(1), rich, "a");
            input.ways.add(RelayId(2), Reach::Open, "b");
            let got: Vec<u32> = sessions(&next(&input)).iter().map(|(r, _)| r.0).collect();
            got
        };
        assert_eq!(got(Reach::Visit, false), [1]);
        assert_eq!(got(Reach::Visit, true), [2]);
        assert_eq!(got(Reach::Open, false), [2]);
    }

    // Property: each relay has its next range by itself: 90 relays, each at another month of 7 years and a half, get their
    // sessions in one step, each from its own top, and one that has a session gets no second. Source of truth:
    // docs/spec/collect.md#scheduler rule 2; the months from the day count of `calendar`.
    #[test]
    fn no_relay_waits_for_the_month_of_another() {
        let relays: Vec<Relay> = (0..90)
            .map(|n| Relay {
                top: Some(months_back(usize::try_from(n).unwrap()).t_to),
                ..relay(n, Class::Paged, 0)
            })
            .collect();
        let mut input = Inputs {
            clock: DEC + 31 * DAY,
            ..inputs(relays)
        };
        input.busy = HashSet::from([RelayId(4)]);
        let starts = next(&input);
        check_step(&input, &starts);
        let want: Vec<(RelayId, Window)> = (0..90)
            .filter(|&n| n != 4)
            .map(|n| (RelayId(n), months_back(usize::try_from(n).unwrap())))
            .collect();
        assert_eq!(sessions(&starts), want);
    }

    // Property: a relay whose session would wait for a new connection gets none, and each new connection of a host counts
    // for one relay of it: the relays past the last one get no session either. Source of truth:
    // docs/spec/collect.md#limits ("History sockets"), the relays by hand. Hostile: the relays that wait served the fewest
    // bytes, so they come first.
    #[test]
    fn no_session_for_a_relay_that_waits() {
        let mut input = inputs(
            (0..=4)
                .map(|n| relay(n, Class::Paged, u64::from(n)))
                .collect(),
        );
        input.ways = Ways::new(100);
        input.ways.add(RelayId(0), Reach::Wait, "one.host");
        for n in 1..=3 {
            input.ways.add(RelayId(n), Reach::Dial(2), "crowded.host");
        }
        input.ways.add(RelayId(4), Reach::Dial(9), "other.host");
        let started: Vec<u32> = sessions(&next(&input)).iter().map(|(r, _)| r.0).collect();
        assert_eq!(started, [1, 2, 4]);
    }

    // Property: credit goes in order of bytes served in 24 h, fewest first, up to the free slots; a relay with no room
    // in `wanted` gets no NIP-77 credit, a paged one still gets its walk; a live relay and credit 0 get nothing. Source
    // of truth: docs/spec/collect.md#scheduler rule 3 and #limits ("Ids without body", "Credit share").
    #[test]
    fn credit_to_poorest() {
        struct Case {
            name: &'static str,
            relays: Vec<(u32, Class, u64, bool)>,
            credit: u64,
            slots: usize,
            want: Vec<u32>,
        }
        let cases = [
            Case {
                name: "fewest bytes first",
                relays: vec![
                    (1, Class::Nip77, 900, true),
                    (2, Class::Paged, 10, true),
                    (3, Class::Nip77, 500, true),
                ],
                credit: 1,
                slots: 10,
                want: vec![2, 3, 1],
            },
            Case {
                name: "slots go to the poorest",
                relays: vec![
                    (1, Class::Nip77, 900, true),
                    (2, Class::Paged, 10, true),
                    (3, Class::Nip77, 500, true),
                ],
                credit: 1,
                slots: 2,
                want: vec![2, 3],
            },
            Case {
                name: "equal bytes: by relay id",
                relays: vec![(7, Class::Paged, 5, true), (3, Class::Paged, 5, true)],
                credit: 1,
                slots: 10,
                want: vec![3, 7],
            },
            Case {
                name: "no room in `wanted`: no NIP-77 credit",
                relays: vec![(1, Class::Nip77, 0, false), (2, Class::Nip77, 50, true)],
                credit: 1,
                slots: 10,
                want: vec![2],
            },
            Case {
                name: "wanted rows do not stop a paged walk",
                relays: vec![(1, Class::Paged, 0, false)],
                credit: 1,
                slots: 10,
                want: vec![1],
            },
            Case {
                name: "a live relay gets no history",
                relays: vec![(1, Class::Live, 0, true), (2, Class::Paged, 9, true)],
                credit: 1,
                slots: 10,
                want: vec![2],
            },
            Case {
                name: "credit 0",
                relays: vec![(1, Class::Paged, 0, true)],
                credit: 0,
                slots: 10,
                want: vec![],
            },
            Case {
                name: "no free slot",
                relays: vec![(1, Class::Paged, 0, true)],
                credit: 1,
                slots: 0,
                want: vec![],
            },
        ];
        for case in cases {
            let relays = case
                .relays
                .iter()
                .map(|&(id, class, served, room)| Relay {
                    room,
                    ..relay(id, class, served)
                })
                .collect();
            let input = Inputs {
                credit: case.credit,
                ways: Ways::free(case.slots),
                ..inputs(relays)
            };
            let steps = next(&input);
            check_step(&input, &steps);
            let got: Vec<u32> = sessions(&steps).iter().map(|(r, _)| r.0).collect();
            assert_eq!(got, case.want, "{}", case.name);
        }
    }

    // Property: history goes from the newest month back: a fresh relay asks from the clock down to the start of its
    // month; the next window is the newest gap below what its sessions covered; a depth limit, `since` and the top of
    // its first session bound it; when `since` moves back, only the gap below the covered months is asked.
    // Source of truth: docs/spec/collect.md#scheduler ("History walks from the most recent month back to since",
    // "Changes of since"), #spot-checks ("Depth limit").
    #[test]
    fn newest_gap_first() {
        let first = next(&inputs(vec![relay(1, Class::Nip77, 0)]));
        let start = |window, class| Start {
            relay: RelayId(1),
            window,
            class,
        };
        assert_eq!(first, [start(w(DEC, NOW - 600), Class::Nip77)]);

        // December and the top of November covered.
        let mut r = relay(1, Class::Paged, 0);
        r.top = Some(NOW);
        r.covered = vec![w(DEC, NOW), w(NOV + 20 * DAY, DEC)];
        let got = sessions(&next(&inputs(vec![r.clone()])));
        assert_eq!(got, vec![(RelayId(1), w(NOV, NOV + 20 * DAY))]);

        // A depth limit in November: the walk stops there.
        r.depth_limit = Some(NOV + 5 * DAY);
        let got = sessions(&next(&inputs(vec![r.clone()])));
        assert_eq!(got, vec![(RelayId(1), w(NOV + 5 * DAY, NOV + 20 * DAY))]);

        // Everything above the depth limit covered: nothing to ask.
        r.covered.push(w(NOV, NOV + 20 * DAY));
        assert_eq!(sessions(&next(&inputs(vec![r.clone()]))), vec![]);

        // `since` moved back below covered months: the first session began above them, so only the
        // gap from there down to them is asked.
        let mut r = relay(1, Class::Paged, 0);
        r.top = Some(NOV + 10 * DAY);
        r.covered = vec![w(NOV - 40 * DAY, NOV - 10 * DAY)];
        let input = Inputs {
            since: NOV - 60 * DAY,
            ..inputs(vec![r])
        };
        let steps = next(&input);
        check_step(&input, &steps);
        assert_eq!(sessions(&steps), vec![(RelayId(1), w(NOV, NOV + 10 * DAY))]);
    }

    // Property: hostile inputs end in a step that keeps every rule: reversed and overlapping covered windows, a top
    // past the clock, a depth limit above the top, `since` past the clock, one relay id twice. No panic, no loop, no session
    // outside its range.
    // Source of truth: the rules of `check_step`, read from docs/spec/collect.md#scheduler.
    #[test]
    fn hostile_inputs_keep_the_rules() {
        let mut odd = relay(1, Class::Paged, 0);
        odd.covered = vec![
            w(NOW, DEC),
            w(DEC, DEC),
            w(NOV, NOW - DAY),
            w(NOV + DAY, NOW - 2 * DAY),
            w(0, u64::MAX),
        ];
        let mut future = relay(2, Class::Nip77, 0);
        future.top = Some(u64::MAX);
        let mut upside = relay(3, Class::Paged, 1);
        upside.top = Some(NOV);
        upside.depth_limit = Some(DEC);
        let twice = relay(4, Class::Paged, 2);
        let base = inputs(vec![
            odd.clone(),
            future.clone(),
            upside,
            twice.clone(),
            twice,
        ]);

        let late = Inputs {
            since: NOW + DAY,
            ..base.clone()
        };
        for (name, input) in [("odd relays", base), ("since past the clock", late)] {
            let starts = next(&input);
            check_step(&input, &starts);
            let ids: Vec<u32> = sessions(&starts).iter().map(|(r, _)| r.0).collect();
            assert!(!ids.contains(&1) && !ids.contains(&3), "{name}: {ids:?}");
            assert!(
                ids.iter().filter(|&&i| i == 4).count() <= 1,
                "{name}: {ids:?}"
            );
        }
    }

    /// The one relay of `input` walked by the plan until it asks nothing more. Each session ends at once and covers what
    /// `answer` says, from its top down, with how the answer fit; the next range is that of `Ranges`. Every step keeps
    /// `check_step`. Returns the windows asked, in order.
    fn walk(mut input: Inputs, answer: impl Fn(Window) -> (Window, Fit)) -> Vec<Window> {
        let mut asked = Vec::new();
        let mut ranges = Ranges::default();
        for _ in 0..1_000 {
            let starts = next(&input);
            check_step(&input, &starts);
            let r = &mut input.relays[0];
            let Some(&(_, range)) = sessions(&starts).first() else {
                return asked;
            };
            asked.push(range);
            let (covered, fit) = answer(range);
            r.covered.push(covered);
            r.top.get_or_insert(range.t_to);
            let end = End {
                range,
                asked: covered,
                status: Status::Ok,
                fit,
                covered,
                holes: BTreeSet::new(),
            };
            ranges.end(r.id, end);
            r.range = ranges.of(r.id);
            input.clock += 600;
        }
        panic!("the walk did not end: {} windows", asked.len());
    }

    /// The month `n` months before the one that starts at `DEC`.
    fn months_back(n: usize) -> Window {
        let mut end = DEC + 31 * DAY;
        for _ in 0..n {
            end = month_start(end - 1);
        }
        w(month_start(end - 1), end)
    }

    /// A relay of the registry at `path` of `wss://<host>.test:<port>`, with the `endpoint` row that step 1 left for
    /// its parent path, `None` with no row. The key is written by hand: `parent` is `path` without its last segment.
    fn registered(
        id: u32,
        (host, port, parent, last): (i32, i32, &str, &str),
        state: State,
        step1: Option<Step1>,
    ) -> RelayEndpoint {
        let path = match last {
            "" => String::new(),
            last => format!("{parent}/{last}"),
        };
        let port_text = if port == 443 {
            String::new()
        } else {
            format!(":{port}")
        };
        let key = EndpointKey {
            host,
            scheme: Scheme::Wss,
            port,
            parent: parent.into(),
        };
        RelayEndpoint {
            relay: Registered {
                id: RelayId(id),
                url: format!("wss://h{host}.test{port_text}{path}"),
                network: Network::Clearnet,
                state,
                host: u32::try_from(host).unwrap(),
            },
            row: step1.map(|step1| Endpoint {
                host,
                scheme: key.scheme,
                port,
                parent: key.parent.clone(),
                step1,
                catch_all_at: None,
            }),
            key: Some(key),
            alias: AliasColumns::default(),
        }
    }

    fn catch_all() -> Option<Step1> {
        Some(Step1::CatchAll(Random {
            access: String::new(),
            event: true,
            doc_norm: None,
        }))
    }

    /// `relays` as the runner gives them to the plan with `registry` as its last read.
    fn walking(relays: &[Relay], registry: &[RelayEndpoint]) -> Inputs {
        let walked = walked_by_reference(registry);
        inputs(
            relays
                .iter()
                .map(|r| Relay {
                    walks_history: !walked.contains(&r.id),
                    ..r.clone()
                })
                .collect(),
        )
    }

    // Property: of 28 URLs of a catch-all endpoint the plan gives windows to the reference only, and nothing is left on
    // the other 27, so they count as done; with no row, with a row that has no result and with a host that routes by
    // path, all 28 walk. A path that its alias test left `active` walks too. The result of a parent path is of its relays alone, each scheme, host and port has a reference
    // of its own, and a relay with no key walks. Source of truth: docs/spec/collect.md#one-walk and
    // docs/spec/census.md#alias-test ("The reference of an endpoint"), by hand.
    #[test]
    fn one_walk_per_endpoint() {
        let names: Vec<String> = (0..28)
            .map(|i| {
                if i == 5 {
                    String::new()
                } else {
                    format!("p{i}")
                }
            })
            .collect();
        for (step1, walk) in [
            (catch_all(), vec![5]),
            (None, (0..28).collect()),
            (Some(Step1::NoResult), (0..28).collect()),
            (Some(Step1::ByPath), (0..28).collect::<Vec<u32>>()),
        ] {
            let registry: Vec<RelayEndpoint> = (0..28)
                .zip(&names)
                .map(|(i, name)| registered(i, (1, 443, "", name), State::Active, step1.clone()))
                .collect();
            let relays: Vec<Relay> = (0..28).map(|i| relay(i, Class::Paged, 0)).collect();
            let input = walking(&relays, &registry);
            let steps = next(&input);
            let got: Vec<u32> = sessions(&steps).iter().map(|(r, _)| r.0).collect();
            assert_eq!(got, walk, "{step1:?}");
            let left: Vec<u32> = input
                .relays
                .iter()
                .filter(|r| left(r, &input).is_some())
                .map(|r| r.id.0)
                .collect();
            assert_eq!(left, walk, "{step1:?}");
        }

        let mut no_key = registered(9, (1, 443, "", "z"), State::Active, catch_all());
        no_key.key = None;
        let registry = [
            // The host routes by path at its root and is catch-all below `/relay`: the root walks for `/relay/x`.
            registered(1, (1, 443, "", "a"), State::Active, Some(Step1::ByPath)),
            registered(2, (1, 443, "/relay", "x"), State::Active, catch_all()),
            registered(3, (1, 443, "", ""), State::Active, Some(Step1::ByPath)),
            // Another port and another host: the oldest `active` URL of each, as neither has an `active` root.
            registered(4, (1, 8443, "", "a"), State::Active, catch_all()),
            registered(5, (1, 8443, "", "b"), State::Active, catch_all()),
            registered(6, (2, 443, "", ""), State::Blocked, catch_all()),
            registered(7, (2, 443, "", "a"), State::Dormant, catch_all()),
            registered(8, (2, 443, "/b", "c"), State::Active, catch_all()),
            no_key,
        ];
        assert_eq!(
            walked_by_reference(&registry),
            HashSet::from([RelayId(2), RelayId(5)])
        );

        // The alias test of a path left it a relay of its own, as it does a real path of a haven: it walks.
        let mut tested = registry;
        tested[1].alias.at_ms = Some(1);
        assert_eq!(walked_by_reference(&tested), HashSet::from([RelayId(5)]));
    }

    // Property: the reference moves at the next step. While the root of a catch-all endpoint is `active` it alone walks.
    // Set `dormant`, the oldest `active` path walks, from its own top, and the other path does not; `active` again,
    // the root goes on from its top. A row that turns to "routes by path" makes every path walk from its own top.
    // Race: a session of a path that runs when the row says catch-all goes on, and its window stays open. Source of
    // truth: docs/spec/collect.md#one-walk, docs/spec/census.md#alias-test; the tops by hand.
    #[test]
    fn reference_moves() {
        let at = |id, days: u64| Relay {
            top: Some(DEC - days * DAY),
            ..relay(id, Class::Paged, 0)
        };
        // The paths are older than the root.
        let relays = [at(1, 10), at(2, 20), at(3, 5)];
        let registry = |root, step1: Option<Step1>| {
            [
                registered(1, (1, 443, "", "a"), State::Active, step1.clone()),
                registered(2, (1, 443, "", "b"), State::Active, step1.clone()),
                registered(3, (1, 443, "", ""), root, step1),
            ]
        };
        let own = |id, days: u64| (RelayId(id), w(NOV, DEC - days * DAY));
        // A relay that left `active` has no actor, so the plan does not get it.
        let step = |collected: &[Relay], root, step1| {
            let input = walking(collected, &registry(root, step1));
            let steps = next(&input);
            check_step(&input, &steps);
            sessions(&steps)
        };
        assert_eq!(step(&relays, State::Active, catch_all()), [own(3, 5)]);
        assert_eq!(
            step(&relays[..2], State::Dormant, catch_all()),
            [own(1, 10)]
        );
        assert_eq!(step(&relays, State::Active, catch_all()), [own(3, 5)]);
        assert_eq!(
            step(&relays, State::Active, Some(Step1::ByPath)),
            [own(1, 10), own(2, 20), own(3, 5)]
        );

        let running = Inputs {
            open: vec![Open {
                window: w(NOV, DEC),
                relays: vec![RelayId(2)],
                idle_since: 0,
            }],
            ..walking(&relays, &registry(State::Active, catch_all()))
        };
        let steps = next(&running);
        assert_eq!(sessions(&steps), [own(3, 5)]);
        assert_eq!(steps.len(), 1, "{steps:?}");
    }

    // Property: the month of the plan is a partition. Of 10,000 `created_at` values in [0, 2^33), the edges among them,
    // `month(t)` holds `t`; it is `[0, 2020-01-01)` below 2020 and the UTC month of the day count from 2020; every
    // second of it is in one partition of `events`. The month after partition 0 is 2020-01, so 2020-01's previous month
    // is partition 0. Source of truth: docs/spec/data.md#partitions, docs/spec/collect.md#scheduler rule 2; the months
    // from the day count of `calendar`, the partition by the rule of `store::writer::partition` written again here.
    #[test]
    fn partition_windows() {
        let edges = [
            0,
            1,
            946_684_800,
            Y2020 - 1,
            Y2020,
            1_582_934_399,
            1_582_934_400,
            1_583_020_799,
            1_583_020_800,
            2_208_988_799,
            2_208_988_800,
            (1 << 33) - 1,
        ];
        let mut rng = 1480;
        let values: Vec<u64> = edges
            .iter()
            .copied()
            .chain(std::iter::repeat_with(|| draw(&mut rng) % (1 << 33)))
            .take(10_000)
            .collect();
        for t in values {
            let m = month(t);
            assert!(m.contains(t), "{t}: {m:?}");
            if t < Y2020 {
                assert_eq!(m, w(0, Y2020), "{t}");
            } else {
                assert_eq!(m.t_from, month_start(t), "{t}");
                assert_eq!(month_start(m.t_to - 1), m.t_from, "{t}: {m:?} ends late");
                assert_eq!(month_start(m.t_to), m.t_to, "{t}: {m:?} ends early");
            }
            assert_eq!(partition(m.t_from), partition(m.t_to - 1), "{t}: {m:?}");
            assert_eq!(partition(m.t_from), partition(t), "{t}: {m:?}");
        }
        assert_eq!(
            month(1_582_934_400),
            w(1_580_515_200, 1_583_020_800),
            "2020-02"
        );
        assert_eq!(month(Y2020), w(Y2020, 1_580_515_200), "2020-01");
        assert_eq!(months(w(0, Y2020 + 1)).collect::<Vec<_>>(), vec![0, Y2020]);
        assert_eq!(months(w(5, Y2020)).collect::<Vec<_>>(), vec![0]);
    }

    // Property: with `since = "all"` a fresh relay at 2026-12-15 gets exactly 85 history sessions: 84 UTC months from
    // 2026-12 back to 2020-01, then `[0, 2020-01-01)`; their union is `[0, clock)` and each step keeps the rules.
    // Source of truth: docs/spec/collect.md#scheduler rule 2 ("85 months at 2026-12, not 684"); the count by hand: 7
    // years of 12 months and partition 0.
    #[test]
    fn bottom_in_85_windows() {
        let asked = walk(inputs(vec![relay(1, Class::Paged, 0)]));
        assert_eq!(asked.len(), 85, "{asked:?}");
        assert_eq!(asked[0], w(DEC, NOW));
        assert_eq!(asked.last(), Some(&w(0, Y2020)));
        assert!(all_covered(&asked, 0, NOW));
        let total: u64 = asked.iter().map(|a| a.t_to - a.t_from).sum();
        assert_eq!(total, NOW, "the windows overlap");
    }

    // Property (hostile bounds of partition 0): `since` 1999-06-01 gives `[since, 2020-01-01)`; a depth limit at
    // 2005-01-01 gives `[2005-01-01, 2020-01-01)`; at a clock in 2020-01, partition 0 is the previous month: a window
    // opens there between other windows of it, up to them, and no month of history is counted. Source of truth:
    // docs/spec/collect.md#scheduler rule 2, #spot-checks ("Depth limit"); the dates by hand: 1999-06-01 is 928,195,200
    // and 2005-01-01 is 1,104,537,600.
    #[test]
    fn overflow_edges() {
        let mut done = relay(1, Class::Paged, 0);
        done.top = Some(Y2020);
        done.covered = vec![w(Y2020, NOW)];

        let input = Inputs {
            since: 928_195_200,
            ..inputs(vec![done.clone()])
        };
        let steps = next(&input);
        check_step(&input, &steps);
        assert_eq!(sessions(&steps), vec![(RelayId(1), w(928_195_200, Y2020))]);

        let mut deep = done.clone();
        deep.depth_limit = Some(1_104_537_600);
        let input = inputs(vec![deep]);
        let steps = next(&input);
        check_step(&input, &steps);
        assert_eq!(
            sessions(&steps),
            vec![(RelayId(1), w(1_104_537_600, Y2020))]
        );

        let jan = Y2020 + 14 * DAY;
        let busy = |window, id| Open {
            window,
            relays: vec![RelayId(id)],
            idle_since: 0,
        };
        let mut low = relay(1, Class::Nip77, 0);
        low.top = Some(1_000_000_000);
        let input = Inputs {
            clock: jan,
            open: vec![
                busy(w(Y2020, Y2020 + 7 * DAY), 7),
                busy(w(1_100_000_000, Y2020), 8),
                busy(w(200_000_000, 300_000_000), 9),
            ],
            ..inputs(vec![low])
        };
        let steps = next(&input);
        let after = check_step(&input, &steps);
        assert_eq!(
            steps,
            vec![
                Assign::Open(w(300_000_000, 1_100_000_000)),
                Assign::History {
                    relay: RelayId(1),
                    window: w(300_000_000, 1_000_000_000),
                    class: Class::Nip77
                },
            ]
        );
        let worked: HashMap<Window, u64> = after.iter().map(|o| (*o, jan)).collect();
        assert_eq!(hot_months(&after, &worked, jan), BTreeSet::from([0, Y2020]));
    }

    // Property (the race of a stop in partition 0): a session of `[0, 2020-01-01)` stopped before it wrote a cover is
    // asked again whole at the next step, as after a restart; one stopped after it wrote
    // `[10^9, 2020-01-01)` gets `[0, 10^9)`; a relay covered down to `created_at` 0 gets nothing more. Source of truth:
    // docs/spec/collect.md#sessions (a written window is covered, nothing else), #scheduler ("History walks from the
    // most recent month back to since").
    #[test]
    fn partition_zero_after_a_stop() {
        let mut r = relay(1, Class::Paged, 0);
        r.top = Some(NOW);
        r.covered = vec![w(Y2020, NOW)];
        assert_eq!(
            sessions(&next(&inputs(vec![r.clone()]))),
            vec![(RelayId(1), w(0, Y2020))]
        );

        r.covered.push(w(1_000_000_000, Y2020));
        let input = inputs(vec![r.clone()]);
        let steps = next(&input);
        check_step(&input, &steps);
        assert_eq!(sessions(&steps), vec![(RelayId(1), w(0, 1_000_000_000))]);

        r.covered.push(w(0, 1_000_000_000));
        assert_eq!(sessions(&next(&inputs(vec![r]))), vec![]);
    }

    /// A simulated history run: each step runs the plan on `input`, keeps `check_step` and applies the steps. Each
    /// session ends at once, by `answer` (`None`: `ok`, its window written; else that refusal, nothing written), and
    /// the first one of a relay gives the top of its range. Then the clock moves on by
    /// `CLOSE_AFTER_S` and up to 1 h more, so each window of the step before closes.
    struct Run {
        input: Inputs,
        rng: u64,
    }

    impl Run {
        fn step(
            &mut self,
            answer: &dyn Fn(&Relay, Window, Class) -> Option<Status>,
        ) -> Vec<(RelayId, Window, Class)> {
            let steps = next(&self.input);
            check_step(&self.input, &steps);
            let clock = self.input.clock;
            let mut asked = Vec::new();
            for s in &steps {
                match s {
                    Assign::Close(c) => self.input.open.retain(|o| o.window != *c),
                    Assign::Open(n) => self.input.open.push(Open {
                        window: *n,
                        relays: Vec::new(),
                        idle_since: clock,
                    }),
                    Assign::History {
                        relay,
                        window,
                        class,
                    } => {
                        asked.push((*relay, *window, *class));
                        let r = self
                            .input
                            .relays
                            .iter_mut()
                            .find(|r| r.id == *relay)
                            .unwrap();
                        r.top.get_or_insert(window.t_to);
                        match answer(r, *window, *class) {
                            Some(status) => r.refused.push(Refused {
                                status,
                                top: window.t_to,
                                started_ms: i64::try_from(clock * 1000).unwrap(),
                            }),
                            None => r.covered.push(*window),
                        }
                        let o = self
                            .input
                            .open
                            .iter_mut()
                            .find(|o| {
                                o.window.t_from <= window.t_from && window.t_to <= o.window.t_to
                            })
                            .unwrap();
                        o.idle_since = clock;
                    }
                }
            }
            self.input.clock += CLOSE_AFTER_S + draw(&mut self.rng) % 3_600;
            asked
        }
    }

    proptest! {
        // Property (plan::refused_windows_stop): over 1,000 steps of the plan with a moving clock, six relays that each
        // refuse every window at or below a point of their own, one of each refusal (`refused_age`, `refused_auth`,
        // `refused_size`) with and without the broad-filters flag; `probed_at` moves every 100 steps. Per refused
        // window that stops history, while `probed_at` stays: no session at or below its top; and none above the top of
        // the first session. After each move of `probed_at`, a `refused_auth` window and a `refused_size` window of a
        // flagged relay are asked once more, and refused again; a `refused_age` window never. Without the flag a
        // `refused_size` window goes to paged `REQ` and is covered. A relay that `left` gives nothing gets no session
        // (`check_step`). Source of truth: docs/spec/collect.md#history-asks and #recovery-windows, read into
        // `asked_seconds`; the refusals of the simulated relays.
        #[test]
        fn refused_windows_stop(seed in any::<u64>(), start in 1_600_000_000_u64..2_100_000_000) {
            let mut rng = seed;
            let kinds = [Status::RefusedAge, Status::RefusedAuth, Status::RefusedSize];
            let mut points = HashMap::new();
            let relays: Vec<Relay> = (0..6_u32)
                .map(|i| {
                    let class = if draw(&mut rng).is_multiple_of(2) { Class::Nip77 } else { Class::Paged };
                    let status = kinds[usize::try_from(i % 3).unwrap()];
                    // A refused_size comes only from NIP-77.
                    let class = if status == Status::RefusedSize { Class::Nip77 } else { class };
                    points.insert(RelayId(i), (status, start - draw(&mut rng) % (200 * DAY)));
                    Relay {
                        broad_filters: i >= 3,
                        probed_at: Some(0),
                        ..relay(i, class, u64::from(i))
                    }
                })
                .collect();
            let since = start - 300 * DAY;
            let mut run = Run {
                input: Inputs { clock: start, since, ..inputs(relays) },
                rng: draw(&mut rng),
            };
            let answer = |r: &Relay, w: Window, class: Class| {
                let (status, point) = points[&r.id];
                // NIP-77 refuses the set for its size; a paged walk of the same window is served.
                (w.t_from <= point && !(status == Status::RefusedSize && class == Class::Paged)).then_some(status)
            };
            // The stopping windows of each relay when `probed_at` last moved, and the sessions at or below them since.
            let mut again: HashMap<RelayId, (u64, u32)> = HashMap::new();
            for n in 0..1_000 {
                if n % 100 == 99 {
                    for (id, (top, asked)) in again.drain() {
                        let (status, _) = points[&id];
                        let flagged = run.input.relays.iter().any(|r| r.id == id && r.broad_filters);
                        let reopened = status == Status::RefusedAuth || (status == Status::RefusedSize && flagged);
                        let want = u32::from(reopened);
                        prop_assert_eq!(asked, want, "{:?} {:?} below {} after a probe", id, status, top);
                    }
                    let at = i64::try_from(run.input.clock * 1000).unwrap();
                    for r in &mut run.input.relays {
                        r.probed_at = Some(at);
                        if let Some(top) = r.refused.iter().map(|f| f.top).max() {
                            again.insert(r.id, (top, 0));
                        }
                    }
                }
                let before = run.input.relays.clone();
                for (id, w, _) in run.step(&answer) {
                    let r = before.iter().find(|r| r.id == id).unwrap();
                    for f in &r.refused {
                        let stops = match f.status {
                            Status::RefusedAge => true,
                            Status::RefusedAuth => f.started_ms >= r.probed_at.unwrap(),
                            _ => r.broad_filters && f.started_ms >= r.probed_at.unwrap(),
                        };
                        prop_assert!(!stops || w.t_from >= f.top, "{:?} at or below the stop {:?}", w, f);
                    }
                    if let Some(top) = r.top {
                        prop_assert!(w.t_to <= top, "{:?} above the top {} of the first session", w, top);
                    }
                    if let Some((top, asked)) = again.get_mut(&id) && w.t_from < *top {
                        *asked += 1;
                    }
                }
            }
        }
    }

    /// One run of `plan::recovery_window_asked`, from one seed.
    fn recovery_run(seed: u64, start: u64) -> Result<(), TestCaseError> {
        let mut rng = seed;
        let since = start - 40 * DAY - draw(&mut rng) % (80 * DAY);
        let stop = since + draw(&mut rng) % (30 * DAY);
        let refused = |status, top| Refused {
            status,
            top,
            started_ms: 0,
        };
        let fresh = relay(0, Class::Paged, 0);
        let mut stopped = relay(1, Class::Nip77, 1);
        stopped.top = Some(start);
        stopped.covered = vec![w(stop, start)];
        stopped.refused = vec![refused(Status::RefusedAge, stop)];
        let first_top = start - draw(&mut rng) % (10 * DAY);
        let mut first = relay(2, Class::Paged, 2);
        first.top = Some(first_top);
        first.refused = vec![refused(Status::RefusedAuth, first_top)];
        let reached = start - draw(&mut rng) % (20 * DAY);
        let mut walked = relay(3, Class::Nip77, 3);
        walked.top = Some(start);
        walked.covered = vec![w(reached, start)];
        let mut run = Run {
            input: Inputs {
                clock: start,
                since,
                ..inputs(vec![fresh, stopped, first, walked])
            },
            rng: draw(&mut rng),
        };
        for _ in 0..1_000 {
            if draw(&mut rng).is_multiple_of(25) {
                let clock = run.input.clock;
                let at = usize::try_from(draw(&mut rng) % 4).unwrap();
                let r = &mut run.input.relays[at];
                let top = r.top.unwrap_or(clock);
                let low = r.refused.iter().map(|f| f.top).max().unwrap_or(since);
                // Above the top, across it, or across the highest stop and `since`.
                let (a, b) = match draw(&mut rng) % 3 {
                    0 => (top, clock),
                    1 => (top.saturating_sub(5 * DAY), clock),
                    _ => (low.saturating_sub(10 * DAY), low + 3 * DAY),
                };
                let from = a + draw(&mut rng) % (b.saturating_sub(a) / 2 + 1);
                let to = (from + 1 + draw(&mut rng) % (2 * DAY)).min(clock);
                r.recovered.push(w(from, to));
            }
            run.step(&|_, _, _| None);
        }
        // The run ends when the plan gives no step, not at the first step that asks nothing: a step that closes the
        // idle window of a relay's next gap asks that relay only at the step after it.
        let mut steps = 0;
        while !next(&run.input).is_empty() {
            run.step(&|_, _, _| None);
            steps += 1;
            prop_assert!(steps < 5_000, "the plan did not end");
        }
        for r in &run.input.relays {
            prop_assert_eq!(left(r, &run.input), None, "{:?}", r.id);
            let bottom = r
                .refused
                .iter()
                .map(|f| f.top)
                .max()
                .unwrap_or(0)
                .max(since);
            for v in &r.recovered {
                prop_assert!(
                    all_covered(&r.covered, v.t_from.max(bottom), v.t_to),
                    "{:?}: the recovery window {:?} above {} is not covered",
                    r.id,
                    v,
                    bottom
                );
            }
        }
        Ok(())
    }

    proptest! {
        // Property (plan::recovery_window_asked): over 1,000 steps of the plan with a moving clock, recovery windows
        // come at random steps above, across and below the top of the range and the stops of four relays: a fresh one,
        // one stopped by `refused_age` below what it covered, one whose first history session was refused, one that
        // covered some days and has no stop. No session asks a second outside the range and the recovery windows or one
        // that a closed session covered (`check_step`); once no window comes, the plan asks until `left` gives nothing,
        // and then each second of each recovery window at or above `since` and above the highest stop is covered.
        // `left` is none exactly when no second is left (`check_step`). Source of truth:
        // docs/spec/collect.md#recovery-windows and
        // #history-asks, read into `asked_seconds`; the windows that the test gave.
        #[test]
        fn recovery_window_asked(seed in any::<u64>(), start in 1_600_000_000_u64..2_100_000_000) {
            recovery_run(seed, start)?;
        }
    }

    // plan::nip77_asks_settled_seconds. Property: a NIP-77 relay is asked up to 10 minutes before the clock and a paged
    // one up to the clock; a recovery window that ends later waits, and is then asked whole in one session. A month
    // that ended 10 minutes ago or more is asked whole, one that ended a second later up to the settled second. Hostile:
    // a clock and a `since` inside those 10 minutes ask nothing. Source of truth: docs/spec/collect.md#settled-top, the
    // windows by hand.
    #[test]
    fn nip77_asks_settled_seconds() {
        let day = w(NOW - DAY, NOW);
        let fresh = |class| relay(1, class, 0);
        let at = |r: &Relay, clock, since| {
            let input = Inputs {
                clock,
                since,
                ..inputs(vec![r.clone()])
            };
            left(r, &input)
        };
        let settled = w(day.t_from, NOW - 600);
        assert_eq!(at(&fresh(Class::Nip77), NOW, day.t_from), Some(settled));
        assert_eq!(at(&fresh(Class::Paged), NOW, day.t_from), Some(day));
        assert_eq!(at(&fresh(Class::Nip77), NOW, NOW - 600), None);
        assert_eq!(at(&fresh(Class::Nip77), 599, 0), None);
        for (clock, end) in [(DEC + 599, DEC - 1), (DEC + 600, DEC)] {
            let asked = at(&fresh(Class::Nip77), clock, NOV);
            assert_eq!(asked, Some(w(NOV, end)), "{clock}");
        }
        let mut below = fresh(Class::Nip77);
        below.top = Some(DEC);
        below.covered = vec![w(DEC, NOW - 600)];
        assert_eq!(at(&below, NOW, NOV), Some(w(NOV, DEC)));

        let mut walked = fresh(Class::Nip77);
        walked.top = Some(day.t_from);
        walked.covered = vec![settled];
        let recovery = w(NOW - 900, NOW - 60);
        walked.recovered = vec![recovery];
        for wait in [0, 30, 539] {
            assert_eq!(at(&walked, NOW + wait, day.t_from), None, "{wait}");
        }
        let rest = w(settled.t_to, recovery.t_to);
        assert_eq!(at(&walked, NOW + 540, day.t_from), Some(rest));
        walked.covered.push(rest);
        assert_eq!(at(&walked, NOW + 570, day.t_from), None);
    }

    // plan::overlapping_recoveries_asked_once. Property: two recovery windows of one relay that overlap or touch, above
    // what history covered, are asked as one gap from the first second of the one to the last of the other, down to a
    // covered part between them; then nothing is left. Source of truth: docs/spec/collect.md#recovery-windows; the
    // windows by hand.
    #[test]
    fn overlapping_recoveries_asked_once() {
        let mut walked = relay(1, Class::Paged, 0);
        walked.top = Some(DEC);
        walked.covered = vec![w(NOV, DEC)];
        let left_with = |r: &Relay| {
            let input = Inputs {
                clock: NOW,
                since: NOV,
                ..inputs(vec![r.clone()])
            };
            left(r, &input)
        };
        for second in [DEC + 2 * DAY, DEC + 3 * DAY] {
            let mut r = walked.clone();
            r.recovered = vec![w(DEC + DAY, DEC + 3 * DAY), w(second, DEC + 5 * DAY)];
            assert_eq!(left_with(&r), Some(w(DEC + DAY, DEC + 5 * DAY)));
            r.covered.push(w(DEC + 2 * DAY, DEC + 4 * DAY));
            assert_eq!(left_with(&r), Some(w(DEC + 4 * DAY, DEC + 5 * DAY)));
            r.covered[1].t_to = DEC + 5 * DAY;
            assert_eq!(left_with(&r), Some(w(DEC + DAY, DEC + 2 * DAY)));
            r.covered[1].t_from = DEC + DAY;
            assert_eq!(left_with(&r), None);
        }
    }

    // Property: hostile refused windows keep the rules of `check_step` and the stops: a refused top above the clock,
    // below `since`, the same refused window twice, a `probed_at` in the future, and a relay whose refused window is
    // its first session with a recovery window above it. A relay that `left` gives nothing gets no session. Source of
    // truth: docs/spec/collect.md#history-asks; the windows by hand.
    #[test]
    fn hostile_refused_windows() {
        let refused = |status, top, started_ms| Refused {
            status,
            top,
            started_ms,
        };
        let mut above = relay(1, Class::Paged, 0);
        above.top = Some(NOW + DAY);
        above.refused = vec![refused(Status::RefusedAuth, NOW + DAY, 0)];
        let mut below_since = relay(2, Class::Paged, 1);
        below_since.top = Some(NOV - 90 * DAY);
        below_since.refused = vec![refused(Status::RefusedAge, NOV - 90 * DAY, 0)];
        let mut twice = relay(3, Class::Nip77, 2);
        twice.top = Some(DEC);
        twice.covered = vec![w(DEC, NOW)];
        twice.refused = vec![refused(Status::RefusedAuth, DEC, 5); 2];
        let mut future = relay(4, Class::Nip77, 3);
        future.top = Some(DEC);
        future.covered = vec![w(DEC, NOW)];
        future.probed_at = Some(i64::MAX);
        future.refused = vec![refused(Status::RefusedAuth, DEC, 5)];
        let mut first = relay(5, Class::Paged, 4);
        first.top = Some(NOW - DAY);
        first.refused = vec![refused(Status::RefusedAuth, NOW - DAY, 5)];
        first.recovered = vec![w(NOW - 3_600, NOW + 60), w(NOV, NOV + DAY)];
        let input = Inputs {
            since: NOV - 30 * DAY,
            ..inputs(vec![above, below_since, twice, future, first])
        };
        let steps = next(&input);
        check_step(&input, &steps);
        // 1: a stop above the clock holds every second below it. 2: its first history session, refused, ended below
        // `since`: nothing is left. 3: the stop twice. 4: a probe after its start drops it, November is
        // asked once more. 5: only the recovery window above its stop, up to the clock.
        assert_eq!(
            sessions(&steps),
            vec![(RelayId(4), w(NOV, DEC)), (RelayId(5), w(NOW - 3_600, NOW))]
        );
        for i in 0..3 {
            assert_eq!(left(&input.relays[i], &input), None, "relay {}", i + 1);
        }

        // `refused_size` without the flag: that window by paged `REQ`, then NIP-77 below it; with the flag, nothing.
        let mut size = relay(6, Class::Nip77, 0);
        size.top = Some(DEC);
        size.covered = vec![w(DEC, NOW)];
        size.refused = vec![refused(Status::RefusedSize, DEC, 5)];
        let steps = next(&inputs(vec![size.clone()]));
        assert!(steps.contains(&Assign::History {
            relay: RelayId(6),
            window: w(NOV, DEC),
            class: Class::Paged
        }));
        size.covered.push(w(NOV, DEC));
        let input = inputs(vec![size.clone()]);
        let steps = next(&input);
        check_step(&input, &steps);
        assert_eq!(sessions(&steps), vec![(RelayId(6), w(NOV - 31 * DAY, NOV))]);
        assert!(steps.iter().all(|s| !matches!(
            s,
            Assign::History {
                class: Class::Paged,
                ..
            }
        )));
        size.broad_filters = true;
        size.covered.pop();
        assert_eq!(left(&size, &inputs(vec![size.clone()])), None);
    }

    // Property of the plan: while new NIP-77 sessions are held (`Inputs::nip77` is false), a NIP-77 relay of the
    // inputs gets only the paged `REQ` of the top of a `refused_size` window, which adds no `wanted` row, and no other
    // session, and its slot and its window go to no NEG session; a paged relay gets its session as before. With `nip77`
    // true the NIP-77 relay with no refused window gets its NEG session. That the runner gives the plan these relays in
    // the hold: `scheduler::refused_size_window_asked_in_the_hold`. Source of truth: docs/spec/flow.md#neg ("The bound
    // holds only the work that adds `wanted` rows"), docs/spec/collect.md#history-asks (a `refused_size` window by
    // paged `REQ`); the windows by hand.
    #[test]
    fn held_nip77_keeps_the_paged_walk() {
        let mut size = relay(1, Class::Nip77, 0);
        size.top = Some(DEC);
        size.covered = vec![w(DEC, NOW)];
        size.refused = vec![Refused {
            status: Status::RefusedSize,
            top: DEC,
            started_ms: 5,
        }];
        let mut neg = relay(2, Class::Nip77, 1);
        neg.top = Some(DEC);
        neg.covered = vec![w(DEC, NOW)];
        let mut paged = relay(3, Class::Paged, 2);
        paged.top = Some(DEC);
        paged.covered = vec![w(DEC, NOW)];
        let classes = |input: &Inputs| {
            let steps = next(input);
            check_step(input, &steps);
            steps
                .into_iter()
                .filter_map(|s| match s {
                    Assign::History {
                        relay,
                        window,
                        class,
                    } => Some((relay.0, window, class)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let relays = vec![size, neg, paged];
        let held = Inputs {
            nip77: false,
            ways: Ways::free(2),
            ..inputs(relays.clone())
        };
        assert_eq!(
            classes(&held),
            [
                (1, w(NOV, DEC), Class::Paged),
                (3, w(NOV, DEC), Class::Paged)
            ]
        );
        assert_eq!(
            classes(&inputs(relays)),
            [
                (1, w(NOV, DEC), Class::Paged),
                (2, w(NOV, DEC), Class::Nip77),
                (3, w(NOV, DEC), Class::Paged)
            ]
        );
    }
}
