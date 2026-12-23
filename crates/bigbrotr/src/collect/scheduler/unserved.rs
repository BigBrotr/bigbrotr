//! The end of a NIP-77 session by its unserved ids (docs/spec/collect.md#nip77, "Unserved ids"). No I/O and no clock:
//! the role gives the `Tally` of a session the size of each `need` list, its wanted ids, each id whose third attempt
//! failed and each sighting on its relay that the chain holds, and writes the `End` as its final row. `Tallies` holds
//! the Tally of every open NEG session, so that the third failure of an id reaches each session that holds it and whose
//! relay was asked for it, and a sighting the sessions of its relay.
//!
//! The count is made once, at the end, from two facts and not from their order: an id counts when it failed and has
//! no acked sighting then. So a body and the third failure never race. The Tally keeps the facts only for its wanted
//! ids, the open ones and the failed ones: an id with a body cannot fail, so this memory follows the wanted rows of
//! the session and not its need ids.

use std::collections::HashMap;

use bigbrotr_core::session::Status;
use bigbrotr_core::{EventId, RelayId, SessionId, Window};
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
/// The rule of an `ok` end: `missing` × 100 above `need` and `missing` at least this is a `violation`, the shape of
/// the 1% rule for invalid signatures (docs/spec/collect.md#nip77, #verification).
const MISSING_MIN: u64 = 10;

/// The unserved ids of one NIP-77 session.
#[derive(Debug, Default)]
pub(crate) struct Tally {
    /// The ids of the `need` lists of all its pieces.
    need: u64,
    /// Each wanted id it holds: `None` while open, `Some(n)` once failed, the n-th failure kept.
    ids: HashMap<EventId, Option<u64>>,
    /// The failed ids among `ids`.
    failed: usize,
    /// Failures counted with no id kept. From the first one on, no sighting lowers the count: it can only be too high,
    /// the safe side.
    over: u64,
    /// The failures kept so far: the order of `unserved`.
    order: u64,
    /// `wanted` had no room for one of its need ids, so nobody asks its body.
    cut: bool,
    /// It held an id at some time.
    wants: bool,
    /// What `ids` take in RAM.
    charge: Charge,
}

/// The final row of the session, as far as its unserved ids decide it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct End {
    pub(crate) status: Status,
    /// The written window: the asked one for an `ok` end, else `t_from = t_to`.
    pub(crate) window: Window,
    /// The failed ids with no acked sighting on the relay.
    pub(crate) missing: u64,
    /// The first `UNSERVED_KEPT` of them, in the order of their failure.
    pub(crate) unserved: Vec<EventId>,
}

impl Tally {
    /// One piece of the window was reconciled with `n` ids in its `need` list.
    pub(crate) fn need(&mut self, n: u64) {
        self.need = self.need.saturating_add(n);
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
    pub(crate) fn sighted(&mut self, id: EventId) {
        match self.ids.get(&id) {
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

    /// The final row of a session that ended with `status` and wrote `window`. An `ok` end with its unserved ids above
    /// 1% of its need ids and at least `MISSING_MIN` becomes `violation`; every other end keeps its status. Only an
    /// `ok` end covers its window. An open id does not count: its wanted row stays. `counter` adds `missing` once.
    ///
    /// The `ok` end of a session that was `cut` becomes `no_credit`; its unserved ids are judged first, so a relay that
    /// announces more than it serves ends `violation` also when it fills `wanted`.
    pub(crate) fn end(self, status: Status, window: Window, counter: &Counter) -> End {
        let missing = u64::try_from(self.failed)
            .unwrap_or(u64::MAX)
            .saturating_add(self.over);
        let too_many = u128::from(missing) * 100 > u128::from(self.need) && missing >= MISSING_MIN;
        let status = match status {
            Status::Ok if too_many => Status::Violation,
            Status::Ok if self.cut => Status::NoCredit,
            other => other,
        };
        let window = if status == Status::Ok {
            window
        } else {
            Window {
                t_from: window.t_to,
                t_to: window.t_to,
            }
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
        End {
            status,
            window,
            missing,
            unserved: failed.into_iter().map(|(_, id)| id).collect(),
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
    /// The NEG session `session` of `relay` starts with an empty Tally, whose ids `charge` counts.
    pub(crate) fn start(&mut self, session: SessionId, relay: RelayId, charge: Charge) {
        let tally = Tally {
            charge,
            ..Tally::default()
        };
        if self.of.insert(session, (relay, tally)).is_none() {
            self.by_relay.entry(relay).or_default().push(session);
        }
    }

    /// What the wanted ids of `session` take in RAM.
    pub(crate) fn bytes(&self, session: SessionId) -> u64 {
        self.of.get(&session).map_or(0, |(_, t)| t.bytes())
    }

    /// One piece of `session` reconciled `n` need ids.
    pub(crate) fn need(&mut self, session: SessionId, n: u64) {
        if let Some((_, t)) = self.of.get_mut(&session) {
            t.need(n);
        }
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

    /// `wanted` had no room for a need id of `session` (docs/spec/collect.md#nip77). Returns whether it is the first
    /// such id.
    pub(crate) fn cut(&mut self, session: SessionId) -> bool {
        let tally = self.of.get_mut(&session).map(|(_, t)| t);
        tally.is_some_and(|t| !std::mem::replace(&mut t.cut, true))
    }

    /// `session` dropped a need id (`cut`), so it covers nothing.
    pub(crate) fn is_cut(&self, session: SessionId) -> bool {
        self.of.get(&session).is_some_and(|(_, t)| t.cut)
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
    pub(crate) fn sighted(&mut self, relay: RelayId, id: &EventId) {
        let Some(sessions) = self.by_relay.get(&relay) else {
            return;
        };
        for s in sessions {
            if let Some((_, t)) = self.of.get_mut(s) {
                t.sighted(*id);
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

    use super::{End, FAILED_KEPT, Tallies, Tally};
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
                Call::Sighted(n) => t.sighted(id(n)),
            }
        }
    }

    fn status() -> impl Strategy<Value = Status> {
        prop::sample::select(Status::ALL.to_vec())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        /// unserved::tally_matches_model. Hostile and race: `wanted`, `failed` and `sighted` in any order, also of
        /// ids never wanted, and a `need` from 1 to 20,000 split over pieces. An id counts exactly when, after its
        /// `wanted`, it has a `failed` and no `sighted`; the Tally holds exactly the open and the failed ids; an
        /// `ok` end is `violation` exactly when `missing` × 100 > need and `missing` ≥ 10, and only an `ok` end
        /// keeps its window; `unserved` is the first 100 counted ids by their failure; the counter adds `missing`.
        /// Source of truth: the model above, and the rule written out here in integers.
        #[test]
        fn tally_matches_model(
            (need, first) in (1..=20_000u64).prop_flat_map(|n| (Just(n), 0..=n)),
            calls in prop::collection::vec(call(), 0..3_000),
            ended in status(),
        ) {
            let m = model(&calls);
            let mut t = Tally::default();
            // Two pieces: the need ids of the session are the sum of its pieces.
            t.need(first);
            t.need(need - first);
            apply(&mut t, &calls);

            let open: BTreeSet<EventId> = t.ids.iter().filter(|(_, s)| s.is_none()).map(|(i, _)| *i).collect();
            let failed: BTreeSet<EventId> = t.ids.iter().filter(|(_, s)| s.is_some()).map(|(i, _)| *i).collect();
            prop_assert_eq!(&open, &m.open);
            prop_assert_eq!(&failed, &m.counted.keys().copied().collect::<BTreeSet<_>>());

            let counter = Counter::default();
            counter.inc_by(7);
            let end = t.end(ended, WINDOW, &counter);
            let missing = u64::try_from(m.counted.len()).unwrap();
            let violation = missing * 100 > need && missing >= 10;
            let mut by_failure: Vec<(usize, EventId)> = m.counted.iter().map(|(i, at)| (*at, *i)).collect();
            by_failure.sort_unstable();
            let unserved: Vec<EventId> = by_failure.into_iter().take(100).map(|(_, i)| i).collect();
            let status = if ended == Status::Ok && violation { Status::Violation } else { ended };
            let window = if status == Status::Ok { WINDOW } else { NOTHING };
            prop_assert_eq!(end, End { status, window, missing, unserved });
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
                all.start(SessionId(s), relay_of(s), Charge::default());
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
                        all.sighted(RelayId(r), &id(i));
                        for (s, t) in &mut own {
                            if relay_of(s.0) == RelayId(r) {
                                t.sighted(id(i));
                            }
                        }
                    }
                    Routed::Take(s) => {
                        let got = all.take(SessionId(s)).map(|t| t.end(Status::Ok, WINDOW, &counter));
                        let want = own.remove(&SessionId(s)).map(|t| t.end(Status::Ok, WINDOW, &counter));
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
                let got = all.take(s).map(|t| t.end(Status::Ok, WINDOW, &counter));
                prop_assert_eq!(got, Some(t.end(Status::Ok, WINDOW, &counter)));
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
        t.need(2_000_000);
        for n in 0..2_000_000 {
            t.sighted(id(n));
        }
        assert_eq!(t.ids.len(), 0);

        let n = u32::try_from(FAILED_KEPT).unwrap() + 10;
        for i in 0..n {
            t.wanted(id(i));
            t.failed(id(i));
        }
        for i in 0..n {
            t.sighted(id(i));
        }
        assert_eq!(t.ids.len(), 1_000_000);
        let end = t.end(Status::Ok, WINDOW, &Counter::default());
        assert_eq!(end.missing, 1_000_010);
        assert_eq!(end.unserved, (0..100).map(id).collect::<Vec<_>>());
    }

    /// A Tally with `need` and `missing` ids wanted and failed.
    fn failing(need: u64, missing: u32) -> Tally {
        let mut t = Tally::default();
        t.need(need);
        for n in 0..missing {
            t.wanted(id(n));
            t.failed(id(n));
        }
        t
    }

    // Property: the rule at its edges. `need` 1,000: 10 unserved ends `ok` with its window (10 × 100 = 1,000 is not
    // above it); 11 is `violation` and covers nothing. `need` 500: 9 is `ok` (below the smallest count of 10); 10 is
    // `violation`. `interrupted` and `inconsistent` keep their status and cover nothing, with their ids counted; an
    // id still open counts nothing. Restricted: the id of a kind 1059 event counts as any other, as no body tells
    // its kind. Each end adds its `missing` to the counter once.
    // Source of truth: the rule `missing × 100 > need and missing ≥ 10` and the status table of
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
        for (need, missing, ended, status, window) in cases {
            let mut t = failing(need, missing);
            // Open at the end: no count.
            t.wanted(id(1_000_000));
            let end = t.end(ended, WINDOW, &counter);
            total += u64::from(missing);
            assert_eq!(
                (end.status, end.window, end.missing, end.unserved.len()),
                (
                    status,
                    window,
                    u64::from(missing),
                    usize::try_from(missing).unwrap()
                ),
                "need {need}, missing {missing}, {ended:?}"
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
        let end = t.end(Status::Ok, WINDOW, &Counter::default());
        assert_eq!((end.status, end.missing), (Status::Violation, 11));
        assert!(end.unserved.contains(&restricted));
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
            t.need(1);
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
        tallies.get_mut(&sb).unwrap().sighted(e);
        let counter = Counter::default();
        let ends: Vec<u64> = tallies
            .into_values()
            .map(|t| t.end(Status::Ok, WINDOW, &counter).missing)
            .collect();
        assert_eq!(ends, [1, 0]);
        assert_eq!(counter.get(), 1);
    }
}
