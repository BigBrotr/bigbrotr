//! What the closed sessions of each relay say of its history, in RAM (docs/spec/collect.md#history-asks). One read of
//! `sessions` at the start of collect, then the sessions of each epoch once it is acknowledged (`chain::run`):
//! the same `add` takes both, so it never says more than the record.

use std::collections::{BTreeMap, HashMap};
use std::time::SystemTime;

use bigbrotr_core::session::Status;
use bigbrotr_core::{RelayId, SessionId, Window, unix_ms};
use serde::Deserialize;

use super::{AUDIT, JOINED, PRESENT, RETRY, REVISIT, SYNC};
use crate::writer::SessionMethod;
use crate::{Error, Store, ch_error};

/// The bytes served count the sessions that ended in this span (docs/spec/collect.md#scheduler, rule 3).
const SERVED_MS: i64 = 86_400_000;

/// The most windows that `Debts` has (start value): past them the two that are nearest become one, so what lies between
/// them is asked twice.
const DEBTS_MAX: usize = 64;

/// A closed session, as the coverage of its relay reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Closed {
    pub id: SessionId,
    pub relay: RelayId,
    pub method: SessionMethod,
    pub status: Status,
    /// A revisit of the recent window, by the note of its `filter` (docs/spec/collect.md#sessions). It is no part of the
    /// history of its relay: it stops nothing and gives no top, and only what it covers history does not ask again. No
    /// window and no clock tells it apart from a session of history.
    pub revisit: bool,
    /// The revisit is an audit (docs/spec/collect.md#audit). It can begin above the last revisit, so it does not say up to
    /// where revisits read.
    pub audit: bool,
    /// It asked the present state of people alone (docs/spec/collect.md#present-state): it covers these kinds and no other.
    pub present: bool,
    /// The operator asked its window (docs/spec/collect.md#relay-sync), which can lie anywhere: the history of its relay
    /// does not begin at its top.
    pub sync: bool,
    /// Refused for AUTH, and asked again (`retry` of its `filter`): the refusal stops nothing.
    pub retry: bool,
    /// `since` of its `filter`: the bottom of the window that it asked. `None`: the row says none, or it asked the kinds
    /// that joined a list alone (docs/spec/collect.md#joined-kinds).
    pub since: Option<u64>,
    /// The written window: exactly what the session covers.
    pub window: Window,
    /// `unclaimed` of its `filter`: what it read below `window` and does not claim.
    pub unclaimed: Option<Window>,
    /// `cut` of its `filter`: a NIP-77 piece that is not shown whole, which pages ask.
    pub cut: Option<Window>,
    pub started_ms: i64,
    pub ended_ms: i64,
    /// The events that it received.
    pub found: u64,
    pub bytes: u64,
    /// The ids that the relay listed by NIP-77 and did not serve.
    pub missing: u64,
}

impl Closed {
    /// It asked up to a second after its start, as only a recovery does: its `t_to` is `until` + 1 (docs/spec/collect.md
    /// #live, "The session of a recovery"), and a window of history ends at or below the clock of the plan.
    fn past_its_start(&self) -> bool {
        i128::from(self.window.t_to) * 1_000 > i128::from(self.started_ms)
    }

    /// A session of history or a revisit. One that a crash cut has no window at all, and says nothing.
    fn history(&self) -> bool {
        self.method != SessionMethod::Live && self.window.t_to > 0 && !self.past_its_start()
    }

    /// A session of history alone, by the rule `HISTORY` of the statements.
    fn receives(&self) -> bool {
        self.method != SessionMethod::Live && !self.revisit && !self.past_its_start()
    }

    /// The relay answered: the session covers a window, or its end says something of the relay. One that lost its
    /// connection, found no credit or met a pause of the host says nothing.
    fn tells(&self) -> bool {
        !self.window.is_empty()
            || self.unclaimed.is_some()
            || matches!(
                self.status,
                Status::RefusedAge
                    | Status::RefusedAuth
                    | Status::RefusedSize
                    | Status::Violation
                    | Status::Inconsistent
            )
    }

    /// The asked window of a live recovery. A row whose `since` is missing or not below its `t_to` gives none: a parse
    /// error never opens a window from 0.
    fn recovery(&self) -> Option<Window> {
        let asked = Window {
            t_from: self.since?,
            t_to: self.window.t_to,
        };
        (self.method == SessionMethod::Req && self.past_its_start() && !asked.is_empty())
            .then_some(asked)
    }
}

/// The history sessions of a relay that ended `refused_age`, `refused_auth` or `refused_size` at one top, or have a `cut`
/// there, which is a refused size too: pages ask it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refused {
    pub status: Status,
    /// `t_to` of the window.
    pub top: u64,
    /// When the newest of them started, Unix milliseconds.
    pub started_ms: i64,
}

/// The written windows of the sessions that asked one set of kinds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Windows {
    /// Of those that lack no id, sorted, each run that overlaps or touches as one.
    whole: Vec<Window>,
    /// Of the others and of the unclaimed ones, sorted.
    lacking: Vec<Lacking>,
}

/// A window that history asks once more after each probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Lacking {
    window: Window,
    /// The start of its last session, Unix milliseconds.
    started_ms: i64,
    /// No session claims it; else its relay did not serve every id that it listed there.
    unclaimed: bool,
}

impl Lacking {
    /// History does not ask it before the next probe.
    fn waits(&self, probed_at: Option<i64>, refuses: bool) -> bool {
        (refuses && self.unclaimed) || probed_at.is_none_or(|p| self.started_ms >= p)
    }
}

impl Windows {
    /// What history does not ask again (`History::covered`).
    fn covered(&self, probed_at: Option<i64>, refuses: bool) -> Vec<Window> {
        let mut covered = self.whole.clone();
        for l in self.lacking.iter().filter(|l| l.waits(probed_at, refuses)) {
            cover(&mut covered, l.window);
        }
        covered
    }

    /// The written window of `s`: whole, or lacking the ids that its relay did not serve. A lacking window that a whole
    /// one holds, or a later lacking one, says nothing more.
    fn cover(&mut self, s: &Closed) {
        let written = (s.missing > 0).then_some((s.window, false));
        if written.is_none() {
            cover(&mut self.whole, s.window);
        }
        let unclaimed = s.unclaimed.map(|w| (w, true));
        for (window, unclaimed) in written.into_iter().chain(unclaimed) {
            let new = Lacking {
                window,
                started_ms: s.started_ms,
                unclaimed,
            };
            let says = |a: &Lacking, b: &Lacking| {
                let holds = a.window.t_from <= b.window.t_from && b.window.t_to <= a.window.t_to;
                holds && a.started_ms >= b.started_ms
            };
            if !window.is_empty() && !self.lacking.iter().any(|old| says(old, &new)) {
                self.lacking.retain(|old| !says(&new, old));
                let at = (self.lacking).partition_point(|l| key(&l.window) < key(&window));
                self.lacking.insert(at, new);
            }
        }
        let whole = &self.whole;
        self.lacking.retain(|l| !holds(whole, &l.window));
    }
}

/// What sessions asked, less what each claimed itself and what sessions that began after it claimed: never less what an
/// earlier one claimed, as a relay can have got an event there since (docs/spec/collect.md#owed). A session that comes
/// before one that began earlier can leave a second here that is paid; it takes none away. Sorted, no two that overlap, at
/// most `DEBTS_MAX`; each with when its session began.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Debts(Vec<(Window, Began)>);

/// The start of a session, Unix milliseconds. Of two in one millisecond the one with the higher id began later.
type Began = (i64, SessionId);

impl Debts {
    /// A session that began at `began` asked `w`.
    fn owes(&mut self, w: Window, began: Began) {
        self.pays(w, began);
        let windows: Vec<Window> = self.0.iter().map(|(w, _)| *w).collect();
        // The seconds that a session that began later owes are its own.
        let more = gaps(&[w], &windows).into_iter().map(|w| (w, began));
        self.0.extend(more);
        self.0.sort_unstable_by_key(|(w, _)| key(w));
        while self.0.len() > DEBTS_MAX {
            let between = |i: &usize| self.0[i + 1].0.t_from - self.0[*i].0.t_to;
            let Some(nearest) = (0..self.0.len() - 1).min_by_key(between) else {
                return;
            };
            let (above, of_above) = self.0.remove(nearest + 1);
            let (below, of_both) = &mut self.0[nearest];
            (below.t_to, *of_both) = (above.t_to, of_above.max(*of_both));
        }
    }

    /// A session that began at `began` claims `w`.
    fn pays(&mut self, w: Window, began: Began) {
        let debts = std::mem::take(&mut self.0).into_iter();
        self.0 = debts
            .flat_map(|(debt, of)| {
                match of <= began {
                    true => gaps(&[debt], &[w]),
                    false => vec![debt],
                }
                .into_iter()
                .map(move |w| (w, of))
            })
            .collect();
    }

    /// Sorted, no two that touch, without `named`, which is sorted so too.
    fn less(&self, named: &[Window]) -> Vec<Window> {
        let mut owed = Vec::new();
        self.0.iter().for_each(|(w, _)| cover(&mut owed, *w));
        gaps(&owed, named)
    }
}

/// What the closed sessions of one relay say of its history.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct History {
    /// Of its history sessions and revisits.
    every: Windows,
    /// Of its sessions of the present state of people, which cover its kinds alone.
    present: Windows,
    /// By `status` and `top`.
    pub refused: Vec<Refused>,
    /// What its live recoveries asked, as each asks one page: history asks it (docs/spec/collect.md#recovery-windows).
    recovered: Debts,
    /// The highest top down from which a revisit read, but no audit: it covered a window there, or does not claim it
    /// (`Closed::unclaimed`).
    pub revisited: Option<u64>,
    /// What its revisits asked (docs/spec/collect.md#recent-walk, "The rest"), but no audit.
    revisits: Debts,
    /// The last revisit that it refused.
    denied: Option<Refused>,
    /// Its first history session with an answer (`Closed::tells`) that the operator did not ask: the start, the id and
    /// the top of the window.
    first: Option<(i64, SessionId, u64)>,
}

impl History {
    /// The top of the range of its history: that of its first history session with an answer, as live and the revisits
    /// bring what is newer. `None`: it had none.
    pub fn top(&self) -> Option<u64> {
        self.first.map(|(_, _, top)| top)
    }

    /// The windows that history does not ask again, when the last probe of the relay was at `probed_at`, Unix
    /// milliseconds: the written ones, but for that of a session before the probe whose relay did not serve every id
    /// that it listed there, or that does not claim what it read. It is asked once more, as a window that the relay refused
    /// (docs/spec/collect.md#history-asks); but for the unclaimed ones of a relay that `refuses` broad filters still, as
    /// nothing else would come of it.
    pub fn covered(&self, probed_at: Option<i64>, refuses: bool) -> Vec<Window> {
        self.every.covered(probed_at, refuses)
    }

    /// As `covered`, the windows in which the sessions of the present state asked its kinds.
    pub fn present(&self, probed_at: Option<i64>, refuses: bool) -> Vec<Window> {
        self.present.covered(probed_at, refuses)
    }

    /// What its sessions owe (`Debts`), without the places that no session claims, which wait for the next probe, by
    /// `probed_at` and `refuses` as in `covered`: the newest window with a second at `recent` or later that a revisit asked,
    /// which the revisits ask, with the status by which the relay refused it since that probe; and what history asks, sorted,
    /// no two that touch: those of the revisits below `recent`, and those of the live recoveries.
    pub fn owed(
        &self,
        recent: u64,
        probed_at: Option<i64>,
        refuses: bool,
    ) -> (Option<(Window, Option<Status>)>, Vec<Window>) {
        let mut named = Vec::new();
        let waits = |l: &&Lacking| l.unclaimed && l.waits(probed_at, refuses);
        let places = self.every.lacking.iter().filter(waits);
        places.for_each(|l| cover(&mut named, l.window));
        let mut old = self.revisits.less(&named);
        let new = old.split_off(old.partition_point(|w| w.t_to <= recent));
        let rest = new.last().map(|rest| {
            let holds = |r: &Refused| {
                r.top >= rest.t_to && probed_at.is_none_or(|probed| r.started_ms >= probed)
            };
            (*rest, self.denied.filter(holds).map(|r| r.status))
        });
        for w in self.recovered.less(&named) {
            cover(&mut old, w);
        }
        (rest, old)
    }

    /// Takes one session more. The order of the sessions changes nothing but what is owed (`Debts`).
    fn add(&mut self, s: &Closed) {
        let began = (s.started_ms, s.id);
        if s.present {
            if s.history() {
                self.present.cover(s);
                self.refuse(s);
            }
            return;
        }
        if s.history() {
            self.every.cover(s);
            if s.revisit {
                let read = !s.window.is_empty() || s.unclaimed.is_some();
                let top = (read && !s.audit).then_some(s.window.t_to);
                self.revisited = self.revisited.max(top);
                if !s.audit {
                    let asked = Window {
                        t_from: s.since.unwrap_or(s.window.t_to),
                        t_to: s.window.t_to,
                    };
                    self.denies(s, asked.t_to);
                    self.revisits.owes(asked, began);
                }
            } else {
                let begins = s.tells() && !s.sync;
                let first = begins.then_some((s.started_ms, s.id, s.window.t_to));
                self.first = self.first.into_iter().chain(first).min();
                self.refuse(s);
            }
            for debts in [&mut self.revisits, &mut self.recovered] {
                debts.pays(s.window, began);
            }
        }
        if let Some(asked) = s.recovery() {
            self.recovered.owes(asked, began);
        }
    }

    /// The relay refused what the revisit `s` asked up to `top`, or its set was cut there.
    fn denies(&mut self, s: &Closed, top: u64) {
        let is_refused = matches!(
            s.status,
            Status::RefusedAge | Status::RefusedAuth | Status::RefusedSize
        );
        let (status, top) = match s.cut {
            Some(cut) => (Status::RefusedSize, cut.t_to),
            None if is_refused => (s.status, top),
            None => return,
        };
        let refused = Refused {
            status,
            top,
            started_ms: s.started_ms,
        };
        let at = |r: &Refused| (r.started_ms, r.top, u8::from(r.status));
        self.denied = self.denied.into_iter().chain([refused]).max_by_key(at);
    }

    /// A refused range of several months says nothing of the months: history asks the newest of them alone, and that
    /// answer counts (docs/spec/collect.md#ranges).
    fn refuse(&mut self, s: &Closed) {
        let asked = Window {
            t_from: s.since.unwrap_or(s.window.t_from),
            t_to: s.window.t_to,
        };
        let (status, asked) = match s.cut {
            Some(cut) => (Status::RefusedSize, cut),
            None => (s.status, asked),
        };
        if !matches!(
            status,
            Status::RefusedAge | Status::RefusedAuth | Status::RefusedSize
        ) || s.retry
            || s.unclaimed.is_some()
            || asked.spans_months()
        {
            return;
        }
        let refused = Refused {
            status,
            top: asked.t_to,
            started_ms: s.started_ms,
        };
        let of = |r: &Refused| (u8::from(r.status), r.top);
        match self.refused.binary_search_by_key(&of(&refused), of) {
            Ok(at) => {
                let started_ms = &mut self.refused[at].started_ms;
                *started_ms = (*started_ms).max(s.started_ms);
            }
            Err(at) => self.refused.insert(at, refused),
        }
    }
}

fn key(w: &Window) -> (u64, u64) {
    (w.t_from, w.t_to)
}

/// One of `covered`, which is sorted with no two windows that touch, holds `w`.
fn holds(covered: &[Window], w: &Window) -> bool {
    let at = covered.partition_point(|c| c.t_to < w.t_to);
    covered.get(at).is_some_and(|c| c.t_from <= w.t_from)
}

/// Adds `w` to `covered`, which is sorted with no two windows that touch, and keeps it so.
fn cover(covered: &mut Vec<Window>, mut w: Window) {
    if w.is_empty() {
        return;
    }
    let touched = covered.partition_point(|c| c.t_to < w.t_from)
        ..covered.partition_point(|c| c.t_from <= w.t_to);
    if let (Some(first), Some(last)) = (
        covered[touched.clone()].first(),
        covered[touched.clone()].last(),
    ) {
        w.t_from = w.t_from.min(first.t_from);
        w.t_to = w.t_to.max(last.t_to);
    }
    covered.splice(touched, [w]);
}

/// The parts of `asked` that no window of `covered` holds, the oldest first. Both are sorted with no two windows that
/// touch.
pub fn gaps(asked: &[Window], covered: &[Window]) -> Vec<Window> {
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

/// The coverage of every relay.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Coverage {
    relays: HashMap<RelayId, History>,
    /// The sessions of every method that ended in the last 24 h, by their end (`served`, `pace_since`).
    ended: BTreeMap<(i64, SessionId), Ended>,
    /// Per relay, the events that the sessions of its range received; those of its sessions of the present state and of the
    /// operator (`Closed::present`, `Closed::sync`), which can lie below that range, of all relays together; and the bytes
    /// of all of them.
    events: HashMap<RelayId, u64>,
    apart: u64,
    /// Per relay, what each session of the operator covered, with its events: those inside the range are of its months.
    syncs: HashMap<RelayId, BTreeMap<SessionId, (Window, u64)>>,
    bytes: u64,
}

/// What a session of the last 24 h gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ended {
    relay: RelayId,
    started_ms: i64,
    bytes: u64,
    /// The events of a session of the range of history (`Coverage::events`); 0 of another one.
    events: u64,
}

/// What history has received since the first start: the sums of its closed sessions. An event counts once for each relay
/// that sent it. No revisit counts: it asks again what live or history brought.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Received {
    pub events: u64,
    /// Without the bodies that a NIP-77 session asks by id (docs/spec/data.md#fetch-bytes).
    pub bytes: u64,
}

/// What the sessions of the range of a relay, or of a host, received in a part of the last 24 h
/// (docs/spec/flow.md#history-days).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pace {
    pub events: u64,
    /// Bit `n`: a session that brought events was open in the hour `n` of that part.
    pub hours: u32,
}

impl Coverage {
    pub fn add(&mut self, s: &Closed) {
        self.add_since(s, i64::MIN);
    }

    /// A revisit of `relay` that starts after `at_ms` was to ask `w` and does not (docs/spec/collect.md#recent-walk, "The
    /// rest"). No row says so: after a restart the revisits ask it only as far as the recent window goes.
    pub fn leave(&mut self, relay: RelayId, w: Window, at_ms: i64) {
        let of = self.relays.entry(relay).or_default();
        of.revisits.owes(w, (at_ms, SessionId(u64::MAX)));
    }

    /// `add`, with what a session that ended at `oldest_ms` or later gave in the last 24 h alone.
    fn add_since(&mut self, s: &Closed, oldest_ms: i64) {
        let of_range = s.receives() && !s.present && !s.sync;
        let events = if of_range { s.found } else { 0 };
        let ended = Ended {
            relay: s.relay,
            started_ms: s.started_ms,
            bytes: s.bytes,
            events,
        };
        // A session that comes twice is one of the last 24 h.
        let twice =
            s.ended_ms >= oldest_ms && self.ended.insert((s.ended_ms, s.id), ended).is_some();
        if s.method != SessionMethod::Live && !twice {
            self.relays.entry(s.relay).or_default().add(s);
        }
        if s.receives() && !twice {
            let sum = match of_range {
                true => self.events.entry(s.relay).or_default(),
                false => &mut self.apart,
            };
            *sum = sum.saturating_add(s.found);
            self.bytes = self.bytes.saturating_add(s.bytes);
            if s.sync {
                let syncs = self.syncs.entry(s.relay).or_default();
                syncs.insert(s.id, (s.window, s.found));
            }
        }
    }

    pub fn received(&self) -> Received {
        let events = self.events.values();
        Received {
            events: events.fold(self.apart, |sum, n| sum.saturating_add(*n)),
            bytes: self.bytes,
        }
    }

    /// The events that the sessions of `range`, the range of `relay`, received, with those of the operator inside it.
    pub fn events(&self, relay: RelayId, range: Window) -> u64 {
        let events = self.events.get(&relay).copied().unwrap_or(0);
        let syncs = self.syncs.get(&relay).into_iter();
        syncs
            .flat_map(BTreeMap::values)
            .filter(|(w, _)| range.t_from <= w.t_from && w.t_to <= range.t_to)
            .fold(events, |sum, (_, n)| sum.saturating_add(*n))
    }

    /// What history received from each relay since `from_ms`, an instant of the last 24 h, by the end of each session; a
    /// relay that gave no event is not in it.
    pub fn pace_since(&self, from_ms: i64) -> HashMap<RelayId, Pace> {
        const HOUR_MS: i64 = 3_600_000;
        let hour = |ms: i64| {
            u32::try_from(ms.saturating_sub(from_ms) / HOUR_MS)
                .unwrap_or(0)
                .min(23)
        };
        let mut since: HashMap<RelayId, Pace> = HashMap::new();
        for ((ended_ms, _), e) in self.ended.range((from_ms, SessionId(0))..) {
            if e.events > 0 {
                let pace = since.entry(e.relay).or_default();
                pace.events = pace.events.saturating_add(e.events);
                for h in hour(e.started_ms)..=hour(*ended_ms) {
                    pace.hours |= 1 << h;
                }
            }
        }
        since
    }

    /// What the sessions of `relay` say, with those of `more`: the ones whose epoch is not acknowledged yet.
    pub fn of<'a>(&self, relay: RelayId, more: impl IntoIterator<Item = &'a Closed>) -> History {
        let mut history = self.relays.get(&relay).cloned().unwrap_or_default();
        for s in more {
            history.add(s);
        }
        history
    }

    /// Per relay with one, the bytes of its sessions that ended in the 24 h up to `at`, both ends in: the order of the
    /// history credit (docs/spec/collect.md#scheduler, rule 3).
    pub fn served(&mut self, at: SystemTime) -> BTreeMap<RelayId, u64> {
        let to_ms = unix_ms(at);
        let oldest = (to_ms.saturating_sub(SERVED_MS), SessionId(0));
        self.ended = self.ended.split_off(&oldest);
        let mut served: BTreeMap<RelayId, u64> = BTreeMap::new();
        for e in self
            .ended
            .range(..=(to_ms, SessionId(u64::MAX)))
            .map(|e| e.1)
        {
            let sum = served.entry(e.relay).or_default();
            *sum = sum.saturating_add(e.bytes);
        }
        served
    }
}

/// A row of `sessions`, as the read of the record and the acknowledged epochs give it.
#[derive(clickhouse::Row, Deserialize)]
pub(crate) struct Row {
    pub(crate) id: u64,
    pub(crate) relay: u32,
    pub(crate) of_method: i8,
    pub(crate) of_status: i8,
    pub(crate) revisit: bool,
    pub(crate) audit: bool,
    pub(crate) present: bool,
    pub(crate) sync: bool,
    pub(crate) retry: bool,
    pub(crate) joined: bool,
    pub(crate) since: Option<u64>,
    pub(crate) unclaimed: Vec<u64>,
    pub(crate) cut: Vec<u64>,
    pub(crate) t_from: u64,
    pub(crate) t_to: u64,
    pub(crate) started_ms: i64,
    pub(crate) ended_ms: i64,
    pub(crate) found: u64,
    pub(crate) bytes: u64,
    pub(crate) missing: u64,
}

/// What a `Row` has of the `filter` of its session.
#[derive(Default, Deserialize)]
pub(crate) struct Note {
    pub(crate) since: Option<u64>,
    #[serde(default)]
    pub(crate) revisit: bool,
    #[serde(default)]
    pub(crate) audit: bool,
    #[serde(default)]
    pub(crate) present: bool,
    #[serde(default)]
    pub(crate) sync: bool,
    #[serde(default)]
    pub(crate) retry: bool,
    pub(crate) joined: Option<i64>,
    #[serde(default)]
    pub(crate) unclaimed: Vec<u64>,
    #[serde(default)]
    pub(crate) cut: Vec<u64>,
}

/// The window `[t_from, t_to]` of a note; none of another form.
fn noted(note: &[u64]) -> Option<Window> {
    let &[t_from, t_to] = note else { return None };
    Some(Window { t_from, t_to }).filter(|w| !w.is_empty())
}

impl Row {
    /// `None`: the session is open.
    pub(crate) fn closed(self) -> Option<Closed> {
        let status = Status::try_from(u8::try_from(self.of_status).ok()?).ok()?;
        (status != Status::Open).then_some(Closed {
            id: SessionId(self.id),
            relay: RelayId(self.relay),
            // The numbers of the column (migrations/clickhouse/0001_record.sql).
            method: match self.of_method {
                1 => SessionMethod::Live,
                2 => SessionMethod::Req,
                3 => SessionMethod::Neg,
                _ => return None,
            },
            status,
            revisit: self.revisit,
            audit: self.audit,
            present: self.present,
            sync: self.sync,
            retry: self.retry,
            since: self.since.filter(|_| !self.joined),
            window: Window {
                t_from: self.t_from,
                t_to: self.t_to,
            },
            unclaimed: noted(&self.unclaimed),
            cut: noted(&self.cut),
            started_ms: self.started_ms,
            ended_ms: self.ended_ms,
            found: self.found,
            bytes: self.bytes,
            missing: self.missing,
        })
    }
}

impl Store {
    /// The coverage of every relay by the closed sessions of the record, with the bytes served up to `at`.
    pub async fn coverage(&self, at: SystemTime) -> Result<Coverage, Error> {
        let at_read = "read the coverage of the relays";
        let oldest_ms = unix_ms(at).saturating_sub(SERVED_MS);
        // JSONExtract alone reads `"123"`, `1.5` and `true` as numbers; collect writes `since` as a JSON integer.
        let mut rows = self
            .clickhouse()
            .query(&format!(
                "SELECT id, relay, toInt8(method) AS of_method, toInt8(status) AS of_status, {REVISIT} AS revisit, {AUDIT} AS audit, \
                   {PRESENT} AS present, \
                   {SYNC} AS sync, {RETRY} AS retry, {JOINED} AS joined, \
                   if(JSONType(filter, 'since') IN ('Int64', 'UInt64'), \
                     JSONExtract(filter, 'since', 'Nullable(UInt64)'), NULL) AS since, \
                   JSONExtract(filter, 'unclaimed', 'Array(UInt64)') AS unclaimed, \
                   JSONExtract(filter, 'cut', 'Array(UInt64)') AS cut, t_from, t_to, toUnixTimestamp64Milli(started) AS started_ms, \
                   toUnixTimestamp64Milli(ended) AS ended_ms, found, bytes, missing \
                 FROM sessions FINAL WHERE status != 'open' AND (method != 'live' OR ended_ms >= ?) \
                 ORDER BY toYYYYMM(started, 'UTC'), relay, started, id"
            ))
            .bind(oldest_ms)
            .fetch::<Row>();
        let mut coverage = Coverage::default();
        while let Some(row) = rows.next().await.map_err(ch_error(at_read))? {
            // The read passes every session of the record: it holds the bytes of a day of them alone.
            if let Some(s) = row.closed() {
                coverage.add_since(&s, oldest_ms);
            }
        }
        Ok(coverage)
    }
}
