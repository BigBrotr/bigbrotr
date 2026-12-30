//! One step of the history plan (docs/spec/collect.md#scheduler, #limits): from a snapshot of the relays and the
//! credit, the history sessions to start. No I/O and no clock of its own: the role reads the inputs, calls `next` and
//! starts the sessions in order.
//!
//! What history still asks a relay is `left` alone (docs/spec/collect.md#history-asks): `next` takes each range from
//! it, and a relay that it gives nothing is done. How many months of it a session asks is `Range`.

use std::borrow::Cow;
use std::collections::HashSet;

use bigbrotr_core::doc::HistoryState;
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
    /// `relay_status.depth_limit`: no history below it until the next probe.
    pub(crate) depth_limit: Option<u64>,
    /// The written windows of its closed `req` and `neg` sessions (`History::covered`). A written window is exactly what
    /// the session covers (docs/spec/collect.md#sessions), so none of it is asked again.
    pub(crate) covered: Vec<Window>,
    /// The written windows of its sessions of the present state of people (`History::present`).
    pub(crate) present: Vec<Window>,
    /// The highest top down from which a revisit read (`History::revisited`).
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
    /// The window that the operator asks of it (docs/spec/collect.md#relay-sync), what is left of it, and its job row. It
    /// comes before all that history asks by itself, and no bound of history holds for it.
    pub(crate) sync: Option<(i64, Window)>,
}

/// A snapshot of what the plan reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Inputs {
    /// Now, Unix seconds.
    pub(crate) clock: u64,
    /// `[collect] since` as a `created_at`; 0 for `"all"`.
    pub(crate) since: u64,
    /// The policy keeps a kind of the present state of people, which history asks below `since` too
    /// (docs/spec/collect.md#present-state).
    pub(crate) present: bool,
    pub(crate) relays: Vec<Relay>,
    /// The relays with a history session, also one that waits for its local set: a relay has one at a time.
    pub(crate) busy: HashSet<RelayId>,
    /// The history credit of the governor; at 0 no history session starts (docs/spec/flow.md#governor).
    pub(crate) credit: u64,
    /// The relays that a session can start on now, and the free places of the history pool: a relay whose session would
    /// wait for a new connection gets none.
    pub(crate) ways: Ways,
}

/// What a session of history is a part of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    /// The range that history asks for every kind.
    Every,
    /// The range below it: the kinds of the present state of people alone (docs/spec/collect.md#present-state).
    Present,
    /// The window of the operator with this job row (`Relay::sync`).
    Sync(i64),
}

/// A history session to start: `relay` on `window`, by the method of `class`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Start {
    pub(crate) relay: RelayId,
    pub(crate) window: Window,
    pub(crate) class: Class,
    pub(crate) part: Part,
}

/// The next step of the plan. Credit goes first to the relays that have a window of the operator, then to those in a
/// visit, then to the others, each in order of bytes served in 24 h, fewest first (rule 3), to a relay that a session can
/// start on now (`Ways::fits`); each relay gets the newest part of that window, or of what `left` gives it, as long as its
/// `Range`. No relay waits for the range of another. A NIP-77 relay without the broad-filters flag gets a window whose
/// top lies in the month of a `refused_size` window, at its top or below, by paged `REQ`, down to the start of that month
/// (docs/spec/collect.md#history-asks): so a walk that stopped half way goes on by pages, also after a restart.
pub(crate) fn next(inputs: &Inputs) -> Vec<Start> {
    if inputs.credit == 0 {
        return Vec::new();
    }
    let mut queue: Vec<&Relay> = inputs
        .relays
        .iter()
        .filter(|r| r.class != Class::Live)
        .collect();
    queue.sort_by_key(|r| (r.sync.is_none(), !inputs.ways.visits(r.id), r.served, r.id));
    // Most steps give nothing out, so the ways of the thousands of relays are copied only by the first `take`.
    let mut ways = Cow::Borrowed(&inputs.ways);
    let mut busy = inputs.busy.clone();
    let mut starts = Vec::new();
    for relay in queue {
        if !busy.insert(relay.id) || !ways.fits(relay.id) {
            continue;
        }
        let settled = |(_, w): &(i64, Window)| w.t_to <= newest(relay.class, inputs.clock);
        let sync = relay.sync.filter(settled);
        let Some(gap) = sync.map(|(_, w)| w).or_else(|| left(relay, inputs)) else {
            continue;
        };
        let by_req = relay.class == Class::Nip77
            && !relay.broad_filters
            && relay
                .refused
                .iter()
                .any(|r| r.status == Status::RefusedSize && of_month(r.top, gap.t_to));
        let (window, class) = if by_req {
            (Range::default().of(gap), Class::Paged)
        } else {
            (relay.range.of(gap), relay.class)
        };
        starts.push(Start {
            relay: relay.id,
            window,
            class,
            part: match sync {
                Some((job, _)) => Part::Sync(job),
                None if inputs.is_present(window) => Part::Present,
                None => Part::Every,
            },
        });
        ways.to_mut().take(relay.id);
    }
    starts
}

/// Whether the second below `t` lies below `top`, in the same month.
fn of_month(top: u64, t: u64) -> bool {
    let month = |t: u64| Partition::of(t.saturating_sub(1));
    t <= top && month(t) == month(top)
}

impl Inputs {
    /// `window`, a part of what `left` gives, lies below the bottom of history: there the present state of people alone is
    /// asked. No window that `left` gives lies on both sides of the bottom.
    pub(crate) fn is_present(&self, window: Window) -> bool {
        window.t_to <= self.since
    }
}

/// What history still asks `relay`: the newest stretch that no covered window holds of what it asks (`asks`), whole
/// (docs/spec/collect.md#history-asks, #recovery-windows); then of the range of the present state, which is below
/// (#present-state). `None`: the relay is done.
pub(crate) fn left(relay: &Relay, inputs: &Inputs) -> Option<Window> {
    let every = gaps(&asks(relay, inputs), &relay.covered).pop();
    every.or_else(|| present_left(relay, inputs))
}

/// The newest stretch left of the range of the present state, whole.
fn present_left(relay: &Relay, inputs: &Inputs) -> Option<Window> {
    let range = present(relay, inputs);
    let mut covered = relay.covered.clone();
    covered.extend(&relay.present);
    gaps(range.as_slice(), &covered).pop()
}

/// The months of `created_at` that history asks for every kind, and those of them with no second left to ask. Each relay
/// counts its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Months {
    pub(crate) all: u32,
    pub(crate) done: u32,
}

impl std::ops::AddAssign for Months {
    fn add_assign(&mut self, more: Months) {
        self.all += more.all;
        self.done += more.done;
    }
}

/// How far a relay is in its range.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Far {
    pub(crate) months: Months,
    /// The top of the newest seconds left to ask; 0 with none.
    pub(crate) top: u64,
    /// None is left, and the relay still gives the present state of people from below.
    pub(crate) present: bool,
}

/// How far `relay` is, for all that `status` says of it: the months, the day reached and the days left
/// (docs/spec/flow.md#history-progress). It counts the range of every kind alone. The recovery windows are no measure of
/// history: they are above it, and after a restart each live relay has one. The range of the present state is below it.
pub(crate) fn how_far(relay: &Relay, inputs: &Inputs) -> Far {
    let range = merged(range(relay, inputs).into_iter());
    let gaps = gaps(&range, &relay.covered);
    // Two gaps, sorted and apart, can have one month in common: the last of the one, the first of the other.
    let count = |windows: &[Window]| {
        let all: u32 = windows.iter().map(|w| w.month_count()).sum();
        let shared = windows.windows(2).filter(|pair| {
            let gap = Window {
                t_from: pair[0].t_to - 1,
                t_to: pair[1].t_from + 1,
            };
            !gap.spans_months()
        });
        all - shared.map(|_| 1).sum::<u32>()
    };
    let all = count(&range);
    Far {
        months: Months {
            all,
            done: all - count(&gaps),
        },
        top: gaps.last().map_or(0, |w| w.t_to),
        present: gaps.is_empty() && present_left(relay, inputs).is_some(),
    }
}

/// Whether history goes on with `relay`, by the same rule as `left`, whose answer `is_left` gives. A relay that stops
/// below `since` is `done`: it gave every kind that a count takes, and lacks old profiles and lists alone.
pub(crate) fn state(relay: &Relay, inputs: &Inputs, is_left: bool) -> HistoryState {
    if is_left {
        return HistoryState::Asking;
    }
    if !relay.walks_history || relay.class == Class::Live {
        return HistoryState::NotAsked;
    }
    match stop(relay) {
        (t, why) if t > inputs.since => why,
        _ => HistoryState::Done,
    }
}

/// What history asks `relay`, asked or not: its range and each of its recovery windows, sorted, each run that overlaps
/// or touches as one. A recovery window is clipped to the bottom of the range and to the clock, and on a NIP-77 relay it
/// waits until its end is settled (`newest`): asked up to there, the rest would be one more session at each step.
fn asks(relay: &Relay, inputs: &Inputs) -> Vec<Window> {
    let Some(range) = range(relay, inputs) else {
        return Vec::new();
    };
    let newest = newest(relay.class, inputs.clock);
    let settled = |w: &&Window| relay.class != Class::Nip77 || w.t_to <= newest;
    let recovered = relay.recovered.iter().filter(settled).map(|w| Window {
        t_from: w.t_from.max(range.t_from),
        t_to: w.t_to.min(newest),
    });
    merged(std::iter::once(range).chain(recovered))
}

/// The range of `relay` for every kind, from `top`, the start of its first history session, down to `since` or to where
/// the relay stops history (`stop`); empty when these are above `top`. `None`: the relay walks no history
/// (`Relay::walks_history`).
pub(crate) fn range(relay: &Relay, inputs: &Inputs) -> Option<Window> {
    if !relay.walks_history {
        return None;
    }
    let newest = newest(relay.class, inputs.clock);
    Some(Window {
        t_from: inputs.since.max(stop(relay).0),
        // Never above the clock.
        t_to: relay.top.map_or(newest, |t| t.min(newest)),
    })
}

/// The second below which history asks `relay` nothing, whatever the kind, and why: its depth limit, or the highest top
/// of a refused window that stops history. A `refused_auth` or `refused_size` window that started before `probed_at`
/// stops nothing: a new probe asks it once more. With none it is 0, and nothing older is left out.
fn stop(relay: &Relay) -> (u64, HistoryState) {
    let refused = relay.refused.iter().filter(|r| stops(r, relay));
    let refused = refused.map(|r| {
        let why = match r.status {
            Status::RefusedAuth => HistoryState::RefusedAuth,
            Status::RefusedSize => HistoryState::RefusedSize,
            _ => HistoryState::RefusedAge,
        };
        (r.top, why)
    });
    let depth = relay.depth_limit.map(|t| (t, HistoryState::DepthLimit));
    // of two at one second the last one counts
    let highest = refused.chain(depth).max_by_key(|(t, _)| *t);
    highest.unwrap_or((0, HistoryState::Done))
}

/// The range in which history asks `relay` the present state of people, asked or not: from `since` down to where the
/// relay stops history. Like the range above it, it never goes above the first history session of the relay.
fn present(relay: &Relay, inputs: &Inputs) -> Option<Window> {
    let newest = newest(relay.class, inputs.clock);
    let range = Window {
        t_from: stop(relay).0,
        t_to: inputs.since.min(relay.top.unwrap_or(newest)).min(newest),
    };
    (inputs.present && relay.walks_history && !range.is_empty()).then_some(range)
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

    use bigbrotr_core::doc::HistoryState;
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
        Inputs, Months, Part, Refused, Relay, Start, Ways, how_far, left, next, state,
        walked_by_reference,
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

    /// 2040-01-01 00:00 UTC, the start of partition 1.
    const Y2040: u64 = 2_208_988_800;

    /// The start of the scheduler month of `t`: 0 before 2020 and 2040 from then on, as one partition holds every
    /// second there, else the UTC month of `month_start` (docs/spec/collect.md#scheduler, rule 2).
    fn plan_month(t: u64) -> u64 {
        match t {
            ..Y2020 => 0,
            Y2040.. => Y2040,
            _ => month_start(t),
        }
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
            depth_limit: None,
            covered: Vec::new(),
            present: Vec::new(),
            revisited: None,
            broad_filters: false,
            probed_at: None,
            refused: Vec::new(),
            recovered: Vec::new(),
            range: Range::default(),
            walks_history: true,
            sync: None,
        }
    }

    fn inputs(relays: Vec<Relay>) -> Inputs {
        Inputs {
            clock: NOW,
            since: 0,
            present: false,
            ways: Ways::open(100, relays.iter().map(|r| r.id)),
            relays,
            busy: HashSet::new(),
            credit: 1 << 30,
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
        let bottom = inputs.since.max(stops_at(r));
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

    /// The seconds in which history asks `r` the present state of people alone, read from
    /// docs/spec/collect.md#present-state: those of its range below `since`, down to where it stops.
    fn present_seconds(r: &Relay, inputs: &Inputs) -> Vec<Window> {
        let end = inputs.clock - if r.class == Class::Nip77 { 600 } else { 0 };
        let top = r.top.unwrap_or(end).min(end).min(inputs.since);
        let mut out = vec![w(stops_at(r), top)];
        out.retain(|a| inputs.present && !a.is_empty());
        out
    }

    /// The second at which `r` stops history, 0 for none (`asked_seconds`).
    fn stops_at(r: &Relay) -> u64 {
        let mut bottom = r.depth_limit.unwrap_or(0);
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
        bottom
    }

    /// Whether history asks `r` any second that no covered window holds: a sweep over `asked_seconds`, then over
    /// `present_seconds`. None of a relay that walks no history (docs/spec/collect.md#one-walk).
    fn asks(r: &Relay, inputs: &Inputs) -> bool {
        let open = |asked: &[Window], covered: &[Window]| {
            (asked.iter()).any(|a| !all_covered(covered, a.t_from, a.t_to))
        };
        r.walks_history
            && (open(&asked_seconds(r, inputs), &r.covered)
                || open(&present_seconds(r, inputs), &both(r)))
    }

    /// The windows in which `r` was asked the present state of people: alone, or with every other kind.
    fn both(r: &Relay) -> Vec<Window> {
        [&r.covered[..], &r.present].concat()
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
            part,
        } in starts
        {
            assert!(inputs.credit > 0, "a session at credit 0");
            let r = by_id[relay];
            assert!(r.walks_history, "history for {relay:?}, which walks none");
            let size_top = r.refused.iter().any(|f| {
                let month = plan_month(f.top - 1) == plan_month(window.t_to - 1);
                f.status == Status::RefusedSize && window.t_to <= f.top && month
            });
            let by_req = r.class == Class::Nip77 && !r.broad_filters && size_top;
            if by_req {
                assert_eq!(*class, Class::Paged, "a refused_size window by NIP-77");
            } else {
                assert_eq!(*class, r.class);
            }
            assert_ne!(r.class, Class::Live, "history for a live relay");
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
            let every = asked_seconds(r, inputs);
            // The present state comes last: then no second is left that is asked for every kind.
            let (asked, covered) = if *part == Part::Present {
                let left = |a: &Window| !all_covered(&r.covered, a.t_from, a.t_to);
                assert!(!every.iter().any(left), "{window:?} before {every:?}");
                (present_seconds(r, inputs), both(r))
            } else {
                (every, r.covered.clone())
            };
            // Each second, not one window of `asked`: a gap can span two recovery windows that overlap.
            assert!(
                all_covered(&asked, window.t_from, window.t_to),
                "{window:?} outside what history asks, {asked:?}"
            );
            for c in &covered {
                assert!(
                    c.is_empty() || c.t_to <= window.t_from || window.t_to <= c.t_from,
                    "{window:?} asks again the covered {c:?}"
                );
            }
            for a in asked.iter().filter(|a| a.t_to > window.t_to) {
                assert!(
                    all_covered(&covered, a.t_from.max(window.t_to), a.t_to),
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
        // Property: over a simulated run (random relays, classes, coverage, tops, depth limits, `since`, credit,
        // sessions that end ok, interrupted or with a part of their window, a clock that crosses months), every step
        // keeps the rules of `check_step`: no window is asked that a closed session covered, a relay has one session at
        // a time and each asks its newest gap. While there is credit and a place, a relay with work and no session gets
        // one, whatever the others do. A policy that keeps the present state of people asks it below `since`, after the
        // rest; one that does not asks nothing there. Source of truth: docs/spec/collect.md#scheduler, #sessions (a
        // written window is covered), #limits, #present-state.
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
            let present = draw(&mut rng).is_multiple_of(2);
            let mut running: Vec<(RelayId, Window, bool)> = Vec::new();
            for _ in 0..40 {
                let input = Inputs {
                    clock,
                    since,
                    present,
                    relays: state.clone(),
                    busy: running.iter().map(|(r, ..)| *r).collect(),
                    credit: if draw(&mut rng).is_multiple_of(8) { 0 } else { 1 << 30 },
                    ways: Ways::open(
                        usize::try_from(draw(&mut rng) % 6).unwrap(),
                        state.iter().map(|r| r.id),
                    ),
                };
                let starts = next(&input);
                check_step(&input, &starts);
                if input.credit > 0 && starts.len() < input.ways.places() {
                    let got: HashSet<RelayId> = starts.iter().map(|s| s.relay).collect();
                    for r in &input.relays {
                        let may = r.class != Class::Live;
                        let waits = may && asks(r, &input) && !input.busy.contains(&r.id);
                        prop_assert_eq!(waits, got.contains(&r.id), "{:?}", r);
                    }
                }
                running.extend(starts.iter().map(|s| (s.relay, s.window, s.part == Part::Present)));
                clock += draw(&mut rng) % 1_500 + if draw(&mut rng).is_multiple_of(10) { 20 * DAY } else { 0 };
                let mut still = Vec::new();
                for (id, win, present) in running.drain(..) {
                    if draw(&mut rng).is_multiple_of(2) {
                        still.push((id, win, present));
                        continue;
                    }
                    let r = state.iter_mut().find(|r| r.id == id).unwrap();
                    let written = match draw(&mut rng) % 3 {
                        0 => Some(win),
                        1 => Some(w(win.t_from + draw(&mut rng) % (win.t_to - win.t_from), win.t_to)),
                        _ => None,
                    };
                    match written {
                        Some(c) if present => r.present.push(c),
                        Some(c) => {
                            r.covered.push(c);
                            r.top.get_or_insert(c.t_to);
                        }
                        None => {}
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

    // Property: each relay has its next range by itself: 84 relays, each at another month of 7 years, get their
    // sessions in one step, each from its own top, and one that has a session gets no second. Source of truth:
    // docs/spec/collect.md#scheduler rule 2; the months from the day count of `calendar`.
    #[test]
    fn no_relay_waits_for_the_month_of_another() {
        let relays: Vec<Relay> = (0..84)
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
        let want: Vec<(RelayId, Window)> = (0..84)
            .filter(|&n| n != 4)
            .map(|n| (RelayId(n), months_back(usize::try_from(n).unwrap())))
            .collect();
        assert_eq!(sessions(&starts), want);
    }

    // Property: a relay whose session would wait for a new connection gets none, and each new connection of a host
    // counts for one relay of it: the relays past the last one get no session either. Source of truth:
    // docs/spec/collect.md#limits ("History sockets"), the relays by hand. Hostile: the relays that wait served the
    // fewest bytes, so they come first.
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

    // Property: credit goes in order of bytes served in 24 h, fewest first, up to the free slots; a live relay and credit
    // 0 get nothing. Source of truth: docs/spec/collect.md#scheduler rule 3 and #limits ("Credit share").
    #[test]
    fn credit_to_poorest() {
        struct Case {
            name: &'static str,
            relays: Vec<(u32, Class, u64)>,
            credit: u64,
            slots: usize,
            want: Vec<u32>,
        }
        let cases = [
            Case {
                name: "fewest bytes first",
                relays: vec![
                    (1, Class::Nip77, 900),
                    (2, Class::Paged, 10),
                    (3, Class::Nip77, 500),
                ],
                credit: 1,
                slots: 10,
                want: vec![2, 3, 1],
            },
            Case {
                name: "slots go to the poorest",
                relays: vec![
                    (1, Class::Nip77, 900),
                    (2, Class::Paged, 10),
                    (3, Class::Nip77, 500),
                ],
                credit: 1,
                slots: 2,
                want: vec![2, 3],
            },
            Case {
                name: "equal bytes: by relay id",
                relays: vec![(7, Class::Paged, 5), (3, Class::Paged, 5)],
                credit: 1,
                slots: 10,
                want: vec![3, 7],
            },
            Case {
                name: "a live relay gets no history",
                relays: vec![(1, Class::Live, 0), (2, Class::Paged, 9)],
                credit: 1,
                slots: 10,
                want: vec![2],
            },
            Case {
                name: "credit 0",
                relays: vec![(1, Class::Paged, 0)],
                credit: 0,
                slots: 10,
                want: vec![],
            },
            Case {
                name: "no free slot",
                relays: vec![(1, Class::Paged, 0)],
                credit: 1,
                slots: 0,
                want: vec![],
            },
        ];
        for case in cases {
            let relays: Vec<_> = case
                .relays
                .iter()
                .map(|&(id, class, served)| relay(id, class, served))
                .collect();
            let input = Inputs {
                credit: case.credit,
                ways: Ways::open(case.slots, relays.iter().map(|r| r.id)),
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
            part: Part::Every,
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

    // Property: the window of the operator comes before all that history asks its relay, and its relay before the others;
    // `since`, a depth limit, what the relay covered and the reference of its endpoint bound nothing of it, and it asks
    // every kind. It goes from its newest month down, on a NIP-77 relay once its top is settled. Source of truth:
    // docs/spec/collect.md#relay-sync, windows by hand.
    #[test]
    fn the_window_of_the_operator_comes_first() {
        const OCT: u64 = NOV - 31 * DAY;
        let mut r = relay(1, Class::Paged, 9);
        r.covered = vec![w(0, NOV)];
        r.depth_limit = Some(NOV);
        r.walks_history = false;
        r.sync = Some((7, w(OCT + DAY, NOV + DAY)));
        let input = Inputs {
            since: NOV + 2 * DAY,
            present: true,
            ..inputs(vec![relay(2, Class::Paged, 0), r])
        };
        let of = |input: &Inputs| -> Vec<(u32, Window, Part)> {
            let starts = next(input);
            starts
                .iter()
                .map(|s| (s.relay.0, s.window, s.part))
                .collect()
        };
        let own = (2, w(DEC, NOW), Part::Every);
        assert_eq!(of(&input), [(1, w(NOV, NOV + DAY), Part::Sync(7)), own]);

        let mut neg = relay(3, Class::Nip77, 0);
        neg.sync = Some((8, w(NOW - DAY, NOW - 599)));
        assert_eq!(
            of(&inputs(vec![neg.clone()])),
            [(3, w(DEC, NOW - 600), Part::Every)]
        );
        neg.sync = Some((8, w(NOW - DAY, NOW - 600)));
        assert_eq!(
            of(&inputs(vec![neg])),
            [(3, w(NOW - DAY, NOW - 600), Part::Sync(8))]
        );
    }

    // Property: below `since` history asks the present state of people alone, from `since` to the bottom of the relay, once
    // the rest is covered, and each month once; a policy that keeps none of its kinds asks nothing there. A session of the
    // present state covers no second for the other kinds: when `since` moves back over it, the month is asked again, for
    // every kind. What a session of every kind covered is not asked again. The months of history count none of it, and a
    // relay whose months are done is known to give it still, and is `asking`, until it is done too; that it stops below
    // `since` takes nothing from `done`. Source of truth: docs/spec/collect.md#present-state, windows by hand.
    #[test]
    fn present_state_is_asked_below_since() {
        const OCT: u64 = NOV - 31 * DAY;
        const SEP: u64 = OCT - 30 * DAY;
        let of = |input: &Inputs| -> Vec<(Window, bool)> {
            let starts = next(input);
            check_step(input, &starts);
            starts
                .iter()
                .map(|s| (s.window, s.part == Part::Present))
                .collect()
        };
        let mut r = relay(1, Class::Paged, 0);
        r.depth_limit = Some(SEP);
        let mut input = Inputs {
            since: DEC,
            present: true,
            ..inputs(vec![r])
        };
        assert_eq!(of(&input), [(w(DEC, NOW), false)]);
        input.relays[0].covered = vec![w(DEC, NOW), w(NOV, NOV + 10 * DAY)];
        input.relays[0].top = Some(NOW);
        let kept_none = Inputs {
            present: false,
            ..input.clone()
        };
        assert_eq!(of(&kept_none), []);
        assert_eq!(of(&input), [(w(NOV + 10 * DAY, DEC), true)]);
        input.relays[0].present = vec![w(NOV + 10 * DAY, DEC)];
        assert_eq!(of(&input), [(w(OCT, NOV), true)]);
        let far = |input: &Inputs| {
            let r = &input.relays[0];
            let far = how_far(r, input);
            let state = state(r, input, left(r, input).is_some());
            (far.months, far.top, far.present, state)
        };
        let done = Months { all: 1, done: 1 };
        assert_eq!(far(&input), (done, 0, true, HistoryState::Asking));
        assert_eq!(far(&kept_none), (done, 0, false, HistoryState::Done));
        input.relays[0].present.push(w(SEP, NOV));
        assert_eq!(of(&input), []);
        assert_eq!(far(&input), (done, 0, false, HistoryState::Done));
        input.since = OCT;
        assert_eq!(of(&input), [(w(NOV + 10 * DAY, DEC), false)]);
        assert!(!far(&input).2, "the range of every kind has seconds left");
    }

    // Property: hostile inputs end in a step that keeps every rule: reversed and overlapping covered windows, a top
    // past the clock, a depth limit above the top, `since` past the clock, one relay id twice. No panic, no loop, no
    // session outside its range. Source of truth: the rules of `check_step`, read from docs/spec/collect.md#scheduler.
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

    /// The one relay of `input` walked by the plan until it asks nothing more. Each session ends at once and covers
    /// what `answer` says, from its top down, with how the answer fit; the next range is that of `Ranges`. Every step
    /// keeps `check_step`. Returns the windows asked, in order.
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
                own_close: false,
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

    // Property: the reference moves at the next step. While the root of a catch-all endpoint is `active` it alone
    // walks. Set `dormant`, the oldest `active` path walks, from its own top, and the other path does not; `active`
    // again, the root goes on from its top. A row that turns to "routes by path" makes every path walk from its own
    // top. Race: a session of a path that runs when the row says catch-all goes on. Source of truth:
    // docs/spec/collect.md#one-walk, docs/spec/census.md#alias-test; the tops by hand.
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
            busy: HashSet::from([RelayId(2)]),
            ..walking(&relays, &registry(State::Active, catch_all()))
        };
        let steps = next(&running);
        assert_eq!(sessions(&steps), [own(3, 5)]);
    }

    // Property: with `since = "all"` a fresh relay at 2026-12-15 is done in 7 history sessions when each whole answer
    // comes in one page or one list: 1, 2, 4, 8, 16, 32 and 22 of its 84 months and the partition before 2020. When no
    // answer does, it gets 85, one a month. With two full months, the 21st and the 51st, it is done in 16: a range ends
    // at a full month, and the next one is one month. Each time the union of what it asked is `[0, clock)`, and
    // `how_far` goes from no month done to all. Source of truth: docs/spec/collect.md#ranges and #scheduler rule 2 ("85
    // months at 2026-12, not 684"); the counts by hand: 7 years of 12 months and partition 0.
    #[test]
    fn to_the_bottom() {
        let fresh = inputs(vec![relay(1, Class::Paged, 0)]);
        let whole = walk(fresh.clone(), |w| (w, Fit::Whole));
        let lengths: Vec<usize> = whole.iter().map(|w| w.months().count()).collect();
        assert_eq!(lengths, [1, 2, 4, 8, 16, 32, 22]);

        let cut = walk(fresh.clone(), |w| (w, Fit::Cut));
        assert_eq!(cut.len(), 85, "{cut:?}");
        assert_eq!((cut[0], cut[84]), (w(DEC, NOW), w(0, Y2020)));

        let full = [months_back(20), months_back(50)];
        let two = walk(fresh.clone(), |range| {
            let first = full
                .iter()
                .find(|m| m.t_to > range.t_from && m.t_from < range.t_to);
            match first {
                None => (range, Fit::Whole),
                Some(m) => (w(m.t_from, range.t_to), Fit::Cut),
            }
        });
        let lengths: Vec<usize> = two.iter().map(|w| w.months().count()).collect();
        assert_eq!(lengths, [1, 2, 4, 8, 16, 1, 2, 4, 8, 16, 1, 2, 4, 8, 16, 3]);

        for asked in [whole, cut, two] {
            assert!(all_covered(&asked, 0, NOW));
        }

        let mut r = fresh.relays[0].clone();
        r.top = Some(NOW);
        let done = |r: &Relay| how_far(r, &fresh).months;
        assert_eq!(done(&r), Months { all: 85, done: 0 });
        // A month that is covered to its half is not done.
        r.covered = vec![w(NOV + DAY, NOW)];
        assert_eq!(done(&r), Months { all: 85, done: 1 });
        r.covered.push(w(0, NOV + DAY));
        assert_eq!(done(&r), Months { all: 85, done: 85 });
    }

    // Property (hostile bounds of partition 0): `since` 1999-06-01 gives `[since, 2020-01-01)`; a depth limit at
    // 2005-01-01 gives `[2005-01-01, 2020-01-01)`. Source of truth: docs/spec/collect.md#scheduler rule 2, #spot-checks
    // ("Depth limit"); the dates by hand: 1999-06-01 is 928,195,200 and 2005-01-01 is 1,104,537,600.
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

    /// A simulated history run: each step runs the plan on `input` and keeps `check_step`. Each session ends at once,
    /// by `answer` (`None`: `ok`, its window written and its answer whole; else that refusal, nothing written: a
    /// refused window only when it is one month), and the first one of a relay gives the top of its range. Then the
    /// clock moves on by up to 1 h.
    struct Run {
        input: Inputs,
        ranges: Ranges,
        rng: u64,
    }

    impl Run {
        fn step(&mut self, answer: &dyn Fn(&Relay, Window, Class) -> Option<Status>) -> Vec<Start> {
            let starts = next(&self.input);
            check_step(&self.input, &starts);
            let clock = self.input.clock;
            for Start {
                relay,
                window,
                class,
                ..
            } in &starts
            {
                let of = |r: &&mut Relay| r.id == *relay;
                let r = self.input.relays.iter_mut().find(of).unwrap();
                r.top.get_or_insert(window.t_to);
                let refused = answer(r, *window, *class);
                match refused {
                    Some(status) if plan_month(window.t_from) == plan_month(window.t_to - 1) => {
                        r.refused.push(Refused {
                            status,
                            top: window.t_to,
                            started_ms: i64::try_from(clock * 1000).unwrap(),
                        });
                    }
                    Some(_) => {}
                    None => r.covered.push(*window),
                }
                let end = End {
                    range: *window,
                    asked: *window,
                    status: refused.unwrap_or(Status::Ok),
                    fit: if refused.is_none() {
                        Fit::Whole
                    } else {
                        Fit::Cut
                    },
                    covered: if refused.is_none() {
                        *window
                    } else {
                        Window::EMPTY
                    },
                    holes: BTreeSet::new(),
                    own_close: false,
                };
                self.ranges.end(*relay, end);
                r.range = self.ranges.of(*relay);
            }
            self.input.clock += 600 + draw(&mut self.rng) % 3_600;
            starts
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
                ranges: Ranges::default(),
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
                        run.ranges.probed(r.id);
                        r.range = run.ranges.of(r.id);
                        if let Some(top) = r.refused.iter().map(|f| f.top).max() {
                            again.insert(r.id, (top, 0));
                        }
                    }
                }
                let before = run.input.relays.clone();
                for Start { relay: id, window: w, .. } in run.step(&answer) {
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
            ranges: Ranges::default(),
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

    // Property: the state of a relay is `asking` exactly while `left` gives a window, also with one session `ok` over the
    // newest month and with a hole above a refusal; else it names what the walk came down to: the bottom of `since`, or
    // what stopped it above that. A relay that history does not ask is never `done`. Source of truth:
    // docs/spec/collect.md#history-asks and docs/spec/api.md#history; the windows by hand.
    #[test]
    fn state_says_why_nothing_is_left() {
        use HistoryState as S;
        let refused = |status, top| Refused {
            status,
            top,
            started_ms: 5,
        };
        // read from `from` to now
        let read = |from: u64| Relay {
            top: Some(NOW),
            covered: vec![w(from, NOW)],
            ..relay(1, Class::Paged, 0)
        };
        let stopped = |from, status| Relay {
            refused: vec![refused(status, from)],
            ..read(from)
        };
        let of = |since, r: &Relay| {
            let input = Inputs {
                since,
                ..inputs(vec![r.clone()])
            };
            let left = left(r, &input);
            let state = state(r, &input, left.is_some());
            assert_eq!(state == S::Asking, left.is_some(), "{r:?}");
            state
        };
        for (name, since, relay, want) in [
            ("never asked", 0, relay(1, Class::Paged, 0), S::Asking),
            ("the newest month", 0, read(DEC), S::Asking),
            ("all of it", 0, read(0), S::Done),
            ("down to `since`", NOV, read(NOV), S::Done),
            ("by age", 0, stopped(NOV, Status::RefusedAge), S::RefusedAge),
            (
                "behind a login",
                0,
                stopped(NOV, Status::RefusedAuth),
                S::RefusedAuth,
            ),
            (
                "by size, with the flag",
                0,
                Relay {
                    broad_filters: true,
                    ..stopped(NOV, Status::RefusedSize)
                },
                S::RefusedSize,
            ),
            (
                "by size, by the other method",
                0,
                stopped(NOV, Status::RefusedSize),
                S::Asking,
            ),
            (
                "a depth limit",
                0,
                Relay {
                    depth_limit: Some(NOV),
                    ..read(NOV)
                },
                S::DepthLimit,
            ),
            (
                "refused at `since`",
                NOV,
                stopped(NOV, Status::RefusedAge),
                S::Done,
            ),
            (
                "a hole above the refusal",
                0,
                Relay {
                    covered: vec![w(NOV, NOV + DAY), w(DEC, NOW)],
                    ..stopped(NOV, Status::RefusedAge)
                },
                S::Asking,
            ),
            (
                "a login that a new probe asks again",
                0,
                Relay {
                    probed_at: Some(6),
                    ..stopped(NOV, Status::RefusedAuth)
                },
                S::Asking,
            ),
            (
                "another URL of its endpoint is asked",
                0,
                Relay {
                    walks_history: false,
                    ..relay(1, Class::Paged, 0)
                },
                S::NotAsked,
            ),
        ] {
            assert_eq!(of(since, &relay), want, "{name}");
        }
        let live = relay(1, Class::Live, 0);
        assert_eq!(state(&live, &inputs(Vec::new()), false), S::NotAsked);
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
        let by_req = Start {
            relay: RelayId(6),
            window: w(NOV, DEC),
            class: Class::Paged,
            part: Part::Every,
        };
        assert_eq!(steps, [by_req]);
        size.covered.push(w(NOV, DEC));
        let input = inputs(vec![size.clone()]);
        let steps = next(&input);
        check_step(&input, &steps);
        assert_eq!(sessions(&steps), vec![(RelayId(6), w(NOV - 31 * DAY, NOV))]);
        assert_eq!(steps[0].class, Class::Nip77);
        size.broad_filters = true;
        size.covered.pop();
        assert_eq!(left(&size, &inputs(vec![size.clone()])), None);
    }
}
