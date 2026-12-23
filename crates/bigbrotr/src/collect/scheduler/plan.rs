//! One step of the history plan (docs/spec/collect.md#scheduler, #dedupe-map, #limits): from a snapshot of the
//! relays, the open windows, the credit and the memory left, the windows to close and open and the history sessions
//! to start. No I/O and no clock of its own: the role reads the inputs, calls `next` and applies the steps in order.
//!
//! An open window is a range of `created_at` that the dedupe map holds, loaded with one scan; every history session
//! runs inside one, so its local set and its known ids are in RAM. Windows never overlap and each lies in one month,
//! because the hot months are counted by month. A month is a partition of docs/spec/data.md#partitions: a UTC month
//! from 2020-01-01, and one month `[0, 2020-01-01)` before it.
//!
//! What history still asks a relay is `left` alone (docs/spec/collect.md#history-asks): `next` takes each window from
//! it, and a relay that it gives no window is done.

use std::collections::{BTreeSet, HashMap, HashSet};

use bigbrotr_core::session::Status;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{Class, RelayId, Window};
use bigbrotr_store::pg::rows::endpoint::Step1;
use bigbrotr_store::pg::{EndpointKey, RelayEndpoint, State};

use super::ways::Ways;
use crate::date::Date;

/// Besides the current and the previous month, at most this many months have open windows (rule 2).
pub(crate) const HISTORY_MONTHS: usize = 4;
/// A window with no running session closes this many seconds after its last session and its last final row (rule 2).
pub(crate) const CLOSE_AFTER_S: u64 = 600;
/// A range is cut only while the open windows leave this part of their share free (`floor`).
const CUT_PART: u64 = 16;
/// Below that part a range is cut again this long after the last cut: three times `CLOSE_AFTER_S`, so what still holds
/// the memory is no idle window, and a running session can hold its window for days.
const CUT_WAIT_S: u64 = 3 * CLOSE_AFTER_S;
/// A NIP-77 session asks no second younger than this, twice the 300 s that strfry keeps an ephemeral event and lists it
/// (docs/spec/collect.md#settled-top; start value).
const SETTLED_TOP_S: u64 = 600;

const DAY_S: u64 = 86_400;
/// 2020-01-01 00:00 UTC: every second before it is in one month, partition 0 (docs/spec/data.md#partitions).
const PARTITION_0_END: u64 = 1_577_836_800;

/// One relay as the plan sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Relay {
    pub(crate) id: RelayId,
    pub(crate) class: Class,
    /// `cursor.pos` of the history stream: the `created_at` that history reached going back. `None` before its first
    /// history session: history then starts at the clock.
    pub(crate) cursor: Option<u64>,
    /// Bytes this relay served in the last 24 h.
    pub(crate) served: u64,
    /// `wanted` has room for a NIP-77 session of it (`share::starts`).
    pub(crate) room: bool,
    /// `relay_status.depth_limit`: no history below it until the next probe.
    pub(crate) depth_limit: Option<u64>,
    /// The written windows of its closed `req` and `neg` sessions. A written window is exactly what the session
    /// covers (docs/spec/collect.md#sessions), so none of it is asked again.
    pub(crate) covered: Vec<Window>,
    /// `relay_status.broad_filters_refused` is true: the relay gets no paged `REQ` walk (docs/spec/collect.md#class).
    pub(crate) broad_filters: bool,
    /// `relay_status.probed_at`, Unix milliseconds: a refused window that started before it is asked once more.
    pub(crate) probed_at: Option<i64>,
    /// Its history sessions that ended `refused_age`, `refused_auth` or `refused_size`.
    pub(crate) refused: Vec<Refused>,
    /// The asked windows `[since, t_to)` of its closed live recoveries: history asks them too
    /// (docs/spec/collect.md#recovery-windows).
    pub(crate) recovered: Vec<Window>,
    /// False for a path relay whose history the reference of its endpoint walks (`walked_by_reference`).
    pub(crate) walks_history: bool,
}

/// A history session of a relay that ended `refused_age`, `refused_auth` or `refused_size`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Refused {
    pub(crate) status: Status,
    /// `t_to` of its window.
    pub(crate) top: u64,
    /// When it started, Unix milliseconds.
    pub(crate) started_ms: i64,
}

/// A window that the dedupe map holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Open {
    pub(crate) window: Window,
    /// The relays with a running history session in it. A relay has one history subscription, so one running session.
    pub(crate) relays: Vec<RelayId>,
    /// When its last session ended, or when the final row of one last waited; read only while `relays` is empty.
    pub(crate) idle_since: u64,
}

/// A snapshot of what the plan reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Inputs {
    /// Now, Unix seconds.
    pub(crate) clock: u64,
    /// `[collect] since` as a `created_at`; 0 for `"all"`.
    pub(crate) since: u64,
    pub(crate) relays: Vec<Relay>,
    pub(crate) open: Vec<Open>,
    /// The history credit of the governor; at 0 no history session starts (docs/spec/flow.md#governor).
    pub(crate) credit: u64,
    /// The relays that a session can start on now, and the free places of the history pool: a relay whose session would
    /// wait for a new connection gets none, as it would hold its month for the rest of the hour.
    pub(crate) ways: Ways,
    /// New NIP-77 sessions may start: the governor's `neg` is `may_start` (docs/spec/flow.md#neg). With `false` a
    /// NIP-77 relay gets only the paged `REQ` of the top of a `refused_size` window, which adds no `wanted` row.
    pub(crate) nip77: bool,
    /// The bytes of the collector share that the open windows leave free (docs/spec/collect.md#dedupe-map).
    pub(crate) memory: u64,
    /// With less `memory` than this no range is cut: it opens whole or not at all (`floor`).
    pub(crate) floor: u64,
    /// The bytes that the map needs to load each range of `created_at` (its ids, their sorted order and the local
    /// sets), spread evenly over the range. A range with no entry needs nothing.
    pub(crate) density: Vec<(Window, u64)>,
}

/// One step, applied in the order given: every `Close` comes first, and an `Open` before the sessions in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Assign {
    /// Unload the window from the map.
    Close(Window),
    /// Load the window into the map with one scan.
    Open(Window),
    /// Start a history session of the relay on the window, by the method of its class.
    History {
        relay: RelayId,
        window: Window,
        class: Class,
    },
}

/// The next step of the plan. Credit goes first to the relays in a visit, then to the others, each in order of bytes
/// served in 24 h, fewest first (rule 3), to a relay that a session can start on now (`Ways::fits`); each relay gets the newest part of what `left` gives it, inside one month; a
/// window opens in the current or the previous month, in a hot month of history, or in a new month while fewer than
/// `HISTORY_MONTHS` other months are open (rule 2), and is cut until its load fits the memory left (`fit_around`). A
/// NIP-77 relay without the broad-filters flag gets a window whose top is the top of a `refused_size` window by paged
/// `REQ` (docs/spec/collect.md#history-asks), also while new NIP-77 sessions are held (`Inputs::nip77`), when it gets no
/// other session.
pub(crate) fn next(inputs: &Inputs) -> Vec<Assign> {
    let clock = inputs.clock;
    let mut steps = Vec::new();
    let mut open: Vec<Window> = Vec::new();
    // A window that closes in this step still bounds new windows: the role unloads it before it loads them, and a
    // late relay waits for the next step rather than load the same range again at once.
    let mut closing: Vec<Window> = Vec::new();
    for o in &inputs.open {
        if o.relays.is_empty() && o.idle_since.saturating_add(CLOSE_AFTER_S) <= clock {
            steps.push(Assign::Close(o.window));
            closing.push(o.window);
        } else {
            open.push(o.window);
        }
    }
    if inputs.credit == 0 {
        return steps;
    }
    let current = month(clock).t_from;
    let previous = month(current.saturating_sub(1)).t_from;
    let history: BTreeSet<u64> = open
        .iter()
        .flat_map(|w| months(*w))
        .filter(|&m| m != current && m != previous)
        .collect();
    // The months that get work. When the month changes, the old previous month becomes history while its sessions
    // run, so history can hold one month more: only the newest `HISTORY_MONTHS` get work, and the oldest closes once
    // its sessions end (docs/spec/collect.md#scheduler, rule 2).
    let mut hot: BTreeSet<u64> = history.iter().rev().take(HISTORY_MONTHS).copied().collect();
    let mut history_months = history.len();
    hot.extend([current, previous]);
    let mut taken: HashSet<RelayId> = inputs
        .open
        .iter()
        .flat_map(|o| o.relays.iter().copied())
        .collect();
    let mut queue: Vec<&Relay> = inputs
        .relays
        .iter()
        .filter(|r| match r.class {
            Class::Live => false,
            Class::Nip77 => r.room,
            Class::Paged => true,
        })
        .collect();
    queue.sort_by_key(|r| (!inputs.ways.visits(r.id), r.served, r.id));
    let mut memory = inputs.memory;
    let mut ways = inputs.ways.clone();
    for relay in queue {
        if taken.contains(&relay.id) || !ways.fits(relay.id) {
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
        let second = gap.t_to - 1;
        if closing.iter().any(|w| w.contains(second)) {
            continue;
        }
        let m = month(second);
        if !m.contains(second) {
            continue;
        }
        let window = match open.iter().find(|w| w.contains(second)) {
            Some(w) if hot.contains(&m.t_from) => *w,
            Some(_) => continue,
            None => {
                let new_month = !hot.contains(&m.t_from);
                if new_month && history_months >= HISTORY_MONTHS {
                    continue;
                }
                let room = free_around(m, second, &open, &closing, inputs.since, clock);
                let needs = |w| load(&inputs.density, w);
                let Some(w) = fit_around(room, second, memory, inputs.floor, needs) else {
                    continue;
                };
                memory = memory.saturating_sub(load(&inputs.density, w));
                if new_month {
                    hot.insert(m.t_from);
                    history_months += 1;
                }
                open.push(w);
                steps.push(Assign::Open(w));
                w
            }
        };
        // Within one month: an open window of the inputs can span months, a session never does.
        steps.push(Assign::History {
            relay: relay.id,
            window: Window {
                t_from: gap.t_from.max(window.t_from).max(m.t_from),
                t_to: gap.t_to,
            },
            class: if by_req { Class::Paged } else { relay.class },
        });
        taken.insert(relay.id);
        ways.take(relay.id);
    }
    steps
}

/// What history still asks `relay`: the newest stretch that no covered window holds of its range and of each of its
/// recovery windows, whole (docs/spec/collect.md#history-asks, #recovery-windows). The range goes from `top` down to
/// `since`, the depth limit and the highest top of a refused window that stops history; a recovery window is clipped
/// to the same bottom and to the clock, and on a NIP-77 relay it waits until its end is settled (`newest`): asked up to
/// there, the rest would be one more session at each step. A `refused_auth` or `refused_size` window that started
/// before `probed_at` stops nothing: a new probe asks it once more. Nothing is left on a relay that walks no history
/// (`Relay::walks_history`). `None`: the relay is done.
pub(crate) fn left(relay: &Relay, inputs: &Inputs) -> Option<Window> {
    if !relay.walks_history {
        return None;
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
        t_to: top(
            relay.cursor,
            relay.refused.iter().map(|r| r.top).min(),
            newest,
        ),
    };
    let settled = |w: &&Window| relay.class != Class::Nip77 || w.t_to <= newest;
    let asked: Vec<Window> = std::iter::once(range)
        .chain(relay.recovered.iter().filter(settled).map(|w| Window {
            t_from: w.t_from.max(bottom),
            t_to: w.t_to.min(newest),
        }))
        .collect();
    newest_gap(&asked, &relay.covered)
}

/// The `active` path relays of `registry` whose history the reference of their endpoint walks
/// (docs/spec/collect.md#one-walk): step 1 of the alias test found the host catch-all below their parent path. The
/// reference of an endpoint, a scheme, host and port, is its root URL while that is `active`, else its oldest `active`
/// URL, the one with the lowest id (docs/spec/census.md#alias-test; before v0.5 no root is an `alias`).
pub(crate) fn walked_by_reference(registry: &[RelayEndpoint]) -> HashSet<RelayId> {
    fn endpoint(k: &EndpointKey) -> (i32, &str, i32) {
        (k.host, k.scheme.as_str(), k.port)
    }
    let active = || {
        registry
            .iter()
            .filter(|r| r.relay.state == State::Active)
            .filter_map(|r| Some((r, endpoint(r.key.as_ref()?))))
    };
    // The root sorts before every path.
    let mut references = HashMap::new();
    for (r, endpoint) in active() {
        let path = canonical(&r.relay.url).is_ok_and(|u| !u.path().is_empty());
        let this = (path, r.relay.id);
        let first = references.entry(endpoint).or_insert(this);
        *first = this.min(*first);
    }
    active()
        .filter(|(r, endpoint)| {
            let catch_all = r
                .row
                .as_ref()
                .is_some_and(|e| matches!(e.step1, Step1::CatchAll(_)));
            catch_all && references[endpoint].1 != r.relay.id
        })
        .map(|(r, _)| r.relay.id)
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

/// The top of the range of a relay's history: its cursor; with none, the lowest top of its refused windows, also after
/// a new probe; with none either, the clock. Never above the clock (docs/spec/collect.md#recovery-windows). A history
/// session moves the cursor only when its written window starts below it.
pub(crate) fn top(cursor: Option<u64>, lowest_refused: Option<u64>, clock: u64) -> u64 {
    cursor.or(lowest_refused).unwrap_or(clock).min(clock)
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

/// The newest stretch of the union of `asked` that no covered window touches, whole: from its top down to the next
/// covered window or the bottom of its part of `asked`. History walks from the newest month back
/// (docs/spec/collect.md#scheduler).
pub(crate) fn newest_gap(asked: &[Window], covered: &[Window]) -> Option<Window> {
    let covered = merged(covered.iter().copied());
    for part in merged(asked.iter().copied()).iter().rev() {
        let mut top = part.t_to;
        let mut bottom = part.t_from;
        for c in covered.iter().rev() {
            if c.t_from >= top {
                continue;
            }
            if c.t_to >= top {
                top = c.t_from;
                continue;
            }
            bottom = bottom.max(c.t_to);
            break;
        }
        if bottom < top {
            return Some(Window {
                t_from: bottom,
                t_to: top,
            });
        }
    }
    None
}

/// The free range around `second` that `next` opens or cuts, with the windows of `inputs`.
pub(crate) fn free(second: u64, inputs: &Inputs) -> Window {
    let open: Vec<Window> = inputs.open.iter().map(|o| o.window).collect();
    free_around(
        month(second),
        second,
        &open,
        &[],
        inputs.since,
        inputs.clock,
    )
}

/// The largest range of month `m` around `second`, inside `[since, clock)`, that no open or closing window touches.
fn free_around(
    m: Window,
    second: u64,
    open: &[Window],
    closing: &[Window],
    since: u64,
    clock: u64,
) -> Window {
    let mut room = Window {
        t_from: m.t_from.max(since),
        t_to: m.t_to.min(clock),
    };
    for w in open.iter().chain(closing).filter(|w| !w.is_empty()) {
        if w.t_to <= second {
            room.t_from = room.t_from.max(w.t_to);
        } else if w.t_from > second {
            room.t_to = room.t_to.min(w.t_from);
        }
    }
    room
}

/// `room` when what it `needs` fits `memory`; else, with at least `floor` of memory, the largest of its `halves` around
/// `second` that fits. Taken again on the rest below each piece, it cuts `room` into pieces that each fit
/// (docs/spec/collect.md#dedupe-map, "The memory left"). `None`: not even one second fits, or the memory is below the
/// floor.
pub(crate) fn fit_around(
    room: Window,
    second: u64,
    memory: u64,
    floor: u64,
    needs: impl Fn(Window) -> u64,
) -> Option<Window> {
    let sizes = if memory < floor { 1 } else { usize::MAX };
    halves(room, second)
        .take(sizes)
        .find(|w| needs(*w) <= memory)
}

/// The least memory left in which a range is cut, of `share` bytes for the open windows, when the last cut was at `cut`.
/// Each cut takes about half of what is left, and each cut window is one more session for every relay: with no floor a
/// relay ahead of the others gets windows down to one second. With 1/16 about five windows share the memory; a larger
/// part makes the relays wait for the slowest window (docs/spec/collect.md#dedupe-map, "The least size of a cut").
/// Whatever the open windows free, a range is cut `CUT_WAIT_S` after the last one: no relay waits for the floor longer.
pub(crate) fn floor(share: u64, cut: u64, clock: u64) -> u64 {
    if cut.saturating_add(CUT_WAIT_S) <= clock {
        0
    } else {
        share / CUT_PART
    }
}

/// `room`, then the half of the one before that holds `second`, down to `second` alone.
pub(crate) fn halves(room: Window, second: u64) -> impl Iterator<Item = Window> {
    std::iter::successors((!room.is_empty()).then_some(room), move |w| {
        let mid = w.t_from + (w.t_to - w.t_from) / 2;
        let (t_from, t_to) = if second >= mid {
            (mid, w.t_to)
        } else {
            (w.t_from, mid)
        };
        (mid > w.t_from).then_some(Window { t_from, t_to })
    })
}

/// The bytes that loading `w` takes: each range of `density` in proportion to its overlap with `w`, rounded up.
pub(crate) fn load(density: &[(Window, u64)], w: Window) -> u64 {
    let total: u128 = density
        .iter()
        .filter(|(d, _)| !d.is_empty())
        .map(|&(d, bytes)| {
            let overlap = w.t_to.min(d.t_to).saturating_sub(w.t_from.max(d.t_from));
            (u128::from(bytes) * u128::from(overlap)).div_ceil(u128::from(d.t_to - d.t_from))
        })
        .sum();
    u64::try_from(total).unwrap_or(u64::MAX)
}

/// The month that holds `t`: `[0, 2020-01-01)` before 2020, as partition 0 holds every second there, else its UTC
/// month. One window per relay down to 1970 rather than 600 that add no part (docs/spec/collect.md#scheduler, rule 2).
fn month(t: u64) -> Window {
    if t < PARTITION_0_END {
        return Window {
            t_from: 0,
            t_to: PARTITION_0_END,
        };
    }
    let day = Date::from_days(i64::try_from(t / DAY_S).unwrap_or(i64::MAX));
    let next = day.next_month();
    Window {
        t_from: seconds(next.months_ago(1)),
        t_to: seconds(next),
    }
}

/// 2040-01-01 00:00 UTC: every second from it on is in partition 1 (docs/spec/data.md#partitions).
const PARTITION_1_START: u64 = 2_208_988_800;

/// The partition of `events` that holds `t`, as the chain names a month (`Hot::History`): 0 before 2020, 1 from 2040,
/// else `YYYYMM` of its UTC month (docs/spec/data.md#partitions).
pub(crate) fn partition(t: u64) -> u32 {
    if t < PARTITION_0_END {
        return 0;
    }
    if t >= PARTITION_1_START {
        return 1;
    }
    // `YYYY-MM-DD`: four digits of year from 2020 to 2039.
    let day = Date::from_days(i64::try_from(t / DAY_S).unwrap_or(i64::MAX)).to_string();
    let number = |range: std::ops::Range<usize>| day[range].parse::<u32>().unwrap_or(0);
    number(0..4) * 100 + number(5..7)
}

fn seconds(d: Date) -> u64 {
    u64::try_from(d.days()).unwrap_or(0).saturating_mul(DAY_S)
}

/// The starts of the months that `w` touches. It stops where the calendar of `Date` ends (year 9999): a month that
/// does not follow the one before ends the list rather than repeat it.
fn months(w: Window) -> impl Iterator<Item = u64> {
    let mut at = (!w.is_empty()).then(|| month(w.t_from));
    std::iter::from_fn(move || {
        let m = at?;
        at = Some(month(m.t_to)).filter(|n| m.t_to < w.t_to && n.t_from == m.t_to);
        Some(m.t_from)
    })
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashMap, HashSet};

    use bigbrotr_core::session::Status;
    use bigbrotr_core::{Class, RelayId, Window};
    use bigbrotr_net::addr::Reach;
    use bigbrotr_store::pg::rows::endpoint::{Endpoint, Random, Scheme, Step1};
    use bigbrotr_store::pg::{EndpointKey, Network, Registered, RelayEndpoint, State};
    use proptest::prelude::*;

    use super::{
        Assign, CLOSE_AFTER_S, HISTORY_MONTHS, Inputs, Open, Refused, Relay, Ways, fit_around,
        floor, free, left, load, month, months, next, walked_by_reference,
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

    /// The seconds of the scheduler month of `t` inside `[since, clock)` that hold `t` and no second of `windows`: the
    /// range that opens whole when it fits (docs/spec/collect.md#dedupe-map).
    fn free_range(t: u64, windows: &[Window], since: u64, clock: u64) -> Window {
        let start = plan_month(t);
        // 31 days after the start of a month is in the next month.
        let end = if t < Y2020 {
            Y2020
        } else {
            month_start(start + 31 * DAY)
        };
        let below = windows.iter().map(|o| o.t_to).filter(|&e| e <= t);
        let above = windows.iter().map(|o| o.t_from).filter(|&s| s > t);
        w(
            below.fold(start.max(since), u64::max),
            above.fold(end.min(clock), u64::min),
        )
    }

    /// The partition of `events` by the rule of `store::writer::partition`, written again: 0 before 2020, 1 from
    /// 2040-01-01, else `YYYYMM` of the day count of `calendar`.
    fn partition(t: u64) -> u32 {
        if t < Y2020 {
            return 0;
        }
        if t >= 2_208_988_800 {
            return 1;
        }
        let (_, year, month) = calendar(t);
        u32::try_from(year * 100 + month).unwrap()
    }

    fn w(t_from: u64, t_to: u64) -> Window {
        Window { t_from, t_to }
    }

    fn relay(id: u32, class: Class, served: u64) -> Relay {
        Relay {
            id: RelayId(id),
            class,
            cursor: None,
            served,
            room: true,
            depth_limit: None,
            covered: Vec::new(),
            broad_filters: false,
            probed_at: None,
            refused: Vec::new(),
            recovered: Vec::new(),
            walks_history: true,
        }
    }

    fn inputs(relays: Vec<Relay>) -> Inputs {
        Inputs {
            clock: NOW,
            since: 0,
            relays,
            open: Vec::new(),
            credit: 1 << 30,
            ways: Ways::free(100),
            nip77: true,
            memory: u64::MAX,
            floor: 0,
            density: Vec::new(),
        }
    }

    fn sessions(steps: &[Assign]) -> Vec<(RelayId, Window)> {
        steps
            .iter()
            .filter_map(|s| match s {
                Assign::History { relay, window, .. } => Some((*relay, *window)),
                _ => None,
            })
            .collect()
    }

    fn opened(steps: &[Assign]) -> Vec<Window> {
        steps
            .iter()
            .filter_map(|s| match s {
                Assign::Open(w) => Some(*w),
                _ => None,
            })
            .collect()
    }

    /// The seconds that history asks `r`, read from docs/spec/collect.md#history-asks and #recovery-windows, as
    /// windows that may overlap: its range, from its cursor (with none, the lowest top of its refused windows; with
    /// none either, the clock) down to `since`, its depth limit and the top of each refused window that stops it, and
    /// each recovery window above that bottom, up to the clock. For NIP-77 the last 10 minutes are no part of it, nor
    /// a recovery window that ends in them. A refused window stops history: `refused_age` always,
    /// `refused_auth` when it started at or after `probed_at`, `refused_size` so on a relay with the broad-filters
    /// flag.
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
        let lowest_refused = r.refused.iter().map(|f| f.top).min();
        let neg = r.class == Class::Nip77;
        let end = inputs.clock - if neg { 600 } else { 0 };
        let top = r.cursor.or(lowest_refused).unwrap_or(end).min(end);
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
    /// steps of `inputs`. Returns the open windows after the step.
    fn check_step(inputs: &Inputs, steps: &[Assign]) -> Vec<Window> {
        let first_other = steps
            .iter()
            .position(|s| !matches!(s, Assign::Close(_)))
            .unwrap_or(steps.len());
        assert!(
            steps[first_other..]
                .iter()
                .all(|s| !matches!(s, Assign::Close(_))),
            "a close after another step: {steps:?}"
        );
        let mut open: Vec<Window> = inputs.open.iter().map(|o| o.window).collect();
        let busy: HashSet<RelayId> = inputs
            .open
            .iter()
            .flat_map(|o| o.relays.iter().copied())
            .collect();
        let by_id: HashMap<RelayId, &Relay> = inputs.relays.iter().map(|r| (r.id, r)).collect();
        let mut started = HashSet::new();
        let mut new_load = 0u128;
        for s in steps {
            match s {
                Assign::Close(c) => {
                    let o = inputs.open.iter().find(|o| o.window == *c).unwrap();
                    assert!(o.relays.is_empty(), "closed with a running session");
                    assert!(
                        o.idle_since + 600 <= inputs.clock,
                        "closed before 10 min idle"
                    );
                    open.retain(|x| x != c);
                }
                Assign::Open(n) => {
                    assert!(!n.is_empty());
                    assert_eq!(
                        plan_month(n.t_from),
                        plan_month(n.t_to - 1),
                        "{n:?} spans months"
                    );
                    assert!(
                        n.t_to <= inputs.clock && n.t_from >= inputs.since,
                        "{n:?} outside [since, clock)"
                    );
                    for o in &inputs.open {
                        assert!(
                            o.window.t_to <= n.t_from || n.t_to <= o.window.t_from,
                            "{n:?} overlaps {o:?}"
                        );
                    }
                    for o in &open {
                        assert!(
                            o.t_to <= n.t_from || n.t_to <= o.t_from,
                            "{n:?} overlaps {o:?}"
                        );
                    }
                    let taken: Vec<Window> = inputs
                        .open
                        .iter()
                        .map(|o| o.window)
                        .chain(open.iter().copied())
                        .filter(|o| !o.is_empty())
                        .collect();
                    if *n != free_range(n.t_from, &taken, inputs.since, inputs.clock) {
                        assert!(
                            u128::from(inputs.memory)
                                >= new_load.saturating_add(u128::from(inputs.floor)),
                            "{n:?} is cut below the floor of {}",
                            inputs.floor
                        );
                    }
                    new_load += u128::from(load(&inputs.density, *n));
                    open.push(*n);
                }
                Assign::History {
                    relay,
                    window,
                    class,
                } => {
                    assert!(inputs.credit > 0, "a session at credit 0");
                    let r = by_id[relay];
                    assert!(r.walks_history, "history for {relay:?}, which walks none");
                    let size_top = r
                        .refused
                        .iter()
                        .any(|f| f.status == Status::RefusedSize && f.top == window.t_to);
                    if r.class == Class::Nip77 && !r.broad_filters && size_top {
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
                        !busy.contains(relay) && started.insert(*relay),
                        "two sessions of {relay:?}"
                    );
                    assert!(!window.is_empty());
                    assert!(
                        open.iter()
                            .any(|o| o.t_from <= window.t_from && window.t_to <= o.t_to),
                        "{window:?} in no open window"
                    );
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
            }
        }
        assert!(
            new_load <= u128::from(inputs.memory),
            "the new windows need {new_load} B of {}",
            inputs.memory
        );
        assert!(started.len() <= inputs.ways.places());
        for r in &inputs.relays {
            assert_eq!(
                left(r, inputs).is_some(),
                asks(r, inputs),
                "`left` of {r:?} against the seconds left"
            );
        }
        open
    }

    /// The months that hold work: the current and the previous month, and the month of each open window that was
    /// opened or got a session since the current month began. A window whose sessions all started before the month
    /// changed only drains: no session starts in it, and it closes when they end.
    fn hot_months(open: &[Window], worked: &HashMap<Window, u64>, clock: u64) -> BTreeSet<u64> {
        let current = plan_month(clock);
        let mut hot = BTreeSet::from([current, plan_month(current - 1)]);
        for o in open.iter().filter(|o| worked[o] >= current) {
            hot.insert(plan_month(o.t_from));
        }
        hot
    }

    proptest! {
        // Property: the partition that the plan gives the chain for a second is the partition of `events` for it
        // (docs/spec/data.md#partitions), at the month edges too. Source of truth: `partition` of this module, the
        // rule written again on the day count of `calendar`.
        #[test]
        fn partition_is_the_month_of_the_record(t in 1_500_000_000_u64..2_300_000_000, edge in any::<bool>()) {
            let t = if edge { month_start(t) } else { t };
            prop_assert_eq!(super::partition(t), partition(t));
            prop_assert_eq!(super::partition(t.saturating_sub(1)), partition(t.saturating_sub(1)));
        }
    }

    proptest! {
        // Property: over a simulated run (random relays, classes, coverage, cursors, depth limits, `since`, memory,
        // credit, sessions that end ok, interrupted or inconsistent, a clock that crosses months), after every step
        // at most 6 months are hot: the current, the previous, and at most 4 months of history with work since the
        // month began; a window whose sessions all started before the month changed gets no new session. No window
        // is assigned that a closed session covered, and every step keeps the rules of `check_step`.
        // Source of truth: docs/spec/collect.md#scheduler rule 2, #sessions (a written window is covered), #limits;
        // the months from the day count of `month_start`, not the calendar code of the plan.
        #[test]
        fn hot_months_at_most_six(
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
                        r.cursor = Some(clock - draw(&mut rng) % (400 * DAY));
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
            let density: Vec<(Window, u64)> = (0..draw(&mut rng) % 6)
                .map(|_| {
                    let to = clock + 400 * DAY - draw(&mut rng) % (1_200 * DAY);
                    (w(to - 1 - draw(&mut rng) % (90 * DAY), to), draw(&mut rng) % 4_000_000_000)
                })
                .collect();
            let mut open: Vec<Open> = Vec::new();
            let mut worked: HashMap<Window, u64> = HashMap::new();
            let mut running: Vec<(RelayId, Window)> = Vec::new();
            for _ in 0..40 {
                let memory = match draw(&mut rng) % 4 {
                    0 => 0,
                    1 => u64::MAX,
                    _ => draw(&mut rng) % 3_000_000_000,
                };
                let input = Inputs {
                    clock,
                    since,
                    relays: state.clone(),
                    open: open.clone(),
                    credit: if draw(&mut rng).is_multiple_of(8) { 0 } else { 1 << 30 },
                    ways: Ways::free(usize::try_from(draw(&mut rng) % 6).unwrap()),
                    nip77: !draw(&mut rng).is_multiple_of(4),
                    memory,
                    floor: if draw(&mut rng).is_multiple_of(2) { 0 } else { draw(&mut rng) % 200_000_000 },
                    density: density.clone(),
                };
                let steps = next(&input);
                let after = check_step(&input, &steps);
                for s in &steps {
                    match s {
                        Assign::Close(c) => open.retain(|o| o.window != *c),
                        Assign::Open(n) => {
                            open.push(Open { window: *n, relays: Vec::new(), idle_since: clock });
                            worked.insert(*n, clock);
                        }
                        Assign::History { relay, window, .. } => {
                            let o = open.iter_mut()
                                .find(|o| o.window.t_from <= window.t_from && window.t_to <= o.window.t_to)
                                .unwrap();
                            o.relays.push(*relay);
                            worked.insert(o.window, clock);
                            running.push((*relay, *window));
                        }
                    }
                }
                let hot = hot_months(&after, &worked, clock);
                prop_assert!(hot.len() <= 6, "hot months {:?} at {}", hot, clock);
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
                        r.cursor = Some(r.cursor.unwrap_or(c.t_to).min(c.t_from));
                    }
                    let o = open.iter_mut().find(|o| o.relays.contains(&id)).unwrap();
                    o.relays.retain(|x| *x != id);
                    o.idle_since = clock;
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

    // Property: a relay whose session would wait for a new connection gets no session and opens no window, so it holds no
    // month: with work in more months than the plan opens, all of the relays that wait, the next relay gets its month. Each
    // new connection of a host counts for one relay of it: the relays past the last one get no session either. Source of
    // truth: docs/spec/collect.md#limits ("History sockets") and #scheduler rule 2, the relays by hand. Hostile: the relays
    // that wait served the fewest bytes, so they come first.
    #[test]
    fn no_month_for_a_relay_that_waits() {
        let months = u32::try_from(HISTORY_MONTHS).unwrap();
        let mut relays = Vec::new();
        let mut top = NOV;
        for n in 0..months + 1 {
            top = month(top - 1).t_from;
            let mut r = relay(n, Class::Paged, u64::from(n));
            r.cursor = Some(top);
            relays.push(r);
        }
        let last = RelayId(months);
        let mut input = inputs(relays.clone());
        assert!(
            !sessions(&next(&input)).iter().any(|(r, _)| *r == last),
            "each relay in a month of its own: the last finds none"
        );
        input.ways = Ways::new(100);
        for r in &relays {
            let reach = if r.id == last {
                Reach::Dial(1)
            } else {
                Reach::Wait
            };
            input.ways.add(r.id, reach, "one.host");
        }
        let steps = next(&input);
        let started: Vec<RelayId> = sessions(&steps).iter().map(|(r, _)| *r).collect();
        assert_eq!(started, [last]);
        assert_eq!(steps.len(), 2, "one window opens: {steps:?}");

        // Three relays of one host with 2 connections left, and one of another host.
        let mut input = inputs(
            (1..=4)
                .map(|n| relay(n, Class::Paged, u64::from(n)))
                .collect(),
        );
        input.ways = Ways::new(100);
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

    // Property: a window whose load exceeds the memory left is cut until each piece fits; the pieces, taken newest
    // first, tile the window with no gap and no overlap; a window that fits is not cut; one second that does not fit
    // gives no window. Source of truth: docs/spec/collect.md#dedupe-map ("A window that does not fit in the memory
    // left is split"); the load by hand: bytes spread evenly over each density range.
    #[test]
    fn window_fits_memory() {
        let december = w(DEC, DEC + 31 * DAY);
        let cases = [
            (
                "1 B a second, 1,000,000 B",
                vec![(december, 31 * DAY)],
                1_000_000,
            ),
            (
                "one dense day",
                vec![
                    (december, 31 * DAY),
                    (w(DEC + 9 * DAY, DEC + 10 * DAY), 50_000_000),
                ],
                3_000_000,
            ),
            ("fits whole", vec![(december, 31 * DAY)], 31 * DAY),
            ("nothing loaded", Vec::new(), 0),
            ("u64::MAX bytes", vec![(december, u64::MAX)], u64::MAX / 2),
        ];
        for (name, density, memory) in cases {
            let mut pieces = Vec::new();
            let mut rest = december;
            while !rest.is_empty() {
                let needs = |w| load(&density, w);
                let piece = fit_around(rest, rest.t_to - 1, memory, memory, needs).unwrap();
                assert_eq!(
                    piece.t_to, rest.t_to,
                    "{name}: the piece holds the newest second"
                );
                assert!(piece.t_from >= rest.t_from && !piece.is_empty(), "{name}");
                pieces.push(piece);
                rest.t_to = piece.t_from;
            }
            for p in &pieces {
                let by_hand: u128 = density
                    .iter()
                    .map(|(d, b)| {
                        let overlap = p.t_to.min(d.t_to).saturating_sub(p.t_from.max(d.t_from));
                        (u128::from(*b) * u128::from(overlap))
                            .div_ceil(u128::from(d.t_to - d.t_from))
                    })
                    .sum();
                assert!(
                    by_hand <= u128::from(memory),
                    "{name}: {p:?} needs {by_hand} B"
                );
            }
            let total: u64 = pieces.iter().map(|p| p.t_to - p.t_from).sum();
            assert_eq!(total, 31 * DAY, "{name}: the pieces tile the month");
            if load(&density, december) <= memory {
                assert_eq!(pieces, vec![december], "{name}: cut although it fits");
            } else {
                assert!(pieces.len() > 1, "{name}");
            }
        }
        let one_a_second = |w: Window| w.t_to - w.t_from;
        assert_eq!(
            fit_around(december, NOW, 0, 0, one_a_second),
            None,
            "one second of 1 B in 0 B"
        );

        // Through the plan: the window it opens fits, holds the newest second of the relay, and its session is in it.
        let mut input = inputs(vec![relay(1, Class::Paged, 0)]);
        input.density = vec![(w(NOV, NOW), 10 * (NOW - NOV))];
        input.memory = 10 * DAY;
        let steps = next(&input);
        check_step(&input, &steps);
        let open = opened(&steps);
        assert_eq!(open.len(), 1);
        assert!(load(&input.density, open[0]) <= input.memory && open[0].t_to == NOW);
        assert_eq!(sessions(&steps), vec![(RelayId(1), open[0])]);
    }

    // Property: with less memory left than the floor a range opens whole or not at all; at the floor it is cut. A range
    // that needs less than the floor opens whole in what it needs; one second that does not fit opens nothing, whatever
    // the floor. In the plan, the relay that waits for the floor stops no other: one in another month opens it whole.
    // Source of truth: docs/spec/collect.md#dedupe-map ("The least size of a cut"), at 1 B a second.
    #[test]
    fn cut_only_from_the_floor() {
        let one_a_second = |w: Window| w.t_to - w.t_from;
        let range = w(DEC, DEC + 1_024);
        let last = DEC + 1_023;
        for (memory, floor, want) in [
            (1_024, 2_000, Some(range)),
            (1_023, 2_000, None),
            (100, 101, None),
            (100, 100, Some(w(last - 63, last + 1))),
            (1, 0, Some(w(last, last + 1))),
            (0, 0, None),
        ] {
            let got = fit_around(range, last, memory, floor, one_a_second);
            assert_eq!(got, want, "{memory} B left, a floor of {floor}");
        }

        let mut ahead = relay(1, Class::Paged, 0);
        ahead.covered = vec![w(DEC, NOW)];
        let mut other = relay(2, Class::Paged, 1);
        other.covered = vec![w(NOV, NOW)];
        let input = Inputs {
            memory: 1_000,
            floor: 1_001,
            density: vec![(w(DEC - 1, DEC), u64::MAX)],
            ..inputs(vec![ahead, other])
        };
        let steps = next(&input);
        check_step(&input, &steps);
        let october = w(month_start(NOV - 1), NOV);
        assert_eq!(sessions(&steps), vec![(RelayId(2), october)]);
    }

    // Property: a window that a slow relay never leaves holds 31/32 of the memory. The relay below it still reaches the
    // start of the month: it gets a window in what is left once in 30 min, and never sooner. With no window open the
    // memory left is the whole share, so a range is cut at once. Source of truth: docs/spec/collect.md#dedupe-map ("The
    // least size of a cut": 1/16 of the row, 30 min), by hand on the clock of the test.
    #[test]
    fn no_relay_waits_for_ever() {
        let share = 32 * DAY;
        assert_eq!(floor(share, NOW, NOW), 2 * DAY);
        assert_eq!(floor(share, NOW, NOW + 1_799), 2 * DAY);
        assert_eq!(floor(share, NOW, NOW + 1_800), 0);
        assert_eq!(floor(u64::MAX, 0, NOW), 0, "no cut yet");
        assert_eq!(
            floor(share, u64::MAX, NOW),
            2 * DAY,
            "a clock that went back"
        );
        assert!(floor(share, NOW, NOW) <= share);

        let held = w(NOV + 20 * DAY, DEC);
        let needs = |w: Window| w.t_to - w.t_from;
        let (mut clock, mut cut) = (NOW, NOW);
        let mut below = relay(1, Class::Paged, 0);
        below.covered = vec![w(NOV + 20 * DAY, NOW + 1_000 * DAY)];
        let mut open = vec![Open {
            window: held,
            relays: vec![RelayId(2)],
            idle_since: 0,
        }];
        let mut cuts = Vec::new();
        for _ in 0..5_000 {
            let used: u64 = open[1..].iter().map(|o| needs(o.window)).sum();
            let input = Inputs {
                clock,
                since: NOV,
                open: open.clone(),
                memory: DAY - used,
                floor: floor(share, cut, clock),
                density: vec![(w(NOV, DEC), 30 * DAY)],
                ..inputs(vec![below.clone()])
            };
            let steps = next(&input);
            check_step(&input, &steps);
            for s in steps {
                match s {
                    Assign::Close(c) => open.retain(|o| o.window != c),
                    Assign::Open(n) => {
                        if n != free(n.t_from, &input) {
                            cuts.push(clock);
                            cut = clock;
                        }
                        open.push(Open {
                            window: n,
                            relays: Vec::new(),
                            idle_since: clock,
                        });
                    }
                    Assign::History { window, .. } => below.covered.push(window),
                }
            }
            clock += 30;
        }
        assert!(all_covered(&below.covered, NOV, DEC), "{:?}", below.covered);
        assert!(cuts.len() >= 20, "{cuts:?}");
        assert!(cuts.windows(2).all(|c| c[1] - c[0] >= 1_800), "{cuts:?}");
    }

    // Property: history goes from the newest month back: a fresh relay asks from the clock down to the start of its
    // month; the next window is the newest gap below what its sessions covered; a depth limit, `since` and the cursor
    // bound it; when `since` moves back, only the gap below the covered months is asked.
    // Source of truth: docs/spec/collect.md#scheduler ("History walks from the most recent month back to since",
    // "Changes of since"), #spot-checks ("Depth limit").
    #[test]
    fn newest_gap_first() {
        let first = next(&inputs(vec![relay(1, Class::Nip77, 0)]));
        assert_eq!(
            first,
            vec![
                Assign::Open(w(DEC, NOW)),
                Assign::History {
                    relay: RelayId(1),
                    window: w(DEC, NOW - 600),
                    class: Class::Nip77
                },
            ]
        );

        // December and the top of November covered; the cursor at the start of December.
        let mut r = relay(1, Class::Paged, 0);
        r.cursor = Some(DEC);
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

        // `since` moved back below covered months: the cursor sits above them, so only the gap below is asked.
        let mut r = relay(1, Class::Paged, 0);
        r.cursor = Some(NOV + 10 * DAY);
        r.covered = vec![w(NOV - 40 * DAY, NOV - 10 * DAY)];
        let input = Inputs {
            since: NOV - 60 * DAY,
            ..inputs(vec![r])
        };
        let steps = next(&input);
        check_step(&input, &steps);
        assert_eq!(sessions(&steps), vec![(RelayId(1), w(NOV, NOV + 10 * DAY))]);
    }

    // Property (the race of a pure plan): a window idle for exactly 10 min closes in the same step in which a late
    // relay needs it; that relay waits for the next step and no window opens over the closing one. One second earlier
    // the relay joins the window and it stays open. The plan has no shared state; this instant is the one order
    // question its inputs can pose. Source of truth: docs/spec/collect.md#scheduler rule 2 ("a late relay waits").
    #[test]
    fn late_relay_waits() {
        let window = w(DEC, NOW - 3_600);
        let mut r = relay(1, Class::Paged, 0);
        r.covered = vec![w(NOW - 3_600, NOW)];
        let at = |idle_since| Inputs {
            open: vec![Open {
                window,
                relays: Vec::new(),
                idle_since,
            }],
            ..inputs(vec![r.clone()])
        };
        let closing = at(NOW - 600);
        let steps = next(&closing);
        check_step(&closing, &steps);
        assert_eq!(steps, vec![Assign::Close(window)]);

        let joining = at(NOW - 599);
        let steps = next(&joining);
        check_step(&joining, &steps);
        assert_eq!(
            steps,
            vec![Assign::History {
                relay: RelayId(1),
                window,
                class: Class::Paged
            }]
        );

        // A running session keeps the window open whatever its idle time.
        let busy = Inputs {
            open: vec![Open {
                window,
                relays: vec![RelayId(2)],
                idle_since: 0,
            }],
            ..inputs(vec![r.clone()])
        };
        assert_eq!(sessions(&next(&busy)), vec![(RelayId(1), window)]);
    }

    // Property: hostile inputs end in a step that keeps every rule: reversed and overlapping covered windows, a cursor
    // past the clock, a depth limit above the cursor, `since` past the clock, one relay id twice, open windows over
    // more than 6 months, density of u64::MAX bytes, memory 0. No panic, no loop, no session outside its range.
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
        future.cursor = Some(u64::MAX);
        let mut upside = relay(3, Class::Paged, 1);
        upside.cursor = Some(NOV);
        upside.depth_limit = Some(DEC);
        let twice = relay(4, Class::Paged, 2);
        let base = inputs(vec![
            odd.clone(),
            future.clone(),
            upside,
            twice.clone(),
            twice,
        ]);

        let cases = [
            ("odd relays", base.clone()),
            (
                "since past the clock",
                Inputs {
                    since: NOW + DAY,
                    ..base.clone()
                },
            ),
            (
                "memory 0, dense",
                Inputs {
                    memory: 0,
                    density: vec![(w(0, u64::MAX), u64::MAX)],
                    ..base.clone()
                },
            ),
            (
                "open over many months",
                Inputs {
                    open: vec![Open {
                        window: w(NOV - 400 * DAY, NOV - 200 * DAY),
                        relays: vec![RelayId(9)],
                        idle_since: 0,
                    }],
                    ..base.clone()
                },
            ),
            (
                "a window past year 9999",
                Inputs {
                    open: vec![Open {
                        window: w(NOV - DAY, u64::MAX),
                        relays: vec![RelayId(9)],
                        idle_since: 0,
                    }],
                    ..base.clone()
                },
            ),
        ];
        for (name, input) in cases {
            let steps = next(&input);
            check_step(&input, &steps);
            let ids: Vec<u32> = sessions(&steps).iter().map(|(r, _)| r.0).collect();
            assert!(!ids.contains(&1) && !ids.contains(&3), "{name}: {ids:?}");
            assert!(
                ids.iter().filter(|&&i| i == 4).count() <= 1,
                "{name}: {ids:?}"
            );
        }

        // After a month change, open windows in 5 months of history: no window opens in a sixth, the oldest gets no
        // new session (it drains), the newest 4 do.
        let starts = [40, 70, 130, 160, 190].map(|days| NOV - days * DAY);
        let wanting = |id, t: u64| Relay {
            cursor: Some(t),
            ..relay(id, Class::Paged, 0)
        };
        let input = Inputs {
            open: starts
                .iter()
                .map(|&t| Open {
                    window: w(t, t + DAY),
                    relays: vec![RelayId(9)],
                    idle_since: 0,
                })
                .collect(),
            ..inputs(vec![
                wanting(3, NOV - 100 * DAY),
                wanting(4, starts[4] + DAY),
                wanting(5, starts[3] + DAY),
                wanting(6, starts[2] + DAY),
                wanting(7, starts[1] + DAY),
                wanting(8, starts[0] + DAY),
            ])
        };
        let steps = next(&input);
        check_step(&input, &steps);
        assert_eq!(
            sessions(&steps),
            [(5, 3), (6, 2), (7, 1), (8, 0)]
                .map(|(id, i)| (RelayId(id), w(starts[i], starts[i] + DAY)))
        );
    }

    /// One relay walked by the plan from `input` until it asks nothing more, each session closed `ok` at once with its
    /// whole window written, the clock 10 min later at each step so the window of the step before closes. A window of
    /// `input` with a running session stays open: that session never ends. Every step keeps `check_step` and at most
    /// 6 hot months. Returns the windows asked, in order.
    fn walk(mut input: Inputs) -> Vec<Window> {
        let mut worked: HashMap<Window, u64> =
            input.open.iter().map(|o| (o.window, input.clock)).collect();
        let mut asked = Vec::new();
        for _ in 0..1_000 {
            let steps = next(&input);
            let after = check_step(&input, &steps);
            let clock = input.clock;
            for s in &steps {
                match s {
                    Assign::Close(c) => input.open.retain(|o| o.window != *c),
                    Assign::Open(n) => {
                        input.open.push(Open {
                            window: *n,
                            relays: Vec::new(),
                            idle_since: clock,
                        });
                        worked.insert(*n, clock);
                    }
                    Assign::History { relay, window, .. } => {
                        asked.push(*window);
                        let r = input.relays.iter_mut().find(|r| r.id == *relay).unwrap();
                        r.covered.push(*window);
                        r.cursor = Some(r.cursor.unwrap_or(window.t_to).min(window.t_from));
                        let o = input
                            .open
                            .iter_mut()
                            .find(|o| {
                                o.window.t_from <= window.t_from && window.t_to <= o.window.t_to
                            })
                            .unwrap();
                        o.idle_since = clock;
                        worked.insert(o.window, clock);
                    }
                }
            }
            let hot = hot_months(&after, &worked, clock);
            assert!(hot.len() <= 6, "hot months {hot:?} at {clock}");
            if steps.is_empty() && input.open.iter().all(|o| !o.relays.is_empty()) {
                return asked;
            }
            input.clock += CLOSE_AFTER_S;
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

    // Property: at most 6 months are hot at any step, with a clock that moves over a month change. On 2026-12-31 five
    // relays start in 2026-11, the previous month, and in the 4 months below it, and a sixth relay waits for 2026-06.
    // At the change 2026-11 becomes history, so 5 months of history are open: new sessions start in the newest 4 only,
    // and the window of the fifth, 2026-07, stays open while its session runs and closes 10 min after its end. No month
    // opens in its place until one of the 4 closes. Source of truth: docs/spec/collect.md#scheduler rule 2; the months
    // from the day count of `calendar`.
    #[test]
    fn history_months_four() {
        let wants = |id, month: usize| Relay {
            cursor: Some(months_back(month).t_to),
            ..relay(id, Class::Paged, 0)
        };
        let mut input = Inputs {
            clock: DEC + 31 * DAY - 2 * 3_600,
            ..inputs(
                (1..=6)
                    .map(|m| wants(u32::try_from(m).unwrap(), m))
                    .collect(),
            )
        };
        let mut worked: HashMap<Window, u64> = HashMap::new();
        // One step at the clock of `input`; its sessions run on. Returns the months of its closes, opens and sessions,
        // counted back from 2026-12.
        let mut step = |input: &mut Inputs| {
            let steps = next(input);
            let after = check_step(input, &steps);
            let back = |t: u64| (0..12).find(|&n| months_back(n).contains(t)).unwrap();
            let (mut closed, mut new, mut started) = (Vec::new(), Vec::new(), Vec::new());
            for s in &steps {
                match s {
                    Assign::Close(c) => {
                        input.open.retain(|o| o.window != *c);
                        closed.push(back(c.t_from));
                    }
                    Assign::Open(n) => {
                        input.open.push(Open {
                            window: *n,
                            relays: Vec::new(),
                            idle_since: input.clock,
                        });
                        new.push(back(n.t_from));
                    }
                    Assign::History { relay, window, .. } => {
                        let holds = |o: &&mut Open| o.window.contains(window.t_from);
                        let o = input.open.iter_mut().find(holds).unwrap();
                        o.relays.push(*relay);
                        worked.insert(o.window, input.clock);
                        started.push((relay.0, back(window.t_from)));
                    }
                }
            }
            let hot = hot_months(&after, &worked, input.clock);
            assert!(hot.len() <= 6, "hot months {hot:?} at {}", input.clock);
            (closed, new, started)
        };
        /// The sessions in the window of the month `n` months back end at the clock.
        fn end(input: &mut Inputs, n: usize) {
            let clock = input.clock;
            let in_it = |o: &&mut Open| o.window == months_back(n);
            let o = input.open.iter_mut().find(in_it).unwrap();
            o.relays.clear();
            o.idle_since = clock;
        }

        let nothing = (vec![], vec![], vec![]);
        let five: Vec<usize> = (1..=5).collect();
        assert_eq!(
            step(&mut input),
            (
                vec![],
                five.clone(),
                vec![(1, 1), (2, 2), (3, 3), (4, 4), (5, 5)]
            )
        );
        // Every hour, over the change to 2027-01.
        for _ in 0..4 {
            input.clock += 3_600;
            assert_eq!(step(&mut input), nothing, "at {}", input.clock);
        }
        assert_eq!(plan_month(input.clock), DEC + 31 * DAY);

        input.relays.extend(
            five.iter()
                .map(|&m| wants(10 + u32::try_from(m).unwrap(), m)),
        );
        let newest_4 = (vec![], vec![], vec![(11, 1), (12, 2), (13, 3), (14, 4)]);
        assert_eq!(step(&mut input), newest_4);

        end(&mut input, 5);
        input.relays.retain(|r| r.id != RelayId(5));
        input.clock += CLOSE_AFTER_S - 1;
        assert_eq!(step(&mut input), nothing);
        input.clock += 1;
        assert_eq!(step(&mut input), (vec![5], vec![], vec![]));
        input.clock += CLOSE_AFTER_S;
        assert_eq!(step(&mut input), nothing, "4 months of history are open");

        end(&mut input, 3);
        input.relays.retain(|r| ![3, 13].contains(&r.id.0));
        input.clock += CLOSE_AFTER_S;
        // Relay 6 waited first, by its id: 2026-06 opens, and 2026-07 waits.
        assert_eq!(step(&mut input), (vec![3], vec![6], vec![(6, 6)]));
    }

    // Property (hostile: slow relays): a session that never ends in each of the newest `held` months of history. Up to 3
    // of them stop no other relay: it covers each month down to `since`, also the held ones. With 4 it covers those
    // and waits above the fifth month. Source of truth: docs/spec/collect.md#scheduler rule 2, by hand.
    #[test]
    fn slow_relays_hold_their_months() {
        for held in 0..=4 {
            let open = (2..2 + held).map(|n| Open {
                window: months_back(n),
                relays: vec![RelayId(9)],
                idle_since: 0,
            });
            let asked = walk(Inputs {
                since: months_back(11).t_from,
                open: open.collect(),
                ..inputs(vec![relay(1, Class::Paged, 0)])
            });
            let last = if held == 4 { 5 } else { 11 };
            let want: Vec<Window> = std::iter::once(w(DEC, NOW))
                .chain((1..=last).map(months_back))
                .collect();
            assert_eq!(asked, want, "{held} months held");
        }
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
    // path, all 28 walk. The result of a parent path is of its relays alone, each scheme, host and port has a reference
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
    }

    // Property: the reference moves at the next step. While the root of a catch-all endpoint is `active` it alone walks.
    // Set `dormant`, the oldest `active` path walks, from its own cursor, and the other path does not; `active` again,
    // the root goes on from its cursor. A row that turns to "routes by path" makes every path walk from its own cursor.
    // Race: a session of a path that runs when the row says catch-all goes on, and its window stays open. Source of
    // truth: docs/spec/collect.md#one-walk, docs/spec/census.md#alias-test; the cursors by hand.
    #[test]
    fn reference_moves() {
        let at = |id, days: u64| Relay {
            cursor: Some(DEC - days * DAY),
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
    // 2005-01-01 gives `[2005-01-01, 2020-01-01)`; a memory that fits 1/8 of the load of partition 0 cuts it into pieces
    // inside it that tile it, each that fits; at a clock in 2020-01, partition 0 is the previous month: a window opens
    // there between other windows of it, up to them, and no month of history is counted. Source of truth:
    // docs/spec/collect.md#scheduler rule 2, #dedupe-map ("a window that does not fit is split"), #spot-checks ("Depth
    // limit"); the dates by hand: 1999-06-01 is 928,195,200 and 2005-01-01 is 1,104,537,600.
    #[test]
    fn overflow_edges() {
        let mut done = relay(1, Class::Paged, 0);
        done.cursor = Some(Y2020);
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

        let density = vec![(w(0, Y2020), 8 * Y2020)];
        let pieces = walk(Inputs {
            memory: Y2020,
            density: density.clone(),
            ..inputs(vec![done.clone()])
        });
        assert!(pieces.len() >= 8, "{pieces:?}");
        assert_eq!(pieces[0], w(Y2020 - Y2020 / 8, Y2020));
        for p in &pieces {
            assert!(p.t_to <= Y2020 && load(&density, *p) <= Y2020, "{p:?}");
        }
        assert!(all_covered(&pieces, 0, Y2020));
        assert_eq!(pieces.iter().map(|p| p.t_to - p.t_from).sum::<u64>(), Y2020);

        let jan = Y2020 + 14 * DAY;
        let busy = |window, id| Open {
            window,
            relays: vec![RelayId(id)],
            idle_since: 0,
        };
        let mut low = relay(1, Class::Nip77, 0);
        low.cursor = Some(1_000_000_000);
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
    // asked again whole at the next step, as after a restart with the same cursor; one stopped after it wrote
    // `[10^9, 2020-01-01)` gets `[0, 10^9)`; a relay covered down to `created_at` 0 gets nothing more. Source of truth:
    // docs/spec/collect.md#sessions (a written window is covered, nothing else), #scheduler ("History walks from the
    // most recent month back to since").
    #[test]
    fn partition_zero_after_a_stop() {
        let mut r = relay(1, Class::Paged, 0);
        r.cursor = Some(Y2020);
        r.covered = vec![w(Y2020, NOW)];
        assert_eq!(
            sessions(&next(&inputs(vec![r.clone()]))),
            vec![(RelayId(1), w(0, Y2020))]
        );

        r.covered.push(w(1_000_000_000, Y2020));
        r.cursor = Some(1_000_000_000);
        let input = inputs(vec![r.clone()]);
        let steps = next(&input);
        check_step(&input, &steps);
        assert_eq!(sessions(&steps), vec![(RelayId(1), w(0, 1_000_000_000))]);

        r.covered.push(w(0, 1_000_000_000));
        r.cursor = Some(0);
        assert_eq!(sessions(&next(&inputs(vec![r]))), vec![]);
    }

    /// A simulated history run: each step runs the plan on `input`, keeps `check_step` and applies the steps. Each
    /// session ends at once, by `answer` (`None`: `ok`, its window written; else that refusal, nothing written), and
    /// moves the cursor to the bottom of its written window when that is below the top of the range (the cursor, else
    /// the lowest refused top, else the clock: docs/spec/collect.md#recovery-windows). Then the clock moves on by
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
                        match answer(r, *window, *class) {
                            Some(status) => r.refused.push(Refused {
                                status,
                                top: window.t_to,
                                started_ms: i64::try_from(clock * 1000).unwrap(),
                            }),
                            None => {
                                let top = r
                                    .cursor
                                    .or(r.refused.iter().map(|f| f.top).min())
                                    .unwrap_or(clock);
                                r.covered.push(*window);
                                if window.t_from < top {
                                    r.cursor = Some(window.t_from);
                                }
                            }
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
        // window that stops history, while `probed_at` stays: no session at or below its top, and with no cursor none
        // above it either. After each move of `probed_at`, a `refused_auth` window and a `refused_size` window of a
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
                    if r.cursor.is_none() && let Some(low) = r.refused.iter().map(|f| f.top).min() {
                        prop_assert!(w.t_to <= low, "{:?} above the first refused top {} with no cursor", w, low);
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
        stopped.cursor = Some(stop);
        stopped.covered = vec![w(stop, start)];
        stopped.refused = vec![refused(Status::RefusedAge, stop)];
        let first_top = start - draw(&mut rng) % (10 * DAY);
        let mut first = relay(2, Class::Paged, 2);
        first.refused = vec![refused(Status::RefusedAuth, first_top)];
        let cursor = start - draw(&mut rng) % (20 * DAY);
        let mut walked = relay(3, Class::Nip77, 3);
        walked.cursor = Some(cursor);
        walked.covered = vec![w(cursor, start)];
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
                let top = r
                    .cursor
                    .or(r.refused.iter().map(|f| f.top).min())
                    .unwrap_or(clock)
                    .min(clock);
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
        // come at random steps above, across and below the top of the range and the stops of four relays: a fresh
        // one, one stopped by `refused_age` below its cursor, one whose first history session was refused, one with a
        // cursor and no stop. No session asks a second outside the range and the recovery windows or one that a closed
        // session covered (`check_step`); once no window comes, the plan asks until `left` gives nothing, and then each
        // second of each recovery window at or above `since` and above the highest stop is covered. `left` is none
        // exactly when no second is left (`check_step`). Source of truth: docs/spec/collect.md#recovery-windows and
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
        below.cursor = Some(DEC);
        below.covered = vec![w(DEC, NOW - 600)];
        assert_eq!(at(&below, NOW, NOV), Some(w(NOV, DEC)));

        let mut walked = fresh(Class::Nip77);
        walked.cursor = Some(day.t_from);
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

    // Property (plan::recovery_window_asked, pinned runs). The first four: near the end of the run a step asks nothing
    // and leaves no window open while relay 2 has a gap left: the step closes the idle window that holds the top of
    // that gap, and a late relay waits for the next step (`next`). The relay gets its session one step later, and the
    // run ends covered. The fifth: two recovery windows of one relay overlap, and one session asks a gap that lies in
    // both and in neither alone; each of its seconds is asked. Source of truth: as `recovery_window_asked`.
    #[test]
    fn recovery_window_asked_pinned_runs() {
        let failed: Vec<String> = [
            543_788_626_845_098_489,
            2_575_774_546_207_543_807,
            10_055_939_517_485_689_911,
            7_362_748_826_916_430_885,
            15_909_466_004_319_094_338,
        ]
        .into_iter()
        .filter_map(|seed| {
            Some(format!(
                "seed {seed}: {}",
                recovery_run(seed, 1_600_000_000).err()?
            ))
        })
        .collect();
        assert!(failed.is_empty(), "{failed:#?}");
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
        above.refused = vec![refused(Status::RefusedAuth, NOW + DAY, 0)];
        let mut below_since = relay(2, Class::Paged, 1);
        below_since.refused = vec![refused(Status::RefusedAge, NOV - 90 * DAY, 0)];
        let mut twice = relay(3, Class::Nip77, 2);
        twice.cursor = Some(DEC);
        twice.covered = vec![w(DEC, NOW)];
        twice.refused = vec![refused(Status::RefusedAuth, DEC, 5); 2];
        let mut future = relay(4, Class::Nip77, 3);
        future.cursor = Some(DEC);
        future.covered = vec![w(DEC, NOW)];
        future.probed_at = Some(i64::MAX);
        future.refused = vec![refused(Status::RefusedAuth, DEC, 5)];
        let mut first = relay(5, Class::Paged, 4);
        first.refused = vec![refused(Status::RefusedAuth, NOW - DAY, 5)];
        first.recovered = vec![w(NOW - 3_600, NOW + 60), w(NOV, NOV + DAY)];
        let input = Inputs {
            since: NOV - 30 * DAY,
            ..inputs(vec![above, below_since, twice, future, first])
        };
        let steps = next(&input);
        check_step(&input, &steps);
        // 1: a stop above the clock holds every second below it. 2: no cursor, and its first history session, refused,
        // ended below `since`: nothing is left. 3: the stop twice. 4: a probe after its start drops it, November is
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
        size.cursor = Some(DEC);
        size.covered = vec![w(DEC, NOW)];
        size.refused = vec![refused(Status::RefusedSize, DEC, 5)];
        let steps = next(&inputs(vec![size.clone()]));
        assert!(steps.contains(&Assign::History {
            relay: RelayId(6),
            window: w(NOV, DEC),
            class: Class::Paged
        }));
        size.covered.push(w(NOV, DEC));
        size.cursor = Some(NOV);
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
        size.cursor = Some(DEC);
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
        size.cursor = Some(DEC);
        size.covered = vec![w(DEC, NOW)];
        size.refused = vec![Refused {
            status: Status::RefusedSize,
            top: DEC,
            started_ms: 5,
        }];
        let mut neg = relay(2, Class::Nip77, 1);
        neg.cursor = Some(DEC);
        neg.covered = vec![w(DEC, NOW)];
        let mut paged = relay(3, Class::Paged, 2);
        paged.cursor = Some(DEC);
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
