//! The end of a NIP-77 session by its unserved ids (docs/spec/collect.md#nip77, "Unserved ids"). No I/O and no clock:
//! the role gives the `Tally` of a session the size of the relay's set in each piece, its wanted ids, each id whose
//! third attempt failed, what came of the known ids that its samples asked, and each sighting on its relay that the
//! chain holds, and writes the `End` as its final row. `Tallies` holds
//! the Tally of every open NEG session, so that the third failure of an id reaches each session that holds it and whose
//! relay was asked for it, and a sighting the sessions of its relay.
//!
//! The count is made once, at the end, from two facts and not from their order: an id counts when it failed and has
//! no acked sighting then. So a body and the third failure never race. The Tally keeps the facts only for its wanted
//! ids, the open ones and the failed ones, and for the known ids that the relay did not serve to its samples: so this
//! memory follows the wanted rows of the session and not its need ids.

use std::collections::HashMap;

use bigbrotr_core::session::Status;
use bigbrotr_core::{EventId, RelayId, SessionId, Window};
use bigbrotr_store::coverage::Cut;
use prometheus_client::metrics::counter::Counter;

use crate::collect::memory::{Charge, FIRST};

/// What a wanted id of a running session takes in RAM while it is open or failed (docs/spec/flow.md#history-memory): its
/// slot here and its places in the body fetch (`fetch::Fetch`: the entry with its three sets, the set of its session,
/// the queue).
pub(crate) const WANTED_BYTES: u64 = 500;
/// The failed ids that a session keeps. A failed id frees its wanted row, so the wanted cap does not bound them; a
/// failure above this counts with no id kept (docs/spec/collect.md#nip77).
pub(crate) const FAILED_KEPT: usize = 1_000_000;
/// The ids of `unserved` in the final row.
pub(crate) const UNSERVED_KEPT: usize = 100;
/// The rule of an `ok` end: `missing` × 100 above the set of the relay and `missing` at least this is a `violation`, the
/// shape of the 1% rule for invalid signatures (docs/spec/collect.md#nip77, #verification).
const MISSING_MIN: u64 = 10;
/// The same of a session that was cut: its window goes on, so few ids say little yet (start value).
const MISSING_MIN_CUT: u64 = 100;

/// What the rule of the unserved ids counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sums {
    pub(crate) missing: u64,
    /// The size of the relay's set.
    pub(crate) remote: u64,
}

impl Sums {
    pub(crate) fn add(self, other: Sums) -> Sums {
        Sums {
            missing: self.missing.saturating_add(other.missing),
            remote: self.remote.saturating_add(other.remote),
        }
    }

    /// More ids unserved than the rule allows; `cut`: the session stopped before the end of its window.
    fn too_many(self, cut: bool) -> bool {
        let least = if cut { MISSING_MIN_CUT } else { MISSING_MIN };
        self.missing >= least && u128::from(self.missing) * 100 > u128::from(self.remote)
    }
}

/// What a session whose window ends at `top` goes on from: the sums of the cut sessions of `cuts` right above it, each of
/// which starts where the next one ends, and the length of the lowest of them. Of two with the same start the one that
/// ended last counts.
pub(crate) fn above(cuts: &[Cut], top: u64) -> (Sums, Option<u64>) {
    let (mut sums, mut first, mut at) = (Sums::default(), None, top);
    let starts = |at: u64| {
        let of = cuts.iter();
        of.filter(|c| c.window.t_from == at && !c.window.is_empty())
            .max_by_key(|c| c.ended_ms)
    };
    while let Some(cut) = starts(at) {
        sums = sums.add(Sums {
            missing: cut.missing,
            remote: cut.remote_ids,
        });
        first = first.or(Some(cut.window.t_to - cut.window.t_from));
        at = cut.window.t_to;
    }
    (sums, first)
}

/// The unserved ids of one NIP-77 session.
#[derive(Debug, Default)]
pub(crate) struct Tally {
    /// The sums of the cut sessions right above it, which its verdict counts too.
    above: Sums,
    /// The size of the relay's set in its pieces, each id once.
    remote: u64,
    /// The known need ids that the relay did not serve to its samples.
    known: Vec<EventId>,
    /// How many of its known need ids the relay does not serve, by what came of those that it was asked.
    estimate: u64,
    /// Each wanted id it holds: `None` while open, `Some(n)` once failed, the n-th failure kept.
    ids: HashMap<EventId, Option<u64>>,
    /// The failed ids among `ids`.
    failed: usize,
    /// Failures counted with no id kept. From the first one on, no sighting lowers the count: it can only be too high,
    /// the safe side.
    over: u64,
    /// The failures kept so far: the order of `unserved`.
    order: u64,
    /// It held an id at some time.
    wants: bool,
    /// The oldest `created_at` of a body that came for one of its ids: the relay holds that event.
    oldest: Option<u64>,
    /// What `ids` take in RAM.
    charge: Charge,
}

/// The final row of the session, as far as its unserved ids decide it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct End {
    pub(crate) status: Status,
    /// The written window: the finished stretch of an `ok` end, else `t_from = t_to`.
    pub(crate) window: Window,
    pub(crate) remote_ids: u64,
    /// The failed ids with no acked sighting on the relay, and the known ids that it did not serve.
    pub(crate) missing: u64,
    /// The first `UNSERVED_KEPT` of them, the known ones first, then in the order of their failure.
    pub(crate) unserved: Vec<EventId>,
}

impl Tally {
    /// One piece of the window is finished, where the set of the relay holds `n` ids that no other piece counted.
    pub(crate) fn remote(&mut self, n: u64) {
        self.remote = self.remote.saturating_add(n);
    }

    /// The samples of the session asked `asked` of its `known` need ids with a body, and the relay did not serve
    /// `failed`: an id of them that it wanted before its body came is wanted no more. Returns whether they alone are
    /// more than the rule allows, with the sessions above it; `cut` as for `Sums::too_many`.
    pub(crate) fn known(
        &mut self,
        known: u64,
        asked: u64,
        failed: Vec<EventId>,
        cut: bool,
    ) -> bool {
        for id in &failed {
            if let Some(Some(_)) = self.ids.remove(id) {
                self.failed -= 1;
            }
        }
        let n = u64::try_from(failed.len()).unwrap_or(u64::MAX);
        let share = u128::from(known) * u128::from(n) / u128::from(asked.max(1));
        self.estimate = u64::try_from(share).unwrap_or(u64::MAX);
        self.known = failed;
        self.sums(self.estimate).too_many(cut)
    }

    /// What the rule counts, with `missing` ids of the session itself.
    fn sums(&self, missing: u64) -> Sums {
        self.above.add(Sums {
            missing,
            remote: self.remote,
        })
    }

    /// A need id without a body, which the session gives to `Store::want`, also when an earlier session left its row.
    /// An id it holds already keeps its state.
    pub(crate) fn wanted(&mut self, id: EventId) {
        self.wants = true;
        self.ids.entry(id).or_default();
    }

    /// It wanted an id at some time.
    pub(crate) fn wants(&self) -> bool {
        self.wants
    }

    pub(crate) fn oldest(&self) -> Option<u64> {
        self.oldest
    }

    /// What its ids take in RAM.
    fn bytes(&self) -> u64 {
        u64::try_from(self.ids.len()).unwrap_or(u64::MAX) * WANTED_BYTES
    }

    /// Its charge follows its ids. The runner charged the first ones at the start of the session (`FIRST`).
    fn weigh(&mut self) {
        self.charge.set(self.bytes().saturating_sub(FIRST));
    }

    /// `id` is wanted and has neither failed nor been sighted.
    pub(crate) fn is_open(&self, id: &EventId) -> bool {
        matches!(self.ids.get(id), Some(None))
    }

    /// The third attempt of `id` failed. Only an open id fails; any other call changes nothing.
    pub(crate) fn failed(&mut self, id: EventId) {
        let Some(state @ None) = self.ids.get_mut(&id) else {
            return;
        };
        if self.failed < FAILED_KEPT {
            *state = Some(self.order);
            self.order += 1;
            self.failed += 1;
        } else {
            self.ids.remove(&id);
            self.over = self.over.saturating_add(1);
        }
    }

    /// A sighting of `id` on the session's relay went to the chain before the final row, so the epoch of that row or
    /// an earlier one holds it: the id no longer counts. After a failure that kept no id, a failed id stays counted.
    pub(crate) fn sighted(&mut self, id: EventId, created_at: u64) {
        let state = self.ids.get(&id);
        if state.is_some() {
            self.oldest = Some(self.oldest.map_or(created_at, |o| o.min(created_at)));
        }
        match state {
            Some(None) => {
                self.ids.remove(&id);
            }
            Some(Some(_)) if self.over == 0 => {
                self.ids.remove(&id);
                self.failed -= 1;
            }
            _ => {}
        }
    }

    /// The final row of a session that ended with `status`, was asked its window down to `bottom` and finished `window`
    /// of it. An `ok` end is judged first (docs/spec/collect.md#nip77, "Unserved ids"): its unserved ids with those of
    /// the sessions right above it, against the set of the relay in all of them; too many of them make it `violation`.
    /// Then one that did not reach `bottom` becomes `no_credit`, with its stretch. Every other end covers nothing. An
    /// open id does not count: its wanted row stays. `counter` adds `missing` once.
    pub(crate) fn end(self, status: Status, window: Window, bottom: u64, counter: &Counter) -> End {
        let failed = u64::try_from(self.failed)
            .unwrap_or(u64::MAX)
            .saturating_add(self.over);
        let known = u64::try_from(self.known.len()).unwrap_or(u64::MAX);
        let missing = failed.saturating_add(known);
        let cut = window.t_from > bottom;
        let judged = self.sums(failed.saturating_add(self.estimate));
        let nothing = Window {
            t_from: window.t_to,
            t_to: window.t_to,
        };
        let (status, window) = match status {
            Status::Ok if judged.too_many(cut) => (Status::Violation, nothing),
            Status::Ok if cut => (Status::NoCredit, window),
            Status::Ok => (Status::Ok, window),
            other => (other, nothing),
        };
        let mut failed: Vec<(u64, EventId)> = self
            .ids
            .into_iter()
            .filter_map(|(id, state)| state.map(|n| (n, id)))
            .collect();
        if failed.len() > UNSERVED_KEPT {
            failed.select_nth_unstable(UNSERVED_KEPT);
            failed.truncate(UNSERVED_KEPT);
        }
        failed.sort_unstable();
        counter.inc_by(missing);
        let known = self.known.into_iter();
        let unserved = known.chain(failed.into_iter().map(|(_, id)| id));
        End {
            status,
            window,
            remote_ids: self.remote,
            missing,
            unserved: unserved.take(UNSERVED_KEPT).collect(),
        }
    }
}

/// The Tally of each open NEG session, with its relay. The third failure of an id is one for each session that holds
/// the id open and whose relay was asked for it; a sighting reaches only the Tallies of its relay
/// (docs/spec/collect.md#nip77, "Unserved ids").
#[derive(Debug, Default)]
pub(crate) struct Tallies {
    of: HashMap<SessionId, (RelayId, Tally)>,
    /// The sessions in `of` of each relay: a sighting finds them without a pass over every Tally.
    by_relay: HashMap<RelayId, Vec<SessionId>>,
}

impl Tallies {
    /// The NEG session `session` of `relay` starts with an empty Tally, whose ids `charge` counts; `above`: the sums of
    /// the cut sessions right above it.
    pub(crate) fn start(
        &mut self,
        session: SessionId,
        relay: RelayId,
        above: Sums,
        charge: Charge,
    ) {
        let tally = Tally {
            above,
            charge,
            ..Tally::default()
        };
        if self.of.insert(session, (relay, tally)).is_none() {
            self.by_relay.entry(relay).or_default().push(session);
        }
    }

    /// The relay of `session`.
    pub(crate) fn relay(&self, session: SessionId) -> Option<RelayId> {
        self.of.get(&session).map(|(relay, _)| *relay)
    }

    /// What the wanted ids of `session` take in RAM.
    pub(crate) fn bytes(&self, session: SessionId) -> u64 {
        self.of.get(&session).map_or(0, |(_, t)| t.bytes())
    }

    /// `Tally::remote` of `session`.
    pub(crate) fn remote(&mut self, session: SessionId, n: u64) {
        if let Some((_, t)) = self.of.get_mut(&session) {
            t.remote(n);
        }
    }

    /// `session` wanted `id` in one of its pieces, and the relay has not served it.
    pub(crate) fn names(&self, session: SessionId, id: &EventId) -> bool {
        self.of
            .get(&session)
            .is_some_and(|(_, t)| t.ids.contains_key(id))
    }

    /// `Tally::known` of `session`.
    pub(crate) fn known(
        &mut self,
        session: SessionId,
        (known, asked): (u64, u64),
        failed: Vec<EventId>,
        cut: bool,
    ) -> bool {
        let Some((_, t)) = self.of.get_mut(&session) else {
            return false;
        };
        let too_many = t.known(known, asked, failed, cut);
        t.weigh();
        too_many
    }

    /// Need ids of `session` without a body. Its `Store::want` comes after this, so a failure that finds a row of them
    /// finds the session too (`holding`).
    pub(crate) fn wanted(&mut self, session: SessionId, ids: &[EventId]) {
        if let Some((_, t)) = self.of.get_mut(&session) {
            for id in ids {
                t.wanted(*id);
            }
            t.weigh();
        }
    }

    /// Each session that holds one of `ids` open, with its relay and that id.
    pub(crate) fn holding(&self, ids: &[EventId]) -> Vec<(SessionId, RelayId, EventId)> {
        let of = self.of.iter();
        of.flat_map(|(n, (relay, t))| {
            let open = ids.iter().filter(|id| t.is_open(id));
            open.map(|id| (*n, *relay, *id))
        })
        .collect()
    }

    /// The last attempt of each id failed for its session.
    pub(crate) fn failed(&mut self, ids: &[(SessionId, EventId)]) {
        for (session, id) in ids {
            if let Some((_, t)) = self.of.get_mut(session) {
                t.failed(*id);
                t.weigh();
            }
        }
    }

    /// The chain holds a sighting of `id` on `relay`, in the epoch of a final row sent after this or in an earlier one.
    pub(crate) fn sighted(&mut self, relay: RelayId, id: &EventId, created_at: u64) {
        let Some(sessions) = self.by_relay.get(&relay) else {
            return;
        };
        for s in sessions {
            if let Some((_, t)) = self.of.get_mut(s) {
                t.sighted(*id, created_at);
                t.weigh();
            }
        }
    }

    /// Some Tally holds `id` open: a relay has a `wanted` row of it that a session waits on.
    pub(crate) fn is_open(&self, id: &EventId) -> bool {
        self.of.values().any(|(_, t)| t.is_open(id))
    }

    /// The ids that the Tally of `session` holds open.
    pub(crate) fn open(&self, session: SessionId) -> Vec<EventId> {
        let ids = self.of.get(&session).map(|(_, t)| t.ids.iter());
        let open = ids.into_iter().flatten().filter(|(_, n)| n.is_none());
        open.map(|(id, _)| *id).collect()
    }

    /// The Tally of `session` holds `id` open: it wanted the id, and no third failure has come for it since.
    pub(crate) fn open_in(&self, session: SessionId, id: &EventId) -> bool {
        self.of.get(&session).is_some_and(|(_, t)| t.is_open(id))
    }

    /// The wanted ids that `session` holds and no other session of its relay holds: the rows that are its claim
    /// alone.
    pub(crate) fn own(&self, session: SessionId) -> Vec<EventId> {
        let Some((relay, t)) = self.of.get(&session) else {
            return Vec::new();
        };
        let others: Vec<&Tally> = self
            .by_relay
            .get(relay)
            .into_iter()
            .flatten()
            .filter(|s| **s != session)
            .filter_map(|s| self.of.get(s).map(|(_, t)| t))
            .collect();
        t.ids
            .keys()
            .filter(|id| !others.iter().any(|o| o.ids.contains_key(id)))
            .copied()
            .collect()
    }

    /// The Tally of `session`, which leaves: no failure and no sighting reaches it any more.
    pub(crate) fn take(&mut self, session: SessionId) -> Option<Tally> {
        let (relay, t) = self.of.remove(&session)?;
        if let Some(sessions) = self.by_relay.get_mut(&relay) {
            sessions.retain(|s| *s != session);
            if sessions.is_empty() {
                self.by_relay.remove(&relay);
            }
        }
        Some(t)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use bigbrotr_core::session::Status;
    use bigbrotr_core::{Event, EventId, Kind, PubKey, RelayId, SessionId, Window};
    use prometheus_client::metrics::counter::Counter;
    use proptest::prelude::*;

    use super::{Cut, End, FAILED_KEPT, Sums, Tallies, Tally, above};
    use crate::collect::memory::Charge;
    use crate::collect::scheduler::fetch::{self, Fetch, Wanted};
    use crate::collect::scheduler::ways::Ways;

    const WINDOW: Window = Window {
        t_from: 1_698_796_800,
        t_to: 1_701_388_800,
    };
    const NOTHING: Window = Window {
        t_from: WINDOW.t_to,
        t_to: WINDOW.t_to,
    };

    fn id(n: u32) -> EventId {
        let mut b = [0; 32];
        b[..4].copy_from_slice(&n.to_be_bytes());
        EventId(b)
    }

    #[derive(Clone, Copy, Debug)]
    enum Call {
        Wanted(u32),
        Failed(u32),
        Sighted(u32),
    }

    fn call() -> impl Strategy<Value = Call> {
        // 400 ids: some never wanted, and more than 100 can fail, so `unserved` is cut.
        prop_oneof![
            (0..400u32).prop_map(Call::Wanted),
            (0..400u32).prop_map(Call::Failed),
            (0..400u32).prop_map(Call::Sighted),
        ]
    }

    /// The model, written from the text of the rule (issue #1450, docs/spec/collect.md#nip77) and not from the state
    /// of the code: per id, the calls in order. It counts when, after one of its `wanted` calls, a `failed` came and
    /// no `sighted`. It is held open when it is not counted and a `wanted` came with no `sighted` after it. Its place
    /// in `unserved` is the first `failed` after the first such `wanted`.
    struct Model {
        counted: BTreeMap<EventId, usize>,
        open: BTreeSet<EventId>,
    }

    fn model(calls: &[Call]) -> Model {
        let mut by_id: BTreeMap<u32, Vec<(usize, Call)>> = BTreeMap::new();
        for (i, c) in calls.iter().enumerate() {
            let (Call::Wanted(n) | Call::Failed(n) | Call::Sighted(n)) = *c;
            by_id.entry(n).or_default().push((i, *c));
        }
        let mut counted = BTreeMap::new();
        let mut open = BTreeSet::new();
        for (n, mine) in by_id {
            let unsighted_since = |at: usize| {
                !mine
                    .iter()
                    .any(|(i, c)| *i > at && matches!(c, Call::Sighted(_)))
            };
            let wanted = mine
                .iter()
                .find(|(i, c)| matches!(c, Call::Wanted(_)) && unsighted_since(*i))
                .map(|(i, _)| *i);
            let Some(w) = wanted else {
                continue;
            };
            match mine
                .iter()
                .find(|(i, c)| *i > w && matches!(c, Call::Failed(_)))
            {
                Some((at, _)) => {
                    counted.insert(id(n), *at);
                }
                None => {
                    open.insert(id(n));
                }
            }
        }
        Model { counted, open }
    }

    fn apply(t: &mut Tally, calls: &[Call]) {
        for c in calls {
            match *c {
                Call::Wanted(n) => t.wanted(id(n)),
                Call::Failed(n) => t.failed(id(n)),
                Call::Sighted(n) => t.sighted(id(n), 0),
            }
        }
    }

    fn status() -> impl Strategy<Value = Status> {
        prop::sample::select(Status::ALL.to_vec())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        /// unserved::tally_matches_model. Hostile and race: `wanted`, `failed` and `sighted` in any order, also of
        /// ids never wanted, and a set of the relay from 1 to 20,000 ids split over pieces. An id counts exactly when,
        /// after its `wanted`, it has a `failed` and no `sighted`; the Tally holds exactly the open and the failed ids;
        /// an `ok` end is `violation` exactly when `missing` × 100 > the set and `missing` ≥ 10, or 100 with a stretch
        /// that did not reach the end of its window, which else ends it `no_credit`; only these two ends keep their
        /// window; `unserved` is the first 100 counted ids by their failure; the counter adds `missing`.
        /// Source of truth: the model above, and the rule written out here in integers.
        #[test]
        fn tally_matches_model(
            (set, first) in (1..=20_000u64).prop_flat_map(|n| (Just(n), 0..=n)),
            calls in prop::collection::vec(call(), 0..3_000),
            ended in status(),
            cut in any::<bool>(),
        ) {
            let m = model(&calls);
            let mut t = Tally::default();
            // Two pieces: the set of the relay is the sum of its pieces.
            t.remote(first);
            t.remote(set - first);
            apply(&mut t, &calls);

            let open: BTreeSet<EventId> = t.ids.iter().filter(|(_, s)| s.is_none()).map(|(i, _)| *i).collect();
            let failed: BTreeSet<EventId> = t.ids.iter().filter(|(_, s)| s.is_some()).map(|(i, _)| *i).collect();
            prop_assert_eq!(&open, &m.open);
            prop_assert_eq!(&failed, &m.counted.keys().copied().collect::<BTreeSet<_>>());

            let counter = Counter::default();
            counter.inc_by(7);
            let bottom = WINDOW.t_from - u64::from(cut);
            let end = t.end(ended, WINDOW, bottom, &counter);
            let missing = u64::try_from(m.counted.len()).unwrap();
            let violation = missing * 100 > set && missing >= if cut { 100 } else { 10 };
            let mut by_failure: Vec<(usize, EventId)> = m.counted.iter().map(|(i, at)| (*at, *i)).collect();
            by_failure.sort_unstable();
            let unserved: Vec<EventId> = by_failure.into_iter().take(100).map(|(_, i)| i).collect();
            let (status, window) = match ended {
                Status::Ok if violation => (Status::Violation, NOTHING),
                Status::Ok if cut => (Status::NoCredit, WINDOW),
                Status::Ok => (Status::Ok, WINDOW),
                other => (other, NOTHING),
            };
            prop_assert_eq!(end, End { status, window, remote_ids: set, missing, unserved });
            prop_assert_eq!(counter.get(), 7 + missing);
        }
    }

    /// One call to `Tallies`, over 6 sessions of 3 relays (session `s` is of relay `s % 3`) and 40 ids. `Failed`: the
    /// last attempt of an id, for the sessions of one relay or of all but it.
    #[derive(Clone, Copy, Debug)]
    enum Routed {
        Wanted(u64, u32),
        Failed(u32, u32, bool),
        Sighted(u32, u32),
        Take(u64),
    }

    fn routed() -> impl Strategy<Value = Routed> {
        prop_oneof![
            (0..6u64, 0..40u32).prop_map(|(s, i)| Routed::Wanted(s, i)),
            (0..40u32, 0..3u32, any::<bool>()).prop_map(|(i, r, of)| Routed::Failed(i, r, of)),
            (0..3u32, 0..40u32).prop_map(|(r, i)| Routed::Sighted(r, i)),
            (0..6u64).prop_map(Routed::Take),
        ]
    }

    fn relay_of(s: u64) -> RelayId {
        RelayId(u32::try_from(s % 3).unwrap())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// unserved::tallies_route. Race: the last failure of an id, a sighting and the end of a session come in any
        /// order, also for ids that no session wants and for sessions that ended. A failure finds every open session
        /// that holds the id open, whatever its relay, and reaches those that it names; a sighting only the open
        /// sessions of its relay; a session that ended gets nothing more, and a second end of it finds nothing. Source
        /// of truth: that rule of docs/spec/collect.md#nip77 ("the id has failed in every open NEG session that has it
        /// open and whose relay was asked for it"; "no acked sighting on the session's relay"), applied here to one
        /// `Tally` per session.
        #[test]
        fn tallies_route(calls in prop::collection::vec(routed(), 0..1_500)) {
            let mut all = Tallies::default();
            let mut own: BTreeMap<SessionId, Tally> = BTreeMap::new();
            for s in 0..6 {
                all.start(SessionId(s), relay_of(s), Sums::default(), Charge::default());
                own.insert(SessionId(s), Tally::default());
            }
            let counter = Counter::default();
            for c in calls {
                match c {
                    Routed::Wanted(s, i) => {
                        all.wanted(SessionId(s), &[id(i)]);
                        if let Some(t) = own.get_mut(&SessionId(s)) {
                            t.wanted(id(i));
                        }
                    }
                    Routed::Failed(i, r, of) => {
                        let mut holding = all.holding(&[id(i)]);
                        holding.sort_unstable();
                        let open = own.iter().filter(|(_, t)| t.is_open(&id(i)));
                        let open: Vec<_> = open.map(|(s, _)| (*s, relay_of(s.0), id(i))).collect();
                        prop_assert_eq!(&holding, &open);
                        let named = |relay| (relay == RelayId(r)) == of;
                        let failed = holding.iter().filter(|(_, relay, _)| named(*relay));
                        all.failed(&failed.map(|(s, _, id)| (*s, *id)).collect::<Vec<_>>());
                        for (s, t) in &mut own {
                            if named(relay_of(s.0)) {
                                t.failed(id(i));
                            }
                        }
                    }
                    Routed::Sighted(r, i) => {
                        all.sighted(RelayId(r), &id(i), 0);
                        for (s, t) in &mut own {
                            if relay_of(s.0) == RelayId(r) {
                                t.sighted(id(i), 0);
                            }
                        }
                    }
                    Routed::Take(s) => {
                        let got = all.take(SessionId(s)).map(|t| t.end(Status::Ok, WINDOW, WINDOW.t_from, &counter));
                        let want = own.remove(&SessionId(s)).map(|t| t.end(Status::Ok, WINDOW, WINDOW.t_from, &counter));
                        prop_assert_eq!(got, want, "session {}", s);
                        prop_assert!(all.take(SessionId(s)).is_none());
                    }
                }
                for i in 0..40 {
                    let open = own.values().any(|t| t.is_open(&id(i)));
                    prop_assert_eq!(all.is_open(&id(i)), open, "id {}", i);
                }
            }
            for (s, t) in own {
                let got = all.take(s).map(|t| t.end(Status::Ok, WINDOW, WINDOW.t_from, &counter));
                prop_assert_eq!(got, Some(t.end(Status::Ok, WINDOW, WINDOW.t_from, &counter)));
            }
        }
    }

    // Property: memory stays bounded against a hostile flood. 2,000,000 `sighted` calls of ids never wanted leave
    // nothing held; 1,000,010 ids wanted and failed keep 1,000,000 ids, count 1,000,010, and once a failure kept no id
    // no sighting lowers the count.
    // Source of truth: the bound of 1,000,000 failed ids of docs/spec/collect.md#nip77, written out here.
    #[test]
    fn bounded() {
        let mut t = Tally::default();
        t.remote(2_000_000);
        for n in 0..2_000_000 {
            t.sighted(id(n), 0);
        }
        assert_eq!(t.ids.len(), 0);

        let n = u32::try_from(FAILED_KEPT).unwrap() + 10;
        for i in 0..n {
            t.wanted(id(i));
            t.failed(id(i));
        }
        for i in 0..n {
            t.sighted(id(i), 0);
        }
        assert_eq!(t.ids.len(), 1_000_000);
        let end = t.end(Status::Ok, WINDOW, WINDOW.t_from, &Counter::default());
        assert_eq!(end.missing, 1_000_010);
        assert_eq!(end.unserved, (0..100).map(id).collect::<Vec<_>>());
    }

    /// A Tally of a relay with `set` ids, `missing` of them wanted and failed.
    fn failing(set: u64, missing: u32) -> Tally {
        let mut t = Tally::default();
        t.remote(set);
        for n in 0..missing {
            t.wanted(id(n));
            t.failed(id(n));
        }
        t
    }

    // Property: the rule at its edges. A set of 1,000: 10 unserved ends `ok` with its window (10 × 100 = 1,000 is not
    // above it); 11 is `violation` and covers nothing. A set of 500: 9 is `ok` (below the smallest count of 10); 10 is
    // `violation`. `interrupted` and `inconsistent` keep their status and cover nothing, with their ids counted; an
    // id still open counts nothing. Restricted: the id of a kind 1059 event counts as any other, as no body tells
    // its kind. Each end adds its `missing` to the counter once.
    // Source of truth: the rule `missing × 100 > remote_ids and missing ≥ 10` and the status table of
    // docs/spec/collect.md#sessions, worked out here by hand.
    #[test]
    fn hostile_edges() {
        let counter = Counter::default();
        let cases = [
            (1_000, 10, Status::Ok, Status::Ok, WINDOW),
            (1_000, 11, Status::Ok, Status::Violation, NOTHING),
            (500, 9, Status::Ok, Status::Ok, WINDOW),
            (500, 10, Status::Ok, Status::Violation, NOTHING),
            (1_000, 1, Status::Interrupted, Status::Interrupted, NOTHING),
            (
                1_000,
                0,
                Status::Inconsistent,
                Status::Inconsistent,
                NOTHING,
            ),
            (10, 20, Status::Refused, Status::Refused, NOTHING),
        ];
        let mut total = 0;
        for (set, missing, ended, status, window) in cases {
            let mut t = failing(set, missing);
            // Open at the end: no count.
            t.wanted(id(1_000_000));
            let end = t.end(ended, WINDOW, WINDOW.t_from, &counter);
            total += u64::from(missing);
            assert_eq!(
                (end.status, end.window, end.missing, end.unserved.len()),
                (
                    status,
                    window,
                    u64::from(missing),
                    usize::try_from(missing).unwrap()
                ),
                "set {set}, missing {missing}, {ended:?}"
            );
            assert_eq!(counter.get(), total);
        }

        let sealed = Event {
            id: EventId([0; 32]),
            pubkey: PubKey([2; 32]),
            created_at: WINDOW.t_from,
            kind: Kind(1059),
            tags: vec![vec!["p".into(), "03".repeat(32)]],
            content: "sealed".into(),
            sig: [0; 64],
        };
        let restricted = sealed.computed_id();
        let mut t = failing(1_000, 10);
        t.wanted(restricted);
        t.failed(restricted);
        let end = t.end(Status::Ok, WINDOW, WINDOW.t_from, &Counter::default());
        assert_eq!((end.status, end.missing), (Status::Violation, 11));
        assert!(end.unserved.contains(&restricted));
    }

    // unserved::rule_table. Property: one verdict over the sessions of a window. A session that did not reach the end of
    // its window is a `violation` from 100 unserved ids on, one that did from 10, both only above 1% of the relay's set;
    // each counts the cut sessions right above it, up to a gap, and of two of one stretch the last. The known ids count
    // by what came of those that the relay was asked, with no id counted that was not asked: 10 of a sample of 20 are
    // too many, 9 too; of 10,000 known ids and 5,020 asked, 50 unserved stand for 99 and 51 for 101. An id that failed
    // before its body came counts once.
    // Source of truth: the numbers of the row "An id that a relay announces by NIP-77" of DECISIONS.md, worked out by
    // hand.
    #[test]
    fn rule_table() {
        let day = |a: u64, b: u64| Window {
            t_from: WINDOW.t_from + a * 86_400,
            t_to: WINDOW.t_from + b * 86_400,
        };
        let cut = |window, missing, remote_ids, ended_ms| Cut {
            window,
            missing,
            remote_ids,
            ended_ms,
        };
        // Days 4 to 7 and 7 to 10 above a session whose window ends at day 4; a gap below day 11; an older end of the
        // first; an end with no stretch.
        let cuts = [
            cut(day(4, 7), 6, 600, 3),
            cut(day(4, 6), 50, 50, 2),
            cut(day(7, 10), 4, 400, 1),
            cut(day(11, 12), 90, 90, 1),
            cut(day(4, 4), 70, 70, 9),
        ];
        let sums = |missing, remote| Sums { missing, remote };
        let days = |n: u64| Some(n * 86_400);
        assert_eq!(above(&cuts, day(0, 4).t_to), (sums(10, 1_000), days(3)));
        assert_eq!(above(&cuts, day(0, 7).t_to), (sums(4, 400), days(3)));
        assert_eq!(above(&cuts, day(0, 10).t_to), (sums(0, 0), None));
        assert_eq!(above(&[], day(0, 4).t_to), (sums(0, 0), None));

        // The unserved ids and the set of the sessions above; those of the session, with its set; it is cut; `violation`.
        let cases = [
            ((0, 0), (9, 100), false, false),
            ((0, 0), (10, 100), false, true),
            ((0, 0), (99, 1_000), true, false),
            ((0, 0), (100, 1_000), true, true),
            ((0, 0), (12, 1_200), false, false),
            ((0, 0), (13, 1_200), false, true),
            ((0, 0), (100, 10_000), true, false),
            ((0, 0), (101, 10_000), true, true),
            ((9, 100), (0, 100), false, false),
            ((9, 100), (1, 100), false, true),
            ((60, 2_000), (39, 2_000), true, false),
            ((60, 2_000), (40, 2_000), true, true),
            ((12, 1_100), (0, 100), false, false),
            ((12, 1_100), (1, 100), false, true),
        ];
        for ((missing, remote), (own, set), is_cut, violation) in cases {
            let mut t = failing(set, own);
            t.above = sums(missing, remote);
            let end = t.end(
                Status::Ok,
                WINDOW,
                WINDOW.t_from - u64::from(is_cut),
                &Counter::default(),
            );
            let want = match (violation, is_cut) {
                (true, _) => (Status::Violation, NOTHING),
                (false, true) => (Status::NoCredit, WINDOW),
                (false, false) => (Status::Ok, WINDOW),
            };
            let case = format!("{missing} of {remote}, {own} of {set}, {is_cut}");
            assert_eq!((end.status, end.window), want, "{case}");
            assert_eq!((end.missing, end.remote_ids), (u64::from(own), set));
        }

        // The known ids, those asked, those unserved; the set of the relay; it is cut; too many at the sample.
        let cases = [
            (20, 20, 9, 20, false, false),
            (20, 20, 10, 20, false, true),
            (1_000, 20, 9, 1_000, false, true),
            (10_000, 5_020, 50, 10_000, false, false),
            (10_000, 5_020, 51, 10_000, false, true),
            (10_000, 5_020, 50, 9_000, true, false),
            (10_000, 5_020, 51, 9_000, true, true),
        ];
        for (known, asked, failed, set, is_cut, violation) in cases {
            let mut t = failing(set, 0);
            let failed: Vec<EventId> = (0..failed).map(id).collect();
            let n = u64::try_from(failed.len()).unwrap();
            let case = format!("{known} known, {asked} asked, {n} unserved of {set}");
            assert_eq!(t.known(known, asked, failed, is_cut), violation, "{case}");
            let bottom = WINDOW.t_from - u64::from(is_cut);
            let end = t.end(Status::Ok, WINDOW, bottom, &Counter::default());
            assert_eq!(end.status == Status::Violation, violation, "{case}");
            assert_eq!(end.missing, n, "only ids that were asked");
        }

        // 5 without a body and 5 known, one of the second failed before its body came: 9 ids.
        let mut t = failing(500, 5);
        assert!(!t.known(5, 5, (4..9).map(id).collect(), false));
        let end = t.end(Status::Ok, WINDOW, WINDOW.t_from, &Counter::default());
        assert_eq!((end.status, end.missing), (Status::Ok, 9));
        let mut unserved = end.unserved;
        unserved.sort_unstable();
        assert_eq!(unserved, (0..9).map(id).collect::<Vec<_>>());
    }

    // Property: race. Two sessions of two relays hold one wanted id and end in the same step: its third failure, as
    // `fetch` reports it once for each session that holds it, counts in both; a body sighted on one relay first
    // takes it out of that session only.
    // Source of truth: docs/spec/collect.md#nip77 ("the id fails in every open NEG session that has it open and whose
    // relay was asked for it"): the step asks each of the two relays.
    #[test]
    fn shared_id_fails_in_both() {
        let (a, b) = (RelayId(1), RelayId(2));
        let (sa, sb) = (SessionId(10), SessionId(11));
        let e = id(7);
        let mut f = Fetch::default();
        let mut tallies: BTreeMap<SessionId, Tally> = BTreeMap::new();
        for (s, r) in [(sa, a), (sb, b)] {
            let w = Wanted {
                id: e,
                holders: vec![a, b],
                attempts: 0,
            };
            f.add(s, r, std::slice::from_ref(&w));
            let t = tallies.entry(s).or_default();
            t.remote(1);
            t.wanted(e);
        }
        let mut ended = Vec::new();
        for _ in 0..10 {
            let mut ways = Ways::open(2, [a, b]);
            let step = f.step(&BTreeMap::new(), &mut ways, 16);
            for (s, failed) in step.failed {
                tallies.get_mut(&s).unwrap().failed(failed);
            }
            ended.extend(step.ended);
            for r in step.requests {
                f.report(r.no, &r.ids, &[], fetch::End::Interrupted);
            }
        }
        assert_eq!(ended, [(sa, fetch::End::Done), (sb, fetch::End::Done)]);
        // A late body on relay b: its epoch is acked after the failure, before the final row of session b only.
        tallies.get_mut(&sb).unwrap().sighted(e, 0);
        let counter = Counter::default();
        let ends: Vec<u64> = tallies
            .into_values()
            .map(|t| t.end(Status::Ok, WINDOW, WINDOW.t_from, &counter).missing)
            .collect();
        assert_eq!(ends, [1, 0]);
        assert_eq!(counter.get(), 1);
    }
}
