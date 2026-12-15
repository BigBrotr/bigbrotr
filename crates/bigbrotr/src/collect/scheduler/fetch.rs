//! The body fetch of NIP-77 history (docs/spec/collect.md#nip77, "Wanted rows and the body fetch"): which relay each
//! wanted id is asked of next, when an id has failed, and when a session that waits on its wanted ids ends. No I/O
//! and no clock: the role sends each `Request` with `Handle::fetch`, gives its end to `report`, and writes the counts
//! that `report` returns into the `wanted` rows.
//!
//! One count per id, shared by every session that holds the id: the third failure is a fact of the id, not of the
//! session that asked, so it fails in every session that holds it. Only a `missed` id is a failed attempt. An
//! `unsent` id counts nothing and ends its session (docs/spec/collect.md#backoff, rule 3): no new request goes out,
//! so no id waits for a relay that cannot be asked.

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_core::{EventId, RelayId, SessionId};

/// The failed attempts after which an id has failed (docs/spec/collect.md#nip77).
pub(crate) const ATTEMPTS: u8 = 3;
/// The ids of one request: one filter (docs/spec/collect.md#nip77).
pub(crate) const IDS_PER_REQUEST: usize = 500;

/// A wanted id as a session takes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Wanted {
    pub(crate) id: EventId,
    /// The relays with a `wanted` row of the id. The session's own relay is one, also when the list omits it.
    pub(crate) holders: Vec<RelayId>,
    /// `wanted.attempts`: the failed attempts so far, of any session.
    pub(crate) attempts: u8,
}

/// One body request: ids that one relay is asked, for one session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Request {
    /// The key of its `report`.
    pub(crate) no: u64,
    pub(crate) session: SessionId,
    pub(crate) relay: RelayId,
    /// At most `IDS_PER_REQUEST`, sorted.
    pub(crate) ids: Vec<EventId>,
}

/// Why a session stops waiting on its wanted ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum End {
    /// Each of its ids arrived or failed: the session writes its final row by its own rules.
    Done,
    /// A request did not go out, and no refusal stopped it (a failed dial).
    Interrupted,
    /// A refusal or the host pause stopped a request.
    Refused,
}

/// What `step` decided.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Step {
    pub(crate) requests: Vec<Request>,
    /// Each id that failed, once for each session that held it then: its count in `missing`.
    pub(crate) failed: Vec<(SessionId, EventId)>,
    /// Sessions that wait on nothing more; each is named once and forgotten.
    pub(crate) ended: Vec<(SessionId, End)>,
}

/// The open wanted ids of the running NEG sessions and their open requests.
#[derive(Debug, Default)]
pub(crate) struct Fetch {
    sessions: BTreeMap<SessionId, Session>,
    ids: BTreeMap<EventId, Id>,
    open: BTreeMap<u64, Request>,
    next_no: u64,
    failed: Vec<(SessionId, EventId)>,
}

#[derive(Debug)]
struct Session {
    relay: RelayId,
    ids: BTreeSet<EventId>,
    /// Set by the first request that did not go out: no new request, the end waits for the open ones.
    stop: Option<End>,
    requests: usize,
}

#[derive(Debug, Default)]
struct Id {
    holders: BTreeSet<RelayId>,
    attempts: u8,
    /// Failed attempts by relay, in RAM only.
    asked: BTreeMap<RelayId, u32>,
    /// The running sessions that hold it.
    sessions: BTreeSet<SessionId>,
    /// In an open request: never in two.
    sent: bool,
}

impl Fetch {
    /// A NEG session of `relay` starts to wait on `wanted`. An id at `ATTEMPTS` already has failed: it is reported at
    /// the next `step` and not asked.
    pub(crate) fn add(&mut self, session: SessionId, relay: RelayId, wanted: &[Wanted]) {
        let s = self.sessions.entry(session).or_insert_with(|| Session {
            relay,
            ids: BTreeSet::new(),
            stop: None,
            requests: 0,
        });
        for w in wanted {
            if w.attempts >= ATTEMPTS {
                self.failed.push((session, w.id));
                continue;
            }
            let id = self.ids.entry(w.id).or_default();
            id.holders.extend(w.holders.iter().copied());
            id.holders.insert(s.relay);
            id.attempts = id.attempts.max(w.attempts);
            id.sessions.insert(session);
            s.ids.insert(w.id);
        }
    }

    /// The next requests, at most `slots` (the free fetch connections), the failed ids and the ended sessions.
    /// `served`: bytes each relay served in the last 24 h; a relay not in it served none.
    pub(crate) fn step(&mut self, served: &BTreeMap<RelayId, u64>, slots: usize) -> Step {
        let bytes = |r: &RelayId| served.get(r).copied().unwrap_or(0);
        let mut buckets: BTreeMap<(SessionId, RelayId), Vec<EventId>> = BTreeMap::new();
        for (id, e) in &self.ids {
            if e.sent {
                continue;
            }
            let live: Vec<(SessionId, RelayId)> = e
                .sessions
                .iter()
                .filter_map(|n| self.sessions.get(n).map(|s| (*n, s)))
                .filter(|(_, s)| s.stop.is_none())
                .map(|(n, s)| (n, s.relay))
                .collect();
            let Some(&(first, _)) = live.first() else {
                continue;
            };
            let times = |r: &RelayId| e.asked.get(r).copied().unwrap_or(0);
            // A session asks its own relay first; then each holder not yet asked, fewest bytes first, ties by relay
            // id; then the one asked fewest times. So a sole holder is asked `ATTEMPTS` times.
            let own = live
                .iter()
                .filter(|(_, r)| e.holders.contains(r) && times(r) == 0)
                .min_by_key(|(_, r)| (bytes(r), *r))
                .copied();
            // The own relay of a live session is always a holder, so the second pick always finds one.
            let pick = own.or_else(|| {
                e.holders
                    .iter()
                    .min_by_key(|r| (times(r), bytes(r), **r))
                    .map(|r| (first, *r))
            });
            let Some((session, relay)) = pick else {
                continue;
            };
            buckets.entry((session, relay)).or_default().push(*id);
        }
        let mut requests = Vec::new();
        'all: for ((session, relay), ids) in buckets {
            for chunk in ids.chunks(IDS_PER_REQUEST) {
                if requests.len() == slots {
                    break 'all;
                }
                for id in chunk {
                    if let Some(e) = self.ids.get_mut(id) {
                        e.sent = true;
                    }
                }
                if let Some(s) = self.sessions.get_mut(&session) {
                    s.requests += 1;
                }
                let r = Request {
                    no: self.next_no,
                    session,
                    relay,
                    ids: chunk.to_vec(),
                };
                self.next_no += 1;
                self.open.insert(r.no, r.clone());
                requests.push(r);
            }
        }
        let ended: Vec<(SessionId, End)> = self
            .sessions
            .iter()
            .filter(|(_, s)| s.requests == 0)
            .filter_map(|(n, s)| match s.stop {
                Some(stop) => Some((*n, stop)),
                None if s.ids.is_empty() => Some((*n, End::Done)),
                None => None,
            })
            .collect();
        for (n, _) in &ended {
            self.forget(*n);
        }
        Step {
            requests,
            failed: std::mem::take(&mut self.failed),
            ended,
        }
    }

    /// The end of request `no` (`Report::Fetched`): `missed` were asked and not served, `unsent` never went out,
    /// `refused` a refusal or the host pause stopped it. Every other id of the request arrived. Returns the new
    /// `wanted.attempts` of each counted id, to write; a request that is not open (reported twice, or to a relay
    /// stopped since) counts nothing.
    pub(crate) fn report(
        &mut self,
        no: u64,
        missed: &[EventId],
        unsent: &[EventId],
        refused: bool,
    ) -> Vec<(EventId, u8)> {
        let Some(req) = self.open.remove(&no) else {
            return Vec::new();
        };
        let missed: BTreeSet<&EventId> = missed.iter().collect();
        let unsent: BTreeSet<&EventId> = unsent.iter().collect();
        let mut counted = Vec::new();
        let mut stopped = false;
        for id in &req.ids {
            if unsent.contains(id) {
                stopped = true;
                if let Some(e) = self.ids.get_mut(id) {
                    e.sent = false;
                    if e.sessions.is_empty() {
                        self.ids.remove(id);
                    }
                }
            } else if missed.contains(id) {
                let Some(e) = self.ids.get_mut(id) else {
                    continue;
                };
                e.sent = false;
                e.attempts = e.attempts.saturating_add(1);
                *e.asked.entry(req.relay).or_default() += 1;
                counted.push((*id, e.attempts));
                let (failed, unheld) = (e.attempts >= ATTEMPTS, e.sessions.is_empty());
                if failed || unheld {
                    self.close(id, failed);
                }
            } else {
                self.close(id, false);
            }
        }
        if let Some(s) = self.sessions.get_mut(&req.session) {
            s.requests -= 1;
            if stopped {
                // A refusal explains the stop better than a failed dial of another request.
                let end = if refused {
                    End::Refused
                } else {
                    End::Interrupted
                };
                s.stop = Some(s.stop.map_or(end, |e| e.max(end)));
            }
        }
        counted
    }

    /// The registry stopped the actor of `relay` (`registry::stops`): its sessions are ended there, its open
    /// requests will get no `Fetched`, and no id is asked of it again. The ids of those requests count nothing and
    /// can be asked of another holder.
    pub(crate) fn stop_relay(&mut self, relay: RelayId) {
        let ended: Vec<SessionId> = self
            .sessions
            .iter()
            .filter(|(_, s)| s.relay == relay)
            .map(|(n, _)| *n)
            .collect();
        for n in ended {
            self.forget(n);
        }
        let gone: Vec<u64> = self
            .open
            .iter()
            .filter(|(_, r)| r.relay == relay)
            .map(|(n, _)| *n)
            .collect();
        for no in gone {
            if let Some(req) = self.open.remove(&no) {
                for id in &req.ids {
                    if let Some(e) = self.ids.get_mut(id) {
                        e.sent = false;
                        if e.sessions.is_empty() {
                            self.ids.remove(id);
                        }
                    }
                }
                if let Some(s) = self.sessions.get_mut(&req.session) {
                    s.requests -= 1;
                }
            }
        }
        for e in self.ids.values_mut() {
            e.holders.remove(&relay);
        }
    }

    /// The id arrived or failed: it leaves every session that holds it.
    fn close(&mut self, id: &EventId, failed: bool) {
        let Some(e) = self.ids.remove(id) else {
            return;
        };
        for n in e.sessions {
            if let Some(s) = self.sessions.get_mut(&n) {
                s.ids.remove(id);
                if failed {
                    self.failed.push((n, *id));
                }
            }
        }
    }

    /// The session leaves. An id that no session holds and no request carries goes too: its count lives on in its
    /// `wanted` row.
    fn forget(&mut self, session: SessionId) {
        let Some(s) = self.sessions.remove(&session) else {
            return;
        };
        for id in s.ids {
            if let Some(e) = self.ids.get_mut(&id) {
                e.sessions.remove(&session);
                if e.sessions.is_empty() && !e.sent {
                    self.ids.remove(&id);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet, HashMap};

    use bigbrotr_core::{EventId, RelayId, SessionId};
    use proptest::prelude::*;

    use super::{ATTEMPTS, End, Fetch, IDS_PER_REQUEST, Request, Wanted};
    use crate::collect::scheduler::plan::WANTED_CAP;

    const A: RelayId = RelayId(1);
    const B: RelayId = RelayId(2);
    const C: RelayId = RelayId(3);
    const S1: SessionId = SessionId(10);
    const S2: SessionId = SessionId(11);

    fn id(n: u32) -> EventId {
        let mut b = [0; 32];
        b[..4].copy_from_slice(&n.to_be_bytes());
        EventId(b)
    }

    fn wanted(n: u32, holders: &[RelayId], attempts: u8) -> Wanted {
        Wanted {
            id: id(n),
            holders: holders.to_vec(),
            attempts,
        }
    }

    fn none() -> BTreeMap<RelayId, u64> {
        BTreeMap::new()
    }

    /// One request of the step, asserted to be the only one.
    fn only(requests: &[Request]) -> &Request {
        assert_eq!(requests.len(), 1, "{requests:?}");
        &requests[0]
    }

    /// The model of the order, written from the text of the rule (issue #1436), apart from the sort key of the code:
    /// the session's own relay first; then the holder not yet asked with the fewest bytes, ties by relay id; then
    /// the holder asked fewest times, ties as before.
    fn model_pick(
        own: RelayId,
        holders: &BTreeSet<RelayId>,
        asked: &HashMap<RelayId, u32>,
        served: &BTreeMap<RelayId, u64>,
    ) -> RelayId {
        let bytes = |r: RelayId| served.get(&r).copied().unwrap_or(0);
        if asked.get(&own).copied().unwrap_or(0) == 0 {
            return own;
        }
        let not_asked: Vec<RelayId> = holders
            .iter()
            .copied()
            .filter(|r| !asked.contains_key(r))
            .collect();
        if !not_asked.is_empty() {
            let least = not_asked.iter().map(|r| bytes(*r)).min().unwrap();
            return *not_asked
                .iter()
                .filter(|r| bytes(**r) == least)
                .min()
                .unwrap();
        }
        let fewest = holders.iter().map(|r| asked[r]).min().unwrap();
        let least = holders
            .iter()
            .filter(|r| asked[*r] == fewest)
            .map(|r| bytes(*r))
            .min()
            .unwrap();
        *holders
            .iter()
            .filter(|r| asked[*r] == fewest && bytes(**r) == least)
            .min()
            .unwrap()
    }

    /// 1 to 5 holders, 1 and 2 often; relay ids from a small pool, so bytes and ids tie.
    fn holders() -> impl Strategy<Value = Vec<RelayId>> {
        prop_oneof![
            3 => Just(1usize),
            3 => Just(2usize),
            1 => 3usize..=5,
        ]
        .prop_flat_map(|n| proptest::sample::subsequence((1..=6).collect::<Vec<u32>>(), n))
        .prop_map(|v| v.into_iter().map(RelayId).collect())
    }

    #[derive(Clone, Copy, Debug)]
    enum Outcome {
        Missed,
        Served,
        Unsent,
    }

    fn outcome() -> impl Strategy<Value = Outcome> {
        prop_oneof![
            8 => Just(Outcome::Missed),
            2 => Just(Outcome::Served),
            1 => Just(Outcome::Unsent),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        /// fetch::order_and_missing. Each request follows the rule of the model; each id is reported failed once,
        /// at its third failed attempt counted from its `wanted` row, also with 1 holder; after an `unsent` the
        /// session sends nothing more and ends `refused` or `interrupted` by the flag once its requests are back.
        #[test]
        fn order_and_missing(
            ids in proptest::collection::vec((holders(), 0u8..ATTEMPTS), 1..12),
            served in proptest::collection::btree_map((1u32..=6).prop_map(RelayId), 0u64..3, 0..6),
            outcomes in proptest::collection::vec((outcome(), any::<bool>()), 1..200),
            slots in 1usize..4,
        ) {
            // The own relay is the first holder of the first id; it announced every id of its session.
            let own = ids[0].0[0];
            let wanted: Vec<Wanted> = ids
                .iter()
                .enumerate()
                .map(|(n, (h, a))| wanted(u32::try_from(n).unwrap(), h, *a))
                .collect();
            let mut fetch = Fetch::default();
            fetch.add(S1, own, &wanted);
            let mut holders: HashMap<EventId, BTreeSet<RelayId>> = HashMap::new();
            let mut attempts: HashMap<EventId, u8> = HashMap::new();
            let mut asked: HashMap<EventId, HashMap<RelayId, u32>> = HashMap::new();
            for w in &wanted {
                let mut h: BTreeSet<RelayId> = w.holders.iter().copied().collect();
                h.insert(own);
                holders.insert(w.id, h);
                attempts.insert(w.id, w.attempts);
            }
            let mut failed: BTreeSet<EventId> = BTreeSet::new();
            let mut closed: BTreeSet<EventId> = BTreeSet::new();
            let mut stop: Option<End> = None;
            let mut ended = None;
            let mut next = outcomes.iter().cycle();
            for _ in 0..400 {
                let step = fetch.step(&served, slots);
                for (s, f) in &step.failed {
                    prop_assert_eq!(*s, S1);
                    prop_assert!(failed.insert(*f), "an id is reported failed twice");
                    prop_assert_eq!(attempts[f], ATTEMPTS);
                }
                for (s, e) in &step.ended {
                    prop_assert_eq!(*s, S1);
                    prop_assert!(ended.replace(*e).is_none(), "a session ends twice");
                }
                prop_assert!(step.requests.len() <= slots);
                if ended.is_some() {
                    prop_assert!(step.requests.is_empty());
                    break;
                }
                if stop.is_some() {
                    prop_assert!(step.requests.is_empty(), "a request after an unsent");
                }
                for r in &step.requests {
                    for i in &r.ids {
                        let pick = model_pick(own, &holders[i], &asked.get(i).cloned().unwrap_or_default(), &served);
                        prop_assert_eq!(r.relay, pick);
                    }
                }
                for r in &step.requests {
                    let (mut missed, mut unsent) = (Vec::new(), Vec::new());
                    let mut refused = false;
                    for i in &r.ids {
                        let &(o, flag) = next.next().unwrap();
                        match o {
                            Outcome::Missed => {
                                missed.push(*i);
                                let a = attempts.get_mut(i).unwrap();
                                *a += 1;
                                *asked.entry(*i).or_default().entry(r.relay).or_default() += 1;
                                if *a == ATTEMPTS {
                                    closed.insert(*i);
                                }
                            }
                            Outcome::Served => {
                                closed.insert(*i);
                            }
                            Outcome::Unsent => {
                                unsent.push(*i);
                                refused |= flag;
                            }
                        }
                    }
                    if !unsent.is_empty() {
                        let end = if refused { End::Refused } else { End::Interrupted };
                        stop = Some(stop.map_or(end, |e| e.max(end)));
                    }
                    let counted = fetch.report(r.no, &missed, &unsent, refused);
                    let want: Vec<(EventId, u8)> = missed.iter().map(|i| (*i, attempts[i])).collect();
                    prop_assert_eq!(counted, want);
                }
            }
            let model_failed: BTreeSet<EventId> =
                attempts.iter().filter(|(_, a)| **a == ATTEMPTS).map(|(i, _)| *i).collect();
            prop_assert_eq!(failed, model_failed);
            let all_closed = closed.len() == wanted.len();
            let want_end = stop.or(if all_closed { Some(End::Done) } else { None });
            prop_assert_eq!(ended, want_end);
            if ended.is_some() {
                // Nothing of the session stays in RAM: its open ids live on in their `wanted` rows.
                prop_assert!(fetch.sessions.is_empty() && fetch.ids.is_empty() && fetch.open.is_empty());
            }
        }
    }

    #[test]
    fn unsent_ends_session() {
        let served = none();
        // 600 ids of A: two open requests. The first comes back with one unsent id: no new request, no end while
        // the second is open, even with holders not yet asked.
        let ids: Vec<Wanted> = (0..600).map(|n| wanted(n, &[A, B, C], 0)).collect();
        for (refused, end) in [(true, End::Refused), (false, End::Interrupted)] {
            let mut fetch = Fetch::default();
            fetch.add(S1, A, &ids);
            let step = fetch.step(&served, 16);
            assert_eq!(step.requests.len(), 2);
            let (r1, r2) = (&step.requests[0], &step.requests[1]);
            let counted = fetch.report(r1.no, &r1.ids[1..], &r1.ids[..1], refused);
            assert_eq!(
                counted.len(),
                r1.ids.len() - 1,
                "the missed ids count, the unsent one does not"
            );
            let step = fetch.step(&served, 16);
            assert!(
                step.requests.is_empty() && step.ended.is_empty(),
                "{step:?}"
            );
            // A second report of the same request counts nothing.
            assert!(fetch.report(r1.no, &r1.ids, &[], false).is_empty());
            fetch.report(r2.no, &r2.ids, &[], false);
            let step = fetch.step(&served, 16);
            assert!(step.requests.is_empty());
            assert_eq!(step.ended, vec![(S1, end)]);
            assert!(step.failed.is_empty());
        }

        // A sole holder's id, 10 sessions ended by `unsent`: the attempts that the caller writes stay 0, and the
        // id fails only at the third `missed`.
        let mut fetch = Fetch::default();
        let mut attempts = 0;
        for n in 0..10 {
            let session = SessionId(100 + n);
            fetch.add(session, A, &[wanted(7, &[A], attempts)]);
            let r = only(&fetch.step(&served, 16).requests).clone();
            assert_eq!(r.relay, A);
            let counted = fetch.report(r.no, &[], &r.ids, n % 2 == 0);
            assert!(counted.is_empty());
            let step = fetch.step(&served, 16);
            assert!(step.failed.is_empty());
            assert_eq!(step.ended.len(), 1);
        }
        fetch.add(S2, A, &[wanted(7, &[A], attempts)]);
        let mut r = only(&fetch.step(&served, 16).requests).clone();
        for third in [false, false, true] {
            assert_eq!(r.relay, A);
            let counted = fetch.report(r.no, &r.ids, &[], false);
            attempts = counted[0].1;
            let step = fetch.step(&served, 16);
            if third {
                assert!(step.requests.is_empty());
                assert_eq!(step.failed, vec![(S2, id(7))]);
                assert_eq!(step.ended, vec![(S2, End::Done)]);
            } else {
                assert!(step.failed.is_empty() && step.ended.is_empty());
                r = only(&step.requests).clone();
            }
        }
        assert_eq!(attempts, ATTEMPTS);
    }

    #[test]
    fn requests_bounded() {
        let served = none();
        let ids: Vec<Wanted> = (0..1_200).map(|n| wanted(n, &[A], 0)).collect();
        let mut fetch = Fetch::default();
        fetch.add(S1, A, &ids);
        // At the cap of one free connection: one request of 500; the next step sends the rest and nothing twice.
        let first = fetch.step(&served, 1).requests;
        let rest = fetch.step(&served, 16).requests;
        assert!(
            fetch.step(&served, 16).requests.is_empty(),
            "every id is in an open request"
        );
        let all: Vec<&Request> = first.iter().chain(&rest).collect();
        assert_eq!(
            all.iter().map(|r| r.ids.len()).collect::<Vec<_>>(),
            [500, 500, 200]
        );
        let mut seen = BTreeSet::new();
        for r in &all {
            assert_eq!(r.relay, A);
            assert!(r.ids.len() <= IDS_PER_REQUEST);
            for i in &r.ids {
                assert!(seen.insert(*i), "an id in two open requests");
            }
        }
        assert_eq!(seen.len(), 1_200);
        // A relay that never serves: each id is asked 3 times of its sole holder, then fails once.
        let mut failed = 0;
        let mut ended = Vec::new();
        let mut open: Vec<Request> = all.into_iter().cloned().collect();
        for _ in 0..ATTEMPTS {
            for r in &open {
                assert_eq!(r.relay, A);
                fetch.report(r.no, &r.ids, &[], false);
            }
            let step = fetch.step(&served, 16);
            failed += step.failed.len();
            ended.extend(step.ended);
            open = step.requests;
        }
        assert_eq!(failed, 1_200);
        assert!(open.is_empty());
        assert_eq!(ended, vec![(S1, End::Done)]);
        assert!(fetch.ids.is_empty() && fetch.open.is_empty());

        // At the cap of `wanted` rows of one relay and of the fetch connections: 16 requests of 500 distinct ids.
        let cap = u32::try_from(WANTED_CAP).unwrap();
        let ids: Vec<Wanted> = (0..cap).map(|n| wanted(n, &[A], 0)).collect();
        let mut fetch = Fetch::default();
        fetch.add(S1, A, &ids);
        let step = fetch.step(&served, 16);
        assert_eq!(step.requests.len(), 16);
        let distinct: BTreeSet<EventId> = step
            .requests
            .iter()
            .flat_map(|r| r.ids.iter().copied())
            .collect();
        assert_eq!(distinct.len(), 16 * IDS_PER_REQUEST);
    }

    /// Three holders and a relay that never serves: own relay, then the others by bytes and ties by relay id.
    #[test]
    fn never_served_goes_round_the_holders() {
        for (served, order) in [
            (BTreeMap::from([(B, 5), (C, 1)]), [A, C, B]),
            (BTreeMap::from([(B, 1), (C, 1)]), [A, B, C]),
            (none(), [A, B, C]),
        ] {
            let mut fetch = Fetch::default();
            fetch.add(S1, A, &[wanted(1, &[C, B], 0)]);
            for (n, relay) in order.iter().enumerate() {
                let step = fetch.step(&served, 16);
                let r = only(&step.requests);
                assert_eq!(r.relay, *relay);
                let counted = fetch.report(r.no, &r.ids, &[], false);
                assert_eq!(counted, vec![(id(1), u8::try_from(n + 1).unwrap())]);
            }
            let step = fetch.step(&served, 16);
            assert_eq!(step.failed, vec![(S1, id(1))]);
            assert_eq!(step.ended, vec![(S1, End::Done)]);
        }
    }

    /// Odd wanted entries: a row at 3 attempts fails at once and is never asked; an id twice keeps one count; a list
    /// without the own relay still asks it first; two sessions of one id share its count and both see it fail.
    #[test]
    fn odd_entries() {
        let served = none();
        let mut fetch = Fetch::default();
        fetch.add(
            S1,
            A,
            &[
                wanted(1, &[A], ATTEMPTS),
                wanted(2, &[], 1),
                wanted(2, &[B], 0),
            ],
        );
        fetch.add(S2, B, &[wanted(2, &[A, B], 1)]);
        let step = fetch.step(&served, 16);
        assert_eq!(step.failed, vec![(S1, id(1))]);
        let r = only(&step.requests).clone();
        assert_eq!((r.session, r.relay, r.ids.clone()), (S1, A, vec![id(2)]));
        assert_eq!(fetch.report(r.no, &r.ids, &[], false), vec![(id(2), 2)]);
        // The second attempt goes to B, the own relay of S2, not yet asked.
        let step = fetch.step(&served, 16);
        let r = only(&step.requests).clone();
        assert_eq!((r.session, r.relay), (S2, B));
        assert_eq!(fetch.report(r.no, &r.ids, &[], false), vec![(id(2), 3)]);
        let step = fetch.step(&served, 16);
        assert_eq!(step.failed, vec![(S1, id(2)), (S2, id(2))]);
        assert_eq!(step.ended, vec![(S1, End::Done), (S2, End::Done)]);
    }

    /// A registry change during a fetch: the stopped relays' open requests get no `Fetched`; their ids count
    /// nothing, go to the holder left, and a late report of such a request is ignored.
    #[test]
    fn registry_change_during_fetch() {
        let served = none();
        let mut fetch = Fetch::default();
        fetch.add(S1, B, &[wanted(1, &[A, B], 0), wanted(2, &[C], 0)]);
        let r = only(&fetch.step(&served, 16).requests).clone();
        assert_eq!(fetch.report(r.no, &r.ids, &[], false).len(), 2);
        let step = fetch.step(&served, 16);
        let to_a = step.requests.iter().find(|q| q.relay == A).unwrap().clone();
        let to_c = step.requests.iter().find(|q| q.relay == C).unwrap().clone();
        fetch.stop_relay(A);
        fetch.stop_relay(C);
        assert!(fetch.report(to_a.no, &to_a.ids, &[], false).is_empty());
        assert!(fetch.report(to_c.no, &to_c.ids, &[], false).is_empty());
        let step = fetch.step(&served, 16);
        let r = only(&step.requests).clone();
        assert_eq!(
            (r.session, r.relay, r.ids.clone()),
            (S1, B, vec![id(1), id(2)])
        );
        assert_eq!(
            fetch.report(r.no, &r.ids, &[], false),
            vec![(id(1), 2), (id(2), 2)]
        );

        // The session's own relay stops while its request to another relay is open: the session is gone with no end
        // of its own (the registry ended it), and the request still counts when it comes back.
        let mut fetch = Fetch::default();
        fetch.add(S1, A, &[wanted(1, &[A, B], 1)]);
        let r = only(&fetch.step(&served, 16).requests).clone();
        assert_eq!(r.relay, A);
        fetch.report(r.no, &r.ids, &[], false);
        let r = only(&fetch.step(&served, 16).requests).clone();
        assert_eq!(r.relay, B);
        fetch.stop_relay(A);
        assert_eq!(fetch.report(r.no, &r.ids, &[], false), vec![(id(1), 3)]);
        assert_eq!(fetch.step(&served, 16), super::Step::default());
        assert!(fetch.ids.is_empty() && fetch.open.is_empty());
    }
}
