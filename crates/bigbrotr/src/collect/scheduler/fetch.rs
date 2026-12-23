//! The body fetch of NIP-77 history (docs/spec/collect.md#nip77, "Wanted rows and the body fetch"): which relay each
//! wanted id is asked of next, when an id has failed, and when a session that waits on its wanted ids ends. No I/O
//! and no clock: the role sends each `Request` with `Handle::fetch`, gives its end to `report`, and writes the counts
//! that `report` returns into the `wanted` rows.
//!
//! One count per id, shared by every session that holds the id: at the third failure it fails in each of them whose
//! relay was asked for it. A session whose relay was not keeps it for one attempt more, at that relay only; a turn of
//! the sweep does not. Only a `missed` id is a failed attempt. An `unsent` id counts nothing and ends its session
//! (docs/spec/collect.md#backoff, rule 3): no new request goes out, so no id waits for a relay that cannot be asked.
//!
//! The connections are shared: a relay has at most one open request, and the free connections go round the relays in
//! turn, and round the sessions of a relay in turn. So a relay with a backlog of 1,000,000 ids holds one connection
//! and the other relays are asked beside it (docs/spec/collect.md#limits: only the relay at its limit waits). An id
//! takes its relay when it is free (new, back from a request, or left by a session), so a step costs the freed ids
//! and the relays with a queue, not every open id.
//!
//! A relay is away while a session or a probe runs in its actor (`Ways::runs`) or a request to it is `late`: a request
//! would wait behind that. It gets none, and an id goes to another relay that has it, or waits for the first of them to
//! come back. When the relay is back, the ids of its own sessions come back to it. A session whose own relay is late
//! waits for that request, as only its end says which of the ids the relay does not serve.
//!
//! Only a relay that can be asked in a step is asked at that step (`Ways::can`: it has an actor, docs/spec/collect.md#relays,
//! and its request waits for no new connection, docs/spec/collect.md#limits): the ids queued at any other relay take a
//! relay again, and a session of such a relay stops as `interrupted`. A relay that finds no free place in the history
//! pool keeps its queue for a later step.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ops::Bound;

use bigbrotr_core::{EventId, RelayId, SessionId};

use super::ways::Ways;

/// The failed attempts after which an id has failed (docs/spec/collect.md#nip77).
pub(crate) const ATTEMPTS: u8 = 3;
/// The ids of one request: one filter (docs/spec/collect.md#nip77).
pub(crate) const IDS_PER_REQUEST: usize = 500;

/// A wanted id as a session takes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Wanted {
    pub(crate) id: EventId,
    /// The relays with a `wanted` row of the id. The session's own relay is one, also when the list omits it. Rows
    /// outlive their relay's actor (blocked, dormant, alias), so only the relays that a step can ask are asked.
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
    /// Credit 0 stopped a request (docs/spec/collect.md#scheduler, "Budget"): it did not go out, or its answer was cut.
    NoCredit,
    /// A refusal or the host pause stopped a request.
    Refused,
    /// A request to the session's own relay broke the 1% rule (docs/spec/collect.md#verification): the role stops
    /// the session `violation`.
    Violation,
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

/// The open wanted ids of the running NEG sessions and of the sweep (docs/spec/collect.md#sweep), and their open
/// requests.
#[derive(Debug, Default)]
pub(crate) struct Fetch {
    sessions: BTreeMap<SessionId, Session>,
    ids: BTreeMap<EventId, Id>,
    open: BTreeMap<u64, Request>,
    /// The requests that are out for too long (`late`): their ids are free for other relays.
    late: BTreeMap<u64, Request>,
    /// The ids that take their relay at the next step.
    pending: Vec<EventId>,
    /// The ids that wait for a free request of their relay.
    queues: BTreeMap<RelayId, Queue>,
    /// The relays that were away at the last step.
    away: BTreeSet<RelayId>,
    /// The relays that came back since the last `look_again`.
    back: BTreeSet<RelayId>,
    /// The relay of the last request: the next step starts after it.
    last_relay: Option<RelayId>,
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
    /// A late request to its own relay is out: the session ends `Done` only after it, as only its `report` says what
    /// the relay does not serve.
    late: bool,
    /// The turn of its relay in the sweep, no open NIP-77 session.
    sweep: bool,
    /// It asks the ids of a refetch: every other id goes first.
    refetch: bool,
}

#[derive(Debug, Default)]
struct Queue {
    by_session: BTreeMap<SessionId, BTreeSet<EventId>>,
    /// The session of the last request to this relay: the next one starts after it.
    last: Option<SessionId>,
}

#[derive(Debug, Default)]
struct Id {
    holders: BTreeSet<RelayId>,
    attempts: u8,
    /// How often each relay did not serve it, in RAM only.
    asked: BTreeMap<RelayId, u32>,
    /// The running sessions that hold it.
    sessions: BTreeSet<SessionId>,
    place: Place,
}

/// The ids that wait for a request to `relay`.
fn queued(queues: &BTreeMap<RelayId, Queue>, relay: RelayId) -> usize {
    let of = queues.get(&relay);
    of.map_or(0, |q| q.by_session.values().map(BTreeSet::len).sum())
}

/// Where an id waits. Each place has one owner: `pending`, one queue, or one open request; a late request owns none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Place {
    /// No session that can still ask holds it.
    #[default]
    Idle,
    /// In `pending`.
    Pending,
    /// In the queue of a relay, for a session.
    Queued(RelayId, SessionId),
    /// In an open request that is not late: never in two.
    Sent,
}

impl Fetch {
    /// A NEG session of `relay` starts to wait on `wanted`. An id past its last attempt is asked once more, as this
    /// relay may never have been asked for it. An id that waits for a relay takes its relay again, with this session
    /// too.
    pub(crate) fn add(&mut self, session: SessionId, relay: RelayId, wanted: &[Wanted]) {
        let s = self.sessions.entry(session).or_insert_with(|| Session {
            relay,
            ids: BTreeSet::new(),
            stop: None,
            requests: 0,
            late: false,
            sweep: false,
            refetch: false,
        });
        let mut taken = Vec::new();
        for w in wanted {
            let id = self.ids.entry(w.id).or_default();
            id.holders.extend(w.holders.iter().copied());
            id.holders.insert(s.relay);
            id.attempts = id.attempts.max(w.attempts.min(ATTEMPTS - 1));
            id.sessions.insert(session);
            s.ids.insert(w.id);
            if id.place != Place::Sent {
                taken.push(w.id);
            }
        }
        for id in taken {
            self.unqueue(&id);
            self.release(id);
        }
    }

    /// `add` for the turn of `relay` in the sweep.
    pub(crate) fn sweep(&mut self, session: SessionId, relay: RelayId, wanted: &[Wanted]) {
        self.add(session, relay, wanted);
        if let Some(s) = self.sessions.get_mut(&session) {
            s.sweep = true;
        }
    }

    /// `sweep` for ids that a refetch asks of `relay` (docs/spec/collect.md#refetch).
    pub(crate) fn refetch(&mut self, session: SessionId, relay: RelayId, wanted: &[Wanted]) {
        self.sweep(session, relay, wanted);
        if let Some(s) = self.sessions.get_mut(&session) {
            s.refetch = true;
        }
    }

    /// Whether the sweep may give `id` to a relay that asks it soon: no session holds it, or it waits in the queue of a
    /// relay with more than `long` ids (docs/spec/collect.md#sweep).
    pub(crate) fn free(&self, id: &EventId, long: usize) -> bool {
        match self.ids.get(id).map(|e| e.place) {
            None => true,
            Some(Place::Queued(relay, _)) => queued(&self.queues, relay) > long,
            Some(Place::Idle | Place::Pending | Place::Sent) => false,
        }
    }

    /// The ids that `session` still waits on: 0 for a session that has ended or never started.
    pub(crate) fn open(&self, session: SessionId) -> usize {
        self.sessions.get(&session).map_or(0, |s| s.ids.len())
    }

    /// The relays that the next step can ask: those of the sessions and of the queues, and the holders of the ids that
    /// take a relay in it.
    pub(crate) fn relays(&self) -> BTreeSet<RelayId> {
        let pending = self.pending.iter().filter_map(|id| self.ids.get(id));
        let sessions = self.sessions.values().map(|s| s.relay);
        sessions
            .chain(self.queues.keys().copied())
            .chain(pending.flat_map(|id| id.holders.iter().copied()))
            .collect()
    }

    /// The relays with ids that wait for a request.
    pub(crate) fn queues(&self) -> impl Iterator<Item = RelayId> {
        self.queues.keys().copied()
    }

    /// Request `no` takes too long: no other relay waits for its answer. Its ids take a relay again, and count no
    /// attempt; `came`: those whose bodies it brought so far. The relay gets no other request before the `report` of
    /// this one, whose answer counts for the ids that no other request brought meanwhile.
    pub(crate) fn late(&mut self, no: u64, came: &HashSet<EventId>) {
        let Some(mut req) = self.open.remove(&no) else {
            return;
        };
        if let Some(s) = self.sessions.get_mut(&req.session) {
            s.requests -= 1;
            s.late |= s.relay == req.relay;
        }
        for id in req.ids.extract_if(.., |id| came.contains(id)) {
            self.close(&id, false);
        }
        for id in &req.ids {
            self.release(*id);
        }
        self.late.insert(no, req);
    }

    /// The ids of `session` that no open request carries leave it.
    pub(crate) fn give_back(&mut self, session: SessionId) {
        let Some(s) = self.sessions.get_mut(&session) else {
            return;
        };
        let sent = |id: &EventId| self.ids.get(id).is_some_and(|e| e.place == Place::Sent);
        let back: Vec<EventId> = s.ids.extract_if(.., |id| !sent(id)).collect();
        for id in back {
            self.unqueue(&id);
            if let Some(e) = self.ids.get_mut(&id) {
                e.sessions.remove(&session);
            }
            self.release(id);
        }
    }

    /// An open request that is not late carries `id`.
    pub(crate) fn sent(&self, id: &EventId) -> bool {
        self.ids.get(id).is_some_and(|e| e.place == Place::Sent)
    }

    /// `relay` was asked for `id` and did not serve it, as far as the sessions that hold `id` now know.
    pub(crate) fn asked(&self, id: &EventId, relay: RelayId) -> bool {
        self.ids
            .get(id)
            .is_some_and(|e| e.asked.contains_key(&relay))
    }

    /// A running session holds `id`.
    pub(crate) fn holds(&self, id: &EventId) -> bool {
        self.ids.contains_key(id)
    }

    /// The next requests, at most `slots` (the free fetch connections), the failed ids and the ended sessions.
    /// `served`: bytes each relay served in the last 24 h; a relay not in it served none. `ways`: the relays that can
    /// be asked now, of `relays`; each request takes its place there. No request of this step goes to another relay,
    /// whatever an earlier step, `add` or `stop_relay` saw. A relay with an open request gets none, nor one that is
    /// away. An open request stays open until its `report` or the `stop_relay` of its relay, also when its relay has no
    /// way any more.
    pub(crate) fn step(
        &mut self,
        served: &BTreeMap<RelayId, u64>,
        ways: &mut Ways,
        slots: usize,
    ) -> Step {
        self.leave(ways);
        self.go_and_come(ways);
        self.place(served, ways);
        let busy: BTreeSet<RelayId> = self.open.values().map(|r| r.relay).collect();
        let mut relays: Vec<RelayId> = self
            .queues
            .keys()
            .copied()
            .filter(|r| !busy.contains(r) && !self.away.contains(r))
            .collect();
        if let Some(last) = self.last_relay {
            let after = relays.partition_point(|r| *r <= last);
            relays.rotate_left(after);
        }
        let refetch = |s: &SessionId| self.sessions.get(s).is_some_and(|s| s.refetch);
        relays.sort_by_key(|r| {
            let of = self.queues.get(r);
            of.is_some_and(|q| q.by_session.keys().all(refetch))
        });
        let mut requests = Vec::new();
        for relay in relays {
            if requests.len() >= slots {
                break;
            }
            if !ways.take(relay) {
                continue;
            }
            let Some((session, ids)) = self.take(relay) else {
                continue;
            };
            for id in &ids {
                if let Some(e) = self.ids.get_mut(id) {
                    e.place = Place::Sent;
                }
            }
            if let Some(s) = self.sessions.get_mut(&session) {
                s.requests += 1;
            }
            let r = Request {
                no: self.next_no,
                session,
                relay,
                ids,
            };
            self.next_no += 1;
            self.last_relay = Some(relay);
            self.open.insert(r.no, r.clone());
            requests.push(r);
        }
        let ended: Vec<(SessionId, End)> = self
            .sessions
            .iter()
            .filter(|(_, s)| s.requests == 0)
            .filter_map(|(n, s)| match s.stop {
                Some(stop) => Some((*n, stop)),
                None if s.ids.is_empty() && !s.late => Some((*n, End::Done)),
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

    /// The end of request `no` (`Report::Fetched`): `missed` were asked and not served, and `why` stopped it before it
    /// asked the `unsent` ones or had their answer: its session ends so. Every other id of the request arrived. Returns
    /// the new `wanted.attempts` of each counted id, to write; a request that is not open (reported twice, or to a relay
    /// stopped since) counts nothing, and a late one nothing for an id that another request carries.
    pub(crate) fn report(
        &mut self,
        no: u64,
        missed: &[EventId],
        unsent: &[EventId],
        why: End,
    ) -> Vec<(EventId, u8)> {
        let late = self.late.remove(&no);
        let own = late.is_none();
        let Some(req) = late.or_else(|| self.open.remove(&no)) else {
            return Vec::new();
        };
        let missed: BTreeSet<&EventId> = missed.iter().collect();
        let unsent: BTreeSet<&EventId> = unsent.iter().collect();
        // The session of a late request to another relay asks its ids elsewhere: it does not wait for this end.
        let waits = own
            || self
                .sessions
                .get(&req.session)
                .is_some_and(|s| s.relay == req.relay);
        let mut counted = Vec::new();
        let mut stopped = false;
        for id in &req.ids {
            if unsent.contains(id) {
                stopped = waits;
                if own {
                    self.release(*id);
                }
            } else if missed.contains(id) {
                let Some(e) = self.ids.get_mut(id) else {
                    continue;
                };
                *e.asked.entry(req.relay).or_default() += 1;
                // The late request gave the id back, and another one that carries it says whether it comes.
                if !own && e.place == Place::Sent {
                    continue;
                }
                e.attempts = e.attempts.saturating_add(1);
                counted.push((*id, e.attempts));
                let failed = e.attempts >= ATTEMPTS;
                self.unqueue(id);
                if failed {
                    self.fail(id);
                } else {
                    self.release(*id);
                }
            } else {
                self.unqueue(id);
                self.close(id, false);
            }
        }
        if let Some(s) = self.sessions.get_mut(&req.session) {
            if own {
                s.requests -= 1;
            } else if s.relay == req.relay {
                s.late = false;
            }
        }
        if stopped {
            self.stop(req.session, why);
        }
        counted
    }

    /// The registry stopped the actor of `relay` (`registry::stops`): its sessions are ended there, its open
    /// requests will get no `Fetched`, and the ids of those requests and of its queue count nothing and take a relay
    /// again. Only this call closes the open requests to `relay`; a step asks nothing of a relay without a way, with or
    /// without this call.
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
        self.late.retain(|_, r| r.relay != relay);
        let gone: Vec<u64> = self
            .open
            .iter()
            .filter(|(_, r)| r.relay == relay)
            .map(|(n, _)| *n)
            .collect();
        for no in gone {
            if let Some(req) = self.open.remove(&no) {
                for id in req.ids {
                    self.release(id);
                }
                if let Some(s) = self.sessions.get_mut(&req.session) {
                    s.requests -= 1;
                }
            }
        }
        self.drop_queue(relay);
    }

    /// A relay that cannot be asked is asked nothing: the ids queued there take a relay again, and each session of such
    /// a relay stops as `interrupted` (docs/spec/collect.md#relays, #limits), also one added after its relay stopped.
    /// Else its ids wait for an own relay that is not asked, up to the rest of the hour or for ever, and the session
    /// holds its window and its month.
    fn leave(&mut self, ways: &Ways) {
        let lost: Vec<SessionId> = self
            .sessions
            .iter()
            .filter(|(_, s)| s.stop.is_none() && !ways.can(s.relay))
            .map(|(n, _)| *n)
            .collect();
        for n in lost {
            self.stop(n, End::Interrupted);
        }
        let gone: Vec<RelayId> = self
            .queues
            .keys()
            .copied()
            .filter(|r| !ways.can(*r))
            .collect();
        for relay in gone {
            self.drop_queue(relay);
        }
    }

    /// The session sends no new request and ends with `end` once its open requests are back. Its queued ids go to a
    /// session that can still ask, or wait idle for its end. The role stops a session `violation` (`End::Violation`).
    pub(crate) fn stop(&mut self, session: SessionId, end: End) {
        let Some(s) = self.sessions.get_mut(&session) else {
            return;
        };
        // A violation explains the stop best: the session's relay broke the rules, whatever else stopped a request.
        // A refusal explains it better than credit 0, and credit 0 better than a failed dial of another request or a
        // lost actor: at credit 0 no request goes out.
        s.stop = Some(s.stop.map_or(end, |e| e.max(end)));
        for id in self.dequeue_session(session) {
            self.release(id);
        }
    }

    /// The relays that are away now. The ids that wait for one that went away take a relay again; and so do those of a
    /// session of a relay that is back, which other relays got meanwhile: a session asks its own relay first.
    fn go_and_come(&mut self, ways: &Ways) {
        let late = self.late.values().map(|r| r.relay);
        let away: BTreeSet<RelayId> = late.chain(ways.running()).collect();
        let was = std::mem::replace(&mut self.away, away);
        let gone: Vec<RelayId> = self.away.difference(&was).copied().collect();
        for relay in gone {
            self.drop_queue(relay);
        }
        self.back.extend(was.difference(&self.away));
        let back = |s: &&Session| {
            s.stop.is_none() && was.contains(&s.relay) && !self.away.contains(&s.relay)
        };
        let ids: Vec<EventId> = self
            .sessions
            .values()
            .filter(back)
            .flat_map(|s| s.ids.iter().map(|id| (s.relay, *id)))
            .filter(|(own, id)| {
                let place = self.ids.get(id).map(|e| e.place);
                matches!(place, Some(Place::Queued(relay, _)) if relay != *own)
            })
            .map(|(_, id)| id)
            .collect();
        for id in ids {
            self.unqueue(&id);
            self.release(id);
        }
    }

    /// The ids that wait for a relay that is away, for the session of another one, take a relay again when a relay that
    /// has them came back since the last call; returns whether some do. It reads each id that waits so, up to all that a
    /// relay announced and does not serve, so the role calls it once in a step of the plan.
    pub(crate) fn look_again(&mut self) -> bool {
        let back = std::mem::take(&mut self.back);
        if back.is_empty() {
            return false;
        }
        let queues = self
            .away
            .iter()
            .filter_map(|r| Some((r, self.queues.get(r)?)));
        let sets = queues.flat_map(|(r, q)| q.by_session.iter().map(move |(n, set)| (r, n, set)));
        let other = |r: &RelayId, n| self.sessions.get(n).is_some_and(|s| s.relay != *r);
        let has = |id: &&EventId| {
            let holders = self.ids.get(*id).map(|e| &e.holders);
            holders.is_some_and(|h| !h.is_disjoint(&back))
        };
        let ids: Vec<EventId> = sets
            .filter(|(r, n, _)| other(r, n))
            .flat_map(|(_, _, set)| set.iter().filter(has))
            .copied()
            .collect();
        for id in &ids {
            self.unqueue(id);
            self.release(*id);
        }
        !ids.is_empty()
    }

    /// The ids queued at `relay` take a relay again.
    fn drop_queue(&mut self, relay: RelayId) {
        let Some(q) = self.queues.remove(&relay) else {
            return;
        };
        for id in q.by_session.into_values().flatten() {
            self.release(id);
        }
    }

    /// Each pending id takes its relay and the session that asks: a session asks its own relay first, of several
    /// sessions the one whose relay has the fewest ids in its queue; then each holder that can be asked and was not
    /// yet, fewest bytes first, ties by relay id; then the one asked fewest times. So a sole holder is asked `ATTEMPTS`
    /// times. Of two holders asked as often, one that is away comes last. One whose request is late comes after all
    /// others, however often they were asked, as its end can be hours away; but not when only its own session waits for
    /// the id: that session waits for the end of the request too. An id that no session can still ask waits idle.
    fn place(&mut self, served: &BTreeMap<RelayId, u64>, ways: &Ways) {
        let bytes = |r: &RelayId| served.get(r).copied().unwrap_or(0);
        let away = &self.away;
        let late: BTreeSet<RelayId> = self.late.values().map(|r| r.relay).collect();
        for id in std::mem::take(&mut self.pending) {
            let Some(e) = self.ids.get_mut(&id) else {
                continue;
            };
            if e.place != Place::Pending {
                continue;
            }
            let sessions = &self.sessions;
            let live = || {
                e.sessions.iter().filter_map(|n| {
                    sessions
                        .get(n)
                        .filter(|s| s.stop.is_none())
                        .map(|s| (*n, s.relay))
                })
            };
            let times = |r: &RelayId| e.asked.get(r).copied().unwrap_or(0);
            let own = live()
                .filter(|(_, r)| times(r) == 0 && !away.contains(r))
                .min_by_key(|(_, r)| (queued(&self.queues, *r), bytes(r), *r));
            // The own relay of a live session can be asked: `leave` stopped every other session in this step.
            let pick = own.or_else(|| {
                let (first, _) = live().next()?;
                let last = |r: &RelayId| late.contains(r) && live().any(|(_, own)| own != *r);
                e.holders
                    .iter()
                    .filter(|r| ways.can(**r))
                    .min_by_key(|r| (last(r), times(r), away.contains(r), bytes(r), **r))
                    .map(|r| (first, *r))
            });
            e.place = match pick {
                Some((session, relay)) => {
                    self.queues
                        .entry(relay)
                        .or_default()
                        .by_session
                        .entry(session)
                        .or_default()
                        .insert(id);
                    Place::Queued(relay, session)
                }
                None => Place::Idle,
            };
        }
    }

    /// The ids of the next request to `relay`: at most `IDS_PER_REQUEST` of the session after the last one asked, of a
    /// refetch only when no other session has ids there.
    fn take(&mut self, relay: RelayId) -> Option<(SessionId, Vec<EventId>)> {
        let q = self.queues.get_mut(&relay)?;
        let after = q.last.map_or(Bound::Unbounded, Bound::Excluded);
        let refetch = |s: &SessionId| self.sessions.get(s).is_some_and(|s| s.refetch);
        let session = q
            .by_session
            .range((after, Bound::Unbounded))
            .chain(q.by_session.iter())
            .map(|(n, _)| *n)
            .min_by_key(refetch)?;
        let set = q.by_session.get_mut(&session)?;
        let mut ids = Vec::with_capacity(set.len().min(IDS_PER_REQUEST));
        while ids.len() < IDS_PER_REQUEST {
            let Some(id) = set.pop_first() else {
                break;
            };
            ids.push(id);
        }
        if set.is_empty() {
            q.by_session.remove(&session);
        }
        q.last = Some(session);
        if q.by_session.is_empty() {
            self.queues.remove(&relay);
        }
        Some((session, ids))
    }

    /// The id left its queue or its request: it takes a relay at the next step, or goes when no session holds it.
    fn release(&mut self, id: EventId) {
        let Some(e) = self.ids.get_mut(&id) else {
            return;
        };
        if e.sessions.is_empty() {
            self.ids.remove(&id);
        } else if e.place != Place::Pending {
            e.place = Place::Pending;
            self.pending.push(id);
        }
    }

    /// The id leaves its queue, if it is in one.
    fn unqueue(&mut self, id: &EventId) {
        let Some(e) = self.ids.get_mut(id) else {
            return;
        };
        let Place::Queued(relay, session) = e.place else {
            return;
        };
        e.place = Place::Idle;
        let Some(q) = self.queues.get_mut(&relay) else {
            return;
        };
        if let Some(set) = q.by_session.get_mut(&session) {
            set.remove(id);
            if set.is_empty() {
                q.by_session.remove(&session);
            }
        }
        if q.by_session.is_empty() {
            self.queues.remove(&relay);
        }
    }

    /// Every queued id of the session leaves its queue; returns them.
    fn dequeue_session(&mut self, session: SessionId) -> Vec<EventId> {
        let mut ids = Vec::new();
        self.queues.retain(|_, q| {
            if let Some(set) = q.by_session.remove(&session) {
                ids.extend(set);
            }
            !q.by_session.is_empty()
        });
        for id in &ids {
            if let Some(e) = self.ids.get_mut(id) {
                e.place = Place::Idle;
            }
        }
        ids
    }

    /// The third failure of the id (docs/spec/collect.md#nip77, "Unserved ids"). It leaves each session that holds it,
    /// but not one whose relay was never asked for it: only those relays are asked now, once each.
    fn fail(&mut self, id: &EventId) {
        let sessions = &self.sessions;
        let Some(e) = self.ids.get_mut(id) else {
            return;
        };
        let asked = &e.asked;
        let unasked = |n: &SessionId| {
            let s = sessions.get(n);
            s.is_some_and(|s| !s.sweep && !asked.contains_key(&s.relay))
        };
        let left: BTreeSet<SessionId> = e.sessions.iter().copied().filter(unasked).collect();
        if left.is_empty() {
            self.close(id, true);
            return;
        }
        let relays = left.iter().filter_map(|n| sessions.get(n));
        e.holders = relays.map(|s| s.relay).collect();
        e.attempts = ATTEMPTS - 1;
        let failed: Vec<SessionId> = e.sessions.difference(&left).copied().collect();
        e.sessions = left;
        for n in failed {
            if let Some(s) = self.sessions.get_mut(&n) {
                s.ids.remove(id);
            }
            self.failed.push((n, *id));
        }
        self.release(*id);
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

    /// The session leaves now, and waits for none of its open requests: `report` takes their ends without it. Its end is
    /// `end`, or what stopped it before when that explains it better (`stop`).
    pub(crate) fn quit(&mut self, session: SessionId, end: End) -> End {
        let before = self.sessions.get(&session).and_then(|s| s.stop);
        self.forget(session);
        before.map_or(end, |e| e.max(end))
    }

    /// The session leaves. An id that no session holds and no request carries goes too: its count lives on in its
    /// `wanted` row. An id it queued takes a relay again for the sessions left.
    fn forget(&mut self, session: SessionId) {
        let Some(s) = self.sessions.remove(&session) else {
            return;
        };
        for id in &s.ids {
            if let Some(e) = self.ids.get_mut(id) {
                e.sessions.remove(&session);
                if e.sessions.is_empty() && matches!(e.place, Place::Idle | Place::Pending) {
                    self.ids.remove(id);
                }
            }
        }
        for id in self.dequeue_session(session) {
            self.release(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

    use bigbrotr_core::{EventId, RelayId, SessionId};
    use bigbrotr_net::addr::Reach;
    use proptest::prelude::*;

    use super::{ATTEMPTS, End, Fetch, IDS_PER_REQUEST, Request, Wanted, Ways};

    const A: RelayId = RelayId(1);
    const B: RelayId = RelayId(2);
    const C: RelayId = RelayId(3);
    const D: RelayId = RelayId(4);
    const E: RelayId = RelayId(5);
    const S1: SessionId = SessionId(10);
    const S2: SessionId = SessionId(11);
    const S3: SessionId = SessionId(12);
    /// The ids of a relay with a long queue: far above each number that a test asserts of it, the 500 ids of a request
    /// and the 1,001 that come back at once.
    const BACKLOG: u32 = 20_000;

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

    fn actors(relays: &[RelayId]) -> BTreeSet<RelayId> {
        relays.iter().copied().collect()
    }

    /// Relays 1 to 40 have an actor.
    fn all() -> BTreeSet<RelayId> {
        (1..=40).map(RelayId).collect()
    }

    /// `Fetch::step` with a place for each of `actors`.
    fn step_of(
        fetch: &mut Fetch,
        served: &BTreeMap<RelayId, u64>,
        actors: &BTreeSet<RelayId>,
        slots: usize,
    ) -> super::Step {
        let mut ways = Ways::open(actors.len(), actors.iter().copied());
        fetch.step(served, &mut ways, slots)
    }

    /// `step_of` with room for every request, while the actor of each of `running` runs a session.
    fn step_beside(
        fetch: &mut Fetch,
        actors: &BTreeSet<RelayId>,
        running: &[RelayId],
    ) -> super::Step {
        let mut ways = Ways::open(actors.len(), actors.iter().copied());
        for relay in running {
            ways.runs(*relay);
        }
        fetch.step(&none(), &mut ways, 16)
    }

    /// One request of the step, asserted to be the only one.
    fn only(requests: &[Request]) -> &Request {
        assert_eq!(requests.len(), 1, "{requests:?}");
        &requests[0]
    }

    /// The model of the order, written from the text of the rule (issue #1436), apart from the sort key of the code:
    /// the session's own relay first; then, of the holders with an actor, the one not yet asked with the fewest
    /// bytes, ties by relay id; then the one asked fewest times, ties as before.
    fn model_pick(
        own: RelayId,
        holders: &BTreeSet<RelayId>,
        actors: &BTreeSet<RelayId>,
        asked: &HashMap<RelayId, u32>,
        served: &BTreeMap<RelayId, u64>,
    ) -> RelayId {
        let bytes = |r: RelayId| served.get(&r).copied().unwrap_or(0);
        if asked.get(&own).copied().unwrap_or(0) == 0 {
            return own;
        }
        let holders: BTreeSet<RelayId> = holders.intersection(actors).copied().collect();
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

    // Property: an id of a refetch waits for every other id. With one place the relay that has only ids of a refetch is
    // asked last, also when its turn comes, and at a relay with both a request carries the ids of the other sessions
    // until none is left. Source of truth: docs/spec/collect.md#refetch and the ids given here.
    #[test]
    fn a_refetch_goes_last() {
        let ids = |r: std::ops::Range<u32>, holder| -> Vec<Wanted> {
            r.map(|n| wanted(n, &[holder], 0)).collect()
        };
        let mut fetch = Fetch::default();
        fetch.refetch(S1, A, &ids(0..10, A));
        fetch.refetch(S2, B, &ids(10..20, B));
        fetch.sweep(S3, B, &ids(20..620, B));
        let relays = actors(&[A, B]);
        let mut order = Vec::new();
        while order.len() < 4 {
            let step = step_of(&mut fetch, &none(), &relays, 1);
            let r = only(&step.requests);
            order.push((r.relay, r.session, r.ids.len()));
            fetch.report(r.no, &[], &[], End::Interrupted);
        }
        let last: BTreeSet<_> = order.split_off(2).into_iter().collect();
        assert_eq!(order, [(B, S3, 500), (B, S3, 100)]);
        assert_eq!(last, BTreeSet::from([(A, S1, 10), (B, S2, 10)]));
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

    /// The relays that have no actor at one step: 0 to 3 of the 6, so a queued id often loses its relay.
    fn down() -> impl Strategy<Value = Vec<RelayId>> {
        prop_oneof![
            2 => Just(0usize),
            2 => Just(1usize),
            1 => 2usize..=3,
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
        /// Requests come back in the step they went out or in the next one; a relay never has two open requests
        /// and an id is never in two. Relay 6 holds wanted rows and has no actor (blocked since), and each other
        /// relay loses its actor at some steps and has it again later: no request goes to a relay with no actor at
        /// its step. An id takes its relay by the rule when it is free, and again when that relay has no actor; a
        /// step has 0 to 3 free connections, so ids wait in the queues. In half of the cases the own relay loses its
        /// actor too: the session then sends nothing more and ends `interrupted` once its requests are back.
        #[test]
        fn order_and_missing(
            ids in proptest::collection::vec((holders(), 0u8..ATTEMPTS), 1..12),
            served in proptest::collection::btree_map((1u32..=6).prop_map(RelayId), 0u64..3, 0..6),
            outcomes in proptest::collection::vec((outcome(), any::<bool>()), 1..200),
            late in proptest::collection::vec(any::<bool>(), 1..20),
            downs in proptest::collection::vec(down(), 1..30),
            own_stays in any::<bool>(),
            slots in proptest::collection::vec(0usize..4, 1..6),
        ) {
            // The own relay is the first holder of the first id; it announced every id of its session.
            let own = ids[0].0[0];
            let base: BTreeSet<RelayId> = (1..=5).map(RelayId).chain([own]).collect();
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
            let mut is_late = late.iter().cycle();
            let mut down = downs.iter().cycle();
            let mut free = slots.iter().cycle();
            let mut held: Vec<Request> = Vec::new();
            // The relay that each id waits for, by the model.
            let mut placed: HashMap<EventId, RelayId> = HashMap::new();
            for _ in 0..400 {
                let mut actors = base.clone();
                for r in down.next().unwrap() {
                    if !(own_stays && *r == own) {
                        actors.remove(r);
                    }
                }
                if stop.is_none() && !actors.contains(&own) {
                    stop = Some(End::Interrupted);
                }
                if stop.is_none() {
                    let open: BTreeSet<EventId> = held.iter().flat_map(|r| r.ids.iter().copied()).collect();
                    for w in &wanted {
                        let waits = !closed.contains(&w.id) && !open.contains(&w.id);
                        if waits && placed.get(&w.id).is_none_or(|r| !actors.contains(r)) {
                            let pick = model_pick(
                                own,
                                &holders[&w.id],
                                &actors,
                                &asked.get(&w.id).cloned().unwrap_or_default(),
                                &served,
                            );
                            placed.insert(w.id, pick);
                        }
                    }
                }
                let slots = *free.next().unwrap();
                let step = step_of(&mut fetch, &served, &actors, slots);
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
                    prop_assert!(step.requests.is_empty() && held.is_empty());
                    break;
                }
                if stop.is_some() {
                    prop_assert!(step.requests.is_empty(), "a request after the session stopped");
                }
                let mut relays = BTreeSet::new();
                let mut sent = BTreeSet::new();
                for r in held.iter().chain(&step.requests) {
                    prop_assert!(relays.insert(r.relay), "two open requests to one relay");
                    for i in &r.ids {
                        prop_assert!(sent.insert(*i), "an id in two open requests");
                    }
                }
                for r in &step.requests {
                    prop_assert!(actors.contains(&r.relay), "a relay with no actor is asked");
                    for i in &r.ids {
                        prop_assert_eq!(Some(r.relay), placed.remove(i));
                    }
                }
                let mut back = std::mem::take(&mut held);
                for r in step.requests {
                    if *is_late.next().unwrap() {
                        held.push(r);
                    } else {
                        back.push(r);
                    }
                }
                for r in &back {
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
                    let counted = fetch.report(r.no, &missed, &unsent, if refused { End::Refused } else { End::Interrupted });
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
                prop_assert!(fetch.queues.is_empty());
            }
        }
    }

    #[test]
    fn unsent_ends_session() {
        let (served, actors) = (none(), all());
        // 600 ids of A, also held by B and C. The first 500 go to A and come back missed; then two requests are
        // open, to B (those 500) and to A (the other 100). The one to B comes back with one unsent id: no new
        // request and no end while the one to A is open, also with holders not yet asked.
        let ids: Vec<Wanted> = (0..600).map(|n| wanted(n, &[A, B, C], 0)).collect();
        for end in [End::Refused, End::Interrupted, End::NoCredit] {
            let mut fetch = Fetch::default();
            fetch.add(S1, A, &ids);
            let r0 = only(&step_of(&mut fetch, &served, &actors, 16).requests).clone();
            assert_eq!((r0.relay, r0.ids.len()), (A, 500));
            assert_eq!(
                fetch.report(r0.no, &r0.ids, &[], End::Interrupted).len(),
                500
            );
            let step = step_of(&mut fetch, &served, &actors, 16);
            assert_eq!(
                step.requests
                    .iter()
                    .map(|r| (r.relay, r.ids.len()))
                    .collect::<Vec<_>>(),
                [(B, 500), (A, 100)]
            );
            let (r1, r2) = (&step.requests[0], &step.requests[1]);
            let counted = fetch.report(r1.no, &r1.ids[1..], &r1.ids[..1], end);
            assert_eq!(
                counted.len(),
                r1.ids.len() - 1,
                "the missed ids count, the unsent one does not"
            );
            let step = step_of(&mut fetch, &served, &actors, 16);
            assert!(
                step.requests.is_empty() && step.ended.is_empty(),
                "{step:?}"
            );
            // A second report of the same request counts nothing.
            assert!(
                fetch
                    .report(r1.no, &r1.ids, &[], End::Interrupted)
                    .is_empty()
            );
            fetch.report(r2.no, &r2.ids, &[], End::Interrupted);
            let step = step_of(&mut fetch, &served, &actors, 16);
            assert!(step.requests.is_empty());
            assert_eq!(step.ended, vec![(S1, end)]);
            assert!(step.failed.is_empty());
            assert!(fetch.ids.is_empty() && fetch.queues.is_empty());
        }

        // A sole holder's id, 10 sessions ended by `unsent`: the attempts that the caller writes stay 0, and the
        // id fails only at the third `missed`.
        let mut fetch = Fetch::default();
        let mut attempts = 0;
        for n in 0..10 {
            let session = SessionId(100 + n);
            fetch.add(session, A, &[wanted(7, &[A], attempts)]);
            let r = only(&step_of(&mut fetch, &served, &actors, 16).requests).clone();
            assert_eq!(r.relay, A);
            let why =
                [End::Refused, End::Interrupted, End::NoCredit][usize::try_from(n % 3).unwrap()];
            let counted = fetch.report(r.no, &[], &r.ids, why);
            assert!(counted.is_empty());
            let step = step_of(&mut fetch, &served, &actors, 16);
            assert!(step.failed.is_empty());
            assert_eq!(step.ended, [(session, why)]);
        }
        fetch.add(S2, A, &[wanted(7, &[A], attempts)]);
        let mut r = only(&step_of(&mut fetch, &served, &actors, 16).requests).clone();
        for third in [false, false, true] {
            assert_eq!(r.relay, A);
            let counted = fetch.report(r.no, &r.ids, &[], End::Interrupted);
            attempts = counted[0].1;
            let step = step_of(&mut fetch, &served, &actors, 16);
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

    /// The stop of the role after a request of the session to its own relay broke the 1% rule (#2046): the session
    /// sends no new request, its queued ids wait idle, and it ends `Violation` once its open request is back, also
    /// when that request comes back with a refused id; nothing of it stays. Source of truth: the order of the ends that
    /// `stop` keeps, a violation first (docs/spec/collect.md#history-wait: a violation gives the violation wait, a
    /// refusal nothing).
    #[test]
    fn violation_ends_session() {
        let (served, actors) = (none(), all());
        // 600 ids of A, also held by B: the first 500 go to A, the other 100 wait in A's queue.
        let ids: Vec<Wanted> = (0..600).map(|n| wanted(n, &[A, B], 0)).collect();
        let mut fetch = Fetch::default();
        fetch.add(S1, A, &ids);
        let r = only(&step_of(&mut fetch, &served, &actors, 16).requests).clone();
        assert_eq!((r.relay, r.ids.len()), (A, 500));
        fetch.stop(S1, End::Violation);
        assert_eq!(
            step_of(&mut fetch, &served, &actors, 16),
            super::Step::default()
        );
        fetch.report(r.no, &r.ids[1..], &r.ids[..1], End::Refused);
        let step = step_of(&mut fetch, &served, &actors, 16);
        assert!(step.requests.is_empty() && step.failed.is_empty());
        assert_eq!(step.ended, vec![(S1, End::Violation)]);
        assert!(fetch.sessions.is_empty() && fetch.ids.is_empty() && fetch.queues.is_empty());
    }

    /// fetch::requests_bounded. 1,200 open ids of A, also held by B and C, none ever served: requests of at most
    /// 500 ids, one relay each, never two open to one relay, and no id in two open requests. Each id is asked of A,
    /// B and C in turn, then fails once, and the session ends `Done`.
    #[test]
    fn requests_bounded() {
        let (served, actors) = (none(), all());
        let ids: Vec<Wanted> = (0..1_200).map(|n| wanted(n, &[A, B, C], 0)).collect();
        let mut fetch = Fetch::default();
        fetch.add(S1, A, &ids);
        let mut sizes = Vec::new();
        let mut asks: BTreeMap<EventId, Vec<RelayId>> = BTreeMap::new();
        let (mut failed, mut ended) = (BTreeSet::new(), Vec::new());
        for _ in 0..10 {
            let step = step_of(&mut fetch, &served, &actors, 16);
            for f in step.failed {
                assert!(failed.insert(f), "an id failed twice");
            }
            ended.extend(step.ended);
            let mut relays = BTreeSet::new();
            let mut seen = BTreeSet::new();
            for r in &step.requests {
                assert!(relays.insert(r.relay), "two open requests to one relay");
                assert!(r.ids.len() <= IDS_PER_REQUEST);
                for i in &r.ids {
                    assert!(seen.insert(*i), "an id in two open requests");
                }
            }
            // While every relay with ids left has its request open, a step sends nothing.
            assert!(
                step_of(&mut fetch, &served, &actors, 16)
                    .requests
                    .is_empty()
            );
            sizes.push(
                step.requests
                    .iter()
                    .map(|r| (r.relay, r.ids.len()))
                    .collect::<Vec<_>>(),
            );
            for r in step.requests {
                for i in &r.ids {
                    asks.entry(*i).or_default().push(r.relay);
                }
                fetch.report(r.no, &r.ids, &[], End::Interrupted);
            }
        }
        assert_eq!(
            sizes[..6],
            [
                vec![(A, 500)],
                vec![(B, 500), (A, 500)],
                vec![(B, 500), (C, 500), (A, 200)],
                vec![(B, 200), (C, 500)],
                vec![(C, 200)],
                vec![],
            ]
        );
        assert_eq!(asks.len(), 1_200);
        assert!(asks.values().all(|v| *v == [A, B, C]));
        assert_eq!(failed.len(), 1_200);
        assert_eq!(ended, vec![(S1, End::Done)]);
        assert!(fetch.ids.is_empty() && fetch.open.is_empty() && fetch.queues.is_empty());
    }

    /// Relays take turns. A never serves and holds `BACKLOG` ids; B holds 1 id and C 1,000. The backlog is placed once:
    /// later steps place only the ids that come back. With A's request open, free connections go to B and C; with one
    /// connection, the turn goes A, B, C, so B's id fails at its third ask while A still has 19,000 ids. At 16
    /// connections and 20 more relays, A takes one connection, not 16.
    #[test]
    fn relays_take_turns() {
        let (served, actors) = (none(), all());
        let backlog: Vec<Wanted> = (0..BACKLOG).map(|n| wanted(n, &[A], 0)).collect();
        let mut fetch = Fetch::default();
        fetch.add(S1, A, &backlog);
        fetch.add(S2, B, &[wanted(BACKLOG, &[B], 0)]);
        let c_ids: Vec<Wanted> = (BACKLOG + 1..BACKLOG + 1_001)
            .map(|n| wanted(n, &[C], 0))
            .collect();
        fetch.add(S3, C, &c_ids);
        let a = only(&step_of(&mut fetch, &served, &actors, 1).requests).clone();
        assert_eq!((a.relay, a.ids.len()), (A, IDS_PER_REQUEST));
        assert!(
            fetch.pending.is_empty(),
            "each id took its relay at the first step"
        );
        let b = only(&step_of(&mut fetch, &served, &actors, 1).requests).clone();
        let c = only(&step_of(&mut fetch, &served, &actors, 1).requests).clone();
        assert_eq!((b.relay, c.relay), (B, C));
        assert!(
            step_of(&mut fetch, &served, &actors, 16)
                .requests
                .is_empty()
        );
        let mut order = Vec::new();
        let (mut failed, mut ended) = (Vec::new(), Vec::new());
        let mut r = a;
        for open in [b, c] {
            fetch.report(r.no, &r.ids, &[], End::Interrupted);
            r = open;
        }
        for _ in 0..6 {
            fetch.report(r.no, &r.ids, &[], End::Interrupted);
            assert!(
                fetch.pending.len() <= 2 * IDS_PER_REQUEST + 1,
                "only the ids that came back wait to be placed"
            );
            let step = step_of(&mut fetch, &served, &actors, 1);
            assert!(fetch.pending.is_empty());
            failed.extend(step.failed);
            ended.extend(step.ended);
            r = only(&step.requests).clone();
            order.push(r.relay);
        }
        assert_eq!(order, [A, B, C, A, B, C]);
        // A's first 500 ids were asked 3 times too: they fail with B's id.
        let want: Vec<(SessionId, EventId)> = (0..500)
            .map(|n| (S1, id(n)))
            .chain([(S2, id(BACKLOG))])
            .collect();
        assert_eq!(failed, want);
        assert_eq!(ended, vec![(S2, End::Done)]);

        // The restricted case: the backlog at A, 16 connections, 20 relays more with 1 id each.
        let mut fetch = Fetch::default();
        fetch.add(S1, A, &backlog);
        for n in 0..20 {
            fetch.add(
                SessionId(100 + u64::from(n)),
                RelayId(10 + n),
                &[wanted(BACKLOG + n, &[], 0)],
            );
        }
        let step = step_of(&mut fetch, &served, &actors, 16);
        let relays: Vec<RelayId> = step.requests.iter().map(|r| r.relay).collect();
        let want: Vec<RelayId> = [A].into_iter().chain((10..25).map(RelayId)).collect();
        assert_eq!(relays, want);
        assert_eq!(step.requests[0].ids.len(), IDS_PER_REQUEST);
        for r in &step.requests {
            fetch.report(r.no, &[], &[], End::Interrupted);
        }
        let relays: Vec<RelayId> = step_of(&mut fetch, &served, &actors, 16)
            .requests
            .iter()
            .map(|r| r.relay)
            .collect();
        let want: Vec<RelayId> = (25..30).map(RelayId).chain([A]).collect();
        assert_eq!(relays, want);
    }

    /// The sessions of one relay take turns: a request for S2 to A does not wait behind S1's backlog there.
    #[test]
    fn sessions_take_turns() {
        let (served, actors) = (none(), all());
        let backlog: Vec<Wanted> = (0..1_000).map(|n| wanted(n, &[A], 0)).collect();
        let mut fetch = Fetch::default();
        fetch.add(S1, A, &backlog);
        fetch.add(S2, B, &[wanted(5_000, &[B, A], 0)]);
        let step = step_of(&mut fetch, &served, &actors, 16);
        let (to_a, to_b) = (step.requests[0].clone(), step.requests[1].clone());
        assert_eq!(
            (to_a.relay, to_a.session, to_b.relay, to_b.session),
            (A, S1, B, S2)
        );
        fetch.report(to_b.no, &to_b.ids, &[], End::Interrupted);
        assert!(
            step_of(&mut fetch, &served, &actors, 16)
                .requests
                .is_empty(),
            "A is busy"
        );
        fetch.report(to_a.no, &to_a.ids, &[], End::Interrupted);
        let r = only(&step_of(&mut fetch, &served, &actors, 16).requests).clone();
        assert_eq!((r.relay, r.session, r.ids), (A, S2, vec![id(5_000)]));
    }

    /// Three holders and a relay that never serves: own relay, then the others by bytes and ties by relay id.
    #[test]
    fn never_served_goes_round_the_holders() {
        let actors = all();
        for (served, order) in [
            (BTreeMap::from([(B, 5), (C, 1)]), [A, C, B]),
            (BTreeMap::from([(B, 1), (C, 1)]), [A, B, C]),
            (none(), [A, B, C]),
        ] {
            let mut fetch = Fetch::default();
            fetch.add(S1, A, &[wanted(1, &[C, B], 0)]);
            for (n, relay) in order.iter().enumerate() {
                let step = step_of(&mut fetch, &served, &actors, 16);
                let r = only(&step.requests);
                assert_eq!(r.relay, *relay);
                let counted = fetch.report(r.no, &r.ids, &[], End::Interrupted);
                assert_eq!(counted, vec![(id(1), u8::try_from(n + 1).unwrap())]);
            }
            let step = step_of(&mut fetch, &served, &actors, 16);
            assert_eq!(step.failed, vec![(S1, id(1))]);
            assert_eq!(step.ended, vec![(S1, End::Done)]);
        }
    }

    /// Odd wanted entries: a row at 3 attempts is asked once, of its own relay; an id twice keeps one count; a list
    /// without the own relay still asks it first; two sessions of one id share its count and both see it fail.
    #[test]
    fn odd_entries() {
        let (served, actors) = (none(), all());
        let mut fetch = Fetch::default();
        fetch.add(S1, A, &[wanted(1, &[A], ATTEMPTS)]);
        let r = only(&step_of(&mut fetch, &served, &actors, 16).requests).clone();
        assert_eq!((r.relay, &r.ids[..]), (A, &[id(1)][..]));
        assert_eq!(
            fetch.report(r.no, &r.ids, &[], End::Interrupted),
            vec![(id(1), 3)]
        );
        let step = step_of(&mut fetch, &served, &actors, 16);
        assert_eq!(
            (step.failed, step.ended),
            (vec![(S1, id(1))], vec![(S1, End::Done)])
        );

        let mut fetch = Fetch::default();
        fetch.add(S1, A, &[wanted(2, &[], 1), wanted(2, &[B], 0)]);
        fetch.add(S2, B, &[wanted(2, &[A, B], 1)]);
        let step = step_of(&mut fetch, &served, &actors, 16);
        let r = only(&step.requests).clone();
        assert_eq!((r.session, r.relay, r.ids.clone()), (S1, A, vec![id(2)]));
        assert_eq!(
            fetch.report(r.no, &r.ids, &[], End::Interrupted),
            vec![(id(2), 2)]
        );
        // The second attempt goes to B, the own relay of S2, not yet asked.
        let step = step_of(&mut fetch, &served, &actors, 16);
        let r = only(&step.requests).clone();
        assert_eq!((r.session, r.relay), (S2, B));
        assert_eq!(
            fetch.report(r.no, &r.ids, &[], End::Interrupted),
            vec![(id(2), 3)]
        );
        let step = step_of(&mut fetch, &served, &actors, 16);
        assert_eq!(step.failed, vec![(S1, id(2)), (S2, id(2))]);
        assert_eq!(step.ended, vec![(S1, End::Done), (S2, End::Done)]);
    }

    /// A relay whose actor stopped, or that never had one, keeps its wanted rows but is never asked: also when a
    /// later session names it again (the sequence of the review of PR #1475). D is a holder that never had an actor.
    #[test]
    fn stopped_relay_not_asked_again() {
        let served = none();
        let mut fetch = Fetch::default();
        fetch.add(S1, B, &[wanted(1, &[A, B, D], 0)]);
        let r = only(&step_of(&mut fetch, &served, &actors(&[A, B, C]), 16).requests).clone();
        assert_eq!(r.relay, B);
        fetch.report(r.no, &r.ids, &[], End::Interrupted);
        fetch.stop_relay(A);
        let live = actors(&[B, C]);
        fetch.add(S2, C, &[wanted(1, &[A, B, C, D], 1)]);
        let r = only(&step_of(&mut fetch, &served, &live, 16).requests).clone();
        assert_eq!((r.relay, r.session), (C, S2));
        assert_eq!(
            fetch.report(r.no, &r.ids, &[], End::Interrupted),
            vec![(id(1), 2)]
        );
        let r = only(&step_of(&mut fetch, &served, &live, 16).requests).clone();
        assert_eq!((r.relay, r.session), (B, S1));
        assert_eq!(
            fetch.report(r.no, &r.ids, &[], End::Interrupted),
            vec![(id(1), 3)]
        );
        let step = step_of(&mut fetch, &served, &live, 16);
        assert_eq!(step.failed, vec![(S1, id(1)), (S2, id(1))]);

        // A sole holder with an actor and a holder without one: the id is asked 3 times of its own relay and fails.
        let mut fetch = Fetch::default();
        fetch.add(S1, B, &[wanted(2, &[D], 0)]);
        for n in 1..=ATTEMPTS {
            let r = only(&step_of(&mut fetch, &served, &live, 16).requests).clone();
            assert_eq!(r.relay, B);
            assert_eq!(
                fetch.report(r.no, &r.ids, &[], End::Interrupted),
                vec![(id(2), n)]
            );
        }
        let step = step_of(&mut fetch, &served, &live, 16);
        assert_eq!(step.failed, vec![(S1, id(2))]);
        assert_eq!(step.ended, vec![(S1, End::Done)]);
    }

    /// A relay that is not in the `actors` of a step is asked nothing at that step, whatever `add`, `stop_relay` or
    /// an earlier step saw (the two sequences of round 2 of the review of PR #1475), and a session of such a relay
    /// ends `interrupted` once its requests are back.
    #[test]
    fn relay_without_actor_not_asked() {
        let served = none();
        // The registry read races the end of A's NEG session: the stop of A comes first, then the session's ids.
        let mut fetch = Fetch::default();
        fetch.stop_relay(A);
        fetch.add(S1, A, &[wanted(1, &[A, B], 0)]);
        let step = step_of(&mut fetch, &served, &actors(&[B]), 16);
        assert!(step.requests.is_empty(), "{step:?}");
        assert!(step.failed.is_empty());
        assert_eq!(step.ended, vec![(S1, End::Interrupted)]);
        assert!(fetch.sessions.is_empty() && fetch.ids.is_empty() && fetch.queues.is_empty());

        // B has the id in its queue and then leaves `actors` with no `stop_relay`: the id goes back to A. B gets an
        // actor again and is asked then: it is the holder not yet asked.
        let mut fetch = Fetch::default();
        fetch.add(S1, A, &[wanted(1, &[A, B], 0)]);
        let r = only(&step_of(&mut fetch, &served, &actors(&[A, B]), 16).requests).clone();
        assert_eq!(r.relay, A);
        fetch.report(r.no, &r.ids, &[], End::Interrupted);
        assert!(
            step_of(&mut fetch, &served, &actors(&[A, B]), 0)
                .requests
                .is_empty()
        );
        assert_eq!(fetch.queues.keys().copied().collect::<Vec<_>>(), [B]);
        let r = only(&step_of(&mut fetch, &served, &actors(&[A]), 16).requests).clone();
        assert_eq!((r.session, r.relay), (S1, A));
        assert!(fetch.queues.is_empty());
        assert_eq!(
            fetch.report(r.no, &r.ids, &[], End::Interrupted),
            vec![(id(1), 2)]
        );
        let r = only(&step_of(&mut fetch, &served, &actors(&[A, B]), 16).requests).clone();
        assert_eq!((r.session, r.relay), (S1, B));
        assert_eq!(
            fetch.report(r.no, &r.ids, &[], End::Interrupted),
            vec![(id(1), 3)]
        );
        let step = step_of(&mut fetch, &served, &actors(&[A, B]), 16);
        assert_eq!(step.failed, vec![(S1, id(1))]);
        assert_eq!(step.ended, vec![(S1, End::Done)]);

        // A loses its actor with two requests of its session open, to A and to B, and 500 ids in the queue of B: no
        // new request, also when B is free again. Each open request still counts, and the session ends only when
        // both are back. A second actor of A changes nothing.
        let ids: Vec<Wanted> = (0..1_100).map(|n| wanted(n, &[A, B], 0)).collect();
        let mut fetch = Fetch::default();
        fetch.add(S1, A, &ids);
        let r = only(&step_of(&mut fetch, &served, &actors(&[A, B]), 16).requests).clone();
        fetch.report(r.no, &r.ids, &[], End::Interrupted);
        let step = step_of(&mut fetch, &served, &actors(&[A, B]), 16);
        let (to_b, r) = (step.requests[0].clone(), step.requests[1].clone());
        assert_eq!(
            (to_b.relay, to_b.ids.len(), r.relay, r.ids.len()),
            (B, 500, A, 500)
        );
        fetch.report(r.no, &r.ids, &[], End::Interrupted);
        let to_a = only(&step_of(&mut fetch, &served, &actors(&[A, B]), 16).requests).clone();
        assert_eq!((to_a.relay, to_a.ids.len()), (A, 100));
        assert_eq!(
            fetch.queues[&B].by_session[&S1].len(),
            500,
            "queued behind B"
        );
        assert_eq!(
            step_of(&mut fetch, &served, &actors(&[B]), 16),
            super::Step::default()
        );
        assert!(fetch.queues.is_empty());
        assert_eq!(
            fetch
                .report(to_b.no, &to_b.ids, &[], End::Interrupted)
                .len(),
            500
        );
        for live in [actors(&[B]), actors(&[A, B])] {
            assert_eq!(
                step_of(&mut fetch, &served, &live, 16),
                super::Step::default()
            );
        }
        assert_eq!(
            fetch
                .report(to_a.no, &to_a.ids, &[], End::Interrupted)
                .len(),
            100
        );
        let step = step_of(&mut fetch, &served, &actors(&[A, B]), 16);
        assert!(step.requests.is_empty() && step.failed.is_empty());
        assert_eq!(step.ended, vec![(S1, End::Interrupted)]);
        assert!(fetch.ids.is_empty() && fetch.queues.is_empty() && fetch.open.is_empty());

        // Two sessions hold one id. A, the own relay of the first, has no actor: the id is asked for the second
        // session, of B and C and never of A, and it fails for the second session only.
        let live = actors(&[B, C]);
        let mut fetch = Fetch::default();
        fetch.add(S1, A, &[wanted(1, &[A, B, C], 0)]);
        fetch.add(S2, B, &[wanted(1, &[A, B, C], 0)]);
        assert!(step_of(&mut fetch, &served, &all(), 0).requests.is_empty());
        assert_eq!(fetch.queues[&A].by_session[&S1].len(), 1, "queued at A");
        let mut ended = Vec::new();
        for (n, relay) in [B, C, B].into_iter().enumerate() {
            let step = step_of(&mut fetch, &served, &live, 16);
            ended.extend(step.ended);
            let r = only(&step.requests);
            assert_eq!((r.session, r.relay), (S2, relay));
            let counted = fetch.report(r.no, &r.ids, &[], End::Interrupted);
            assert_eq!(counted, vec![(id(1), u8::try_from(n + 1).unwrap())]);
        }
        assert_eq!(ended, vec![(S1, End::Interrupted)]);
        let step = step_of(&mut fetch, &served, &live, 16);
        assert_eq!(step.failed, vec![(S2, id(1))]);
        assert_eq!(step.ended, vec![(S2, End::Done)]);

        // The restricted case: A holds `BACKLOG` ids, 500 in its open request and the others in its queue, and loses
        // its actor with no `stop_relay`. One step takes the queue away; the session ends when the open request is
        // back, and nothing stays in RAM.
        let backlog: Vec<Wanted> = (0..BACKLOG).map(|n| wanted(n, &[A, B], 0)).collect();
        let mut fetch = Fetch::default();
        fetch.add(S1, A, &backlog);
        let r = only(&step_of(&mut fetch, &served, &all(), 16).requests).clone();
        assert_eq!((r.relay, r.ids.len()), (A, IDS_PER_REQUEST));
        assert_eq!(
            fetch.queues[&A].by_session[&S1].len(),
            backlog.len() - IDS_PER_REQUEST
        );
        assert_eq!(
            step_of(&mut fetch, &served, &live, 16),
            super::Step::default()
        );
        assert!(fetch.queues.is_empty() && fetch.pending.is_empty());
        assert_eq!(
            fetch.report(r.no, &r.ids, &[], End::Interrupted).len(),
            IDS_PER_REQUEST
        );
        let step = step_of(&mut fetch, &served, &live, 16);
        assert!(step.requests.is_empty() && step.failed.is_empty());
        assert_eq!(step.ended, vec![(S1, End::Interrupted)]);
        assert!(fetch.sessions.is_empty() && fetch.ids.is_empty() && fetch.open.is_empty());
    }

    /// A registry change during a fetch: the stopped relays' open requests get no `Fetched`; their ids count
    /// nothing, go to the holder left, and a late report of such a request is ignored.
    #[test]
    fn registry_change_during_fetch() {
        let served = none();
        let mut fetch = Fetch::default();
        fetch.add(S1, B, &[wanted(1, &[A, B], 0), wanted(2, &[C], 0)]);
        let r = only(&step_of(&mut fetch, &served, &all(), 16).requests).clone();
        assert_eq!(fetch.report(r.no, &r.ids, &[], End::Interrupted).len(), 2);
        let step = step_of(&mut fetch, &served, &all(), 16);
        let to_a = step.requests.iter().find(|q| q.relay == A).unwrap().clone();
        let to_c = step.requests.iter().find(|q| q.relay == C).unwrap().clone();
        fetch.stop_relay(A);
        fetch.stop_relay(C);
        let live = actors(&[B]);
        assert!(
            fetch
                .report(to_a.no, &to_a.ids, &[], End::Interrupted)
                .is_empty()
        );
        assert!(
            fetch
                .report(to_c.no, &to_c.ids, &[], End::Interrupted)
                .is_empty()
        );
        let step = step_of(&mut fetch, &served, &live, 16);
        let r = only(&step.requests).clone();
        assert_eq!(
            (r.session, r.relay, r.ids.clone()),
            (S1, B, vec![id(1), id(2)])
        );
        assert_eq!(
            fetch.report(r.no, &r.ids, &[], End::Interrupted),
            vec![(id(1), 2), (id(2), 2)]
        );

        // A stops with a request open and ids queued behind it: both go back to B, the one holder left.
        let mut fetch = Fetch::default();
        let ids: Vec<Wanted> = (0..1_100).map(|n| wanted(n, &[A, B], 0)).collect();
        fetch.add(S1, B, &ids);
        let r = only(&step_of(&mut fetch, &served, &all(), 16).requests).clone();
        assert_eq!((r.relay, r.ids.len()), (B, 500));
        fetch.report(r.no, &r.ids, &[], End::Interrupted);
        let step = step_of(&mut fetch, &served, &all(), 16);
        let to_a = step.requests.iter().find(|q| q.relay == A).unwrap().clone();
        let to_b = step.requests.iter().find(|q| q.relay == B).unwrap().clone();
        assert_eq!((to_a.ids.len(), to_b.ids.len()), (500, 500));
        fetch.report(to_b.no, &to_b.ids, &[], End::Interrupted);
        let to_b = only(&step_of(&mut fetch, &served, &all(), 16).requests).clone();
        assert_eq!((to_b.relay, to_b.ids.len()), (B, 100));
        assert_eq!(
            fetch.queues[&A].by_session[&S1].len(),
            500,
            "queued behind A"
        );
        fetch.stop_relay(A);
        assert!(
            fetch
                .report(to_a.no, &to_a.ids, &[], End::Interrupted)
                .is_empty()
        );
        fetch.report(to_b.no, &to_b.ids, &[], End::Interrupted);
        let mut asked = 0;
        for _ in 0..20 {
            for r in step_of(&mut fetch, &served, &live, 16).requests {
                assert_eq!(r.relay, B);
                asked += r.ids.len();
                fetch.report(r.no, &[], &[], End::Interrupted);
            }
        }
        assert_eq!(
            asked, 1_100,
            "the 500 open at A, the 500 queued there, the 100 back from B"
        );
        assert!(fetch.sessions.is_empty() && fetch.ids.is_empty() && fetch.queues.is_empty());

        // The session's own relay stops while its request to another relay is open: the session is gone with no end
        // of its own (the registry ended it), and the request still counts when it comes back.
        let mut fetch = Fetch::default();
        fetch.add(S1, A, &[wanted(1, &[A, B], 1)]);
        let r = only(&step_of(&mut fetch, &served, &all(), 16).requests).clone();
        assert_eq!(r.relay, A);
        fetch.report(r.no, &r.ids, &[], End::Interrupted);
        let r = only(&step_of(&mut fetch, &served, &all(), 16).requests).clone();
        assert_eq!(r.relay, B);
        fetch.stop_relay(A);
        assert_eq!(
            fetch.report(r.no, &r.ids, &[], End::Interrupted),
            vec![(id(1), 3)]
        );
        assert_eq!(
            step_of(&mut fetch, &served, &actors(&[B]), 16),
            super::Step::default()
        );
        assert!(fetch.ids.is_empty() && fetch.open.is_empty());
    }

    // Property: a relay that cannot be asked before the next hour is asked nothing: an id queued there goes to another
    // holder, and its session ends `interrupted`, so it holds no month; an id that nobody else announced leaves the
    // fetch. A relay that only finds no free place keeps its ids, and is asked at the next step with one. Source of
    // truth: docs/spec/collect.md#nip77 ("Wanted rows and the body fetch") and #history-reach. Race: the last connection
    // of the hour goes between two steps.
    #[test]
    fn relay_that_waits_for_the_next_hour() {
        let mut fetch = Fetch::default();
        fetch.add(S1, A, &[wanted(1, &[A, B], 0), wanted(2, &[A], 0)]);
        fetch.add(S2, B, &[wanted(1, &[A, B], 0)]);
        let step = step_of(&mut fetch, &none(), &actors(&[A, B]), 0);
        assert_eq!(step, super::Step::default());
        let ways = |places: usize| {
            let mut ways = Ways::new(places);
            ways.add(A, Reach::Wait, "a");
            ways.add(B, Reach::Dial(1), "b");
            ways
        };
        let step = fetch.step(&none(), &mut ways(0), 16);
        assert_eq!(step.requests, []);
        assert_eq!(step.ended, vec![(S1, End::Interrupted)]);
        assert!(!fetch.holds(&id(2)));
        let step = fetch.step(&none(), &mut ways(1), 16);
        let r = only(&step.requests);
        assert_eq!((r.relay, r.session, &r.ids[..]), (B, S2, &[id(1)][..]));
        assert_eq!(step.ended, vec![]);
    }

    // Property: the ids of a late request that did not come go to the next holder in the same step, with no attempt
    // counted, and those that came are done; its relay gets no other request before the end of the late one. That end
    // counts for no id that another request carries, and for one that none carries it is an attempt like any other.
    // When it did not go out, the session of another relay goes on. Source of truth: docs/spec/collect.md#slow-request;
    // the counts are written by hand. Hostile: B takes the request and answers part of it. Race: the late end comes
    // while C is asked for the same ids.
    #[test]
    fn a_late_request_frees_its_ids() {
        let ids: Vec<Wanted> = (1..=4).map(|n| wanted(n, &[A, B, C], 0)).collect();
        let of = |ns: &[u32]| ns.iter().map(|n| id(*n)).collect::<Vec<_>>();
        let served = BTreeMap::from([(C, 10)]);
        let actors = actors(&[A, B, C]);
        for unsent in [false, true] {
            let mut fetch = Fetch::default();
            fetch.add(S1, A, &ids);
            let a = only(&step_of(&mut fetch, &served, &actors, 16).requests).clone();
            fetch.report(a.no, &a.ids, &[], End::Interrupted);
            let b = only(&step_of(&mut fetch, &served, &actors, 16).requests).clone();
            assert_eq!((b.relay, &b.ids), (B, &of(&[1, 2, 3, 4])));
            fetch.late(b.no, &HashSet::from([id(1)]));
            // More ids of B's own: none goes out while its late request is open.
            fetch.add(S2, B, &[wanted(9, &[B], 0)]);
            let step = step_of(&mut fetch, &served, &actors, 16);
            let c = only(&step.requests).clone();
            assert_eq!((c.relay, &c.ids), (C, &of(&[2, 3, 4])), "{unsent}");
            if unsent {
                assert_eq!(
                    fetch.report(b.no, &[], &of(&[2, 3, 4]), End::Interrupted),
                    []
                );
            } else {
                // C carries 2 and 3: only C says whether they come. B brings 4 before C.
                assert_eq!(fetch.report(b.no, &of(&[2, 3]), &[], End::Interrupted), []);
            }
            let counted = fetch.report(c.no, &of(&[2]), &[], End::Interrupted);
            assert_eq!(counted, [(id(2), 2)], "one attempt of A, one of C");
            let step = step_of(&mut fetch, &served, &actors, 16);
            assert_eq!(step.ended, []);
            let left: Vec<_> = step
                .requests
                .iter()
                .map(|r| (r.session, r.ids.clone()))
                .collect();
            // The relay that was asked fewest times is B again, for its own id or for the one left.
            assert!(
                left.contains(&(S2, of(&[9]))) || left.contains(&(S1, of(&[2]))),
                "{left:?}"
            );
        }
    }

    // Property: the third failure of an id at another relay fails it there and not in the session of a relay that has
    // not answered for it yet, here in a late request. When that end says that the relay does not serve the id, the id
    // has failed there too and the session ends `Done`; when the request never went out, the session ends
    // `Interrupted`. The session of the other relay ends at once. Source of truth: docs/spec/collect.md#slow-request and
    // #nip77 ("Unserved ids"). Race: the third failure comes before the late end.
    #[test]
    fn a_session_waits_for_its_own_late_request() {
        let actors = actors(&[A, B]);
        for (unsent, end) in [(true, End::Interrupted), (false, End::Done)] {
            let mut fetch = Fetch::default();
            fetch.add(S1, A, &[wanted(1, &[A, B], 0)]);
            let a = only(&step_of(&mut fetch, &none(), &actors, 16).requests).clone();
            fetch.late(a.no, &HashSet::new());
            fetch.add(S2, B, &[wanted(1, &[A, B], 0)]);
            for n in 1..=ATTEMPTS {
                let step = step_of(&mut fetch, &none(), &actors, 16);
                let b = only(&step.requests).clone();
                assert_eq!((b.relay, step.ended), (B, vec![]));
                assert_eq!(
                    fetch.report(b.no, &b.ids, &[], End::Interrupted),
                    [(id(1), n)]
                );
            }
            let step = step_of(&mut fetch, &none(), &actors, 16);
            assert_eq!(step.failed, [(S2, id(1))]);
            assert_eq!((step.requests, step.ended), (vec![], vec![(S2, End::Done)]));
            let (missed, not) = if unsent {
                (&[][..], &a.ids[..])
            } else {
                (&a.ids[..], &[][..])
            };
            let counted: &[_] = if unsent { &[] } else { &[(id(1), 3)] };
            assert_eq!(fetch.report(a.no, missed, not, End::Interrupted), counted);
            let step = step_of(&mut fetch, &none(), &actors, 16);
            assert_eq!(step.failed.len(), counted.len());
            assert_eq!(step.ended, [(S1, end)]);
            assert!(fetch.ids.is_empty() && fetch.sessions.is_empty() && fetch.late.is_empty());
        }
    }

    // Property: no relay that announces ids and serves none makes another relay lose them. A wants 1,000 ids and its
    // request of the first 500 is late; B announced some of the others and is asked for them three times. A is asked
    // for each of those once then, serves them all, and no id fails in its session: with 9 of them its window was
    // covered without those events, with 500 an honest A ended `violation`. Source of truth: docs/spec/collect.md#nip77
    // ("Unserved ids"). Hostile: B serves nothing. Race: the third failure comes while the request of A is out.
    #[test]
    fn an_id_fails_only_at_a_relay_that_was_asked() {
        let actors = actors(&[A, B]);
        for both in [1u32, 9, 500] {
            let mut fetch = Fetch::default();
            let holders = |n: u32| {
                if n < 1_000 - both {
                    &[A][..]
                } else {
                    &[A, B][..]
                }
            };
            let ids: Vec<Wanted> = (0..1_000).map(|n| wanted(n, holders(n), 0)).collect();
            fetch.add(S1, A, &ids);
            let late = only(&step_of(&mut fetch, &none(), &actors, 16).requests).clone();
            assert_eq!((late.relay, late.ids.len()), (A, 500));
            fetch.late(late.no, &HashSet::new());
            fetch.add(S2, B, &ids[1_000 - usize::try_from(both).unwrap()..]);
            let mut asked: BTreeMap<RelayId, usize> = BTreeMap::new();
            let mut failed = Vec::new();
            loop {
                let step = step_of(&mut fetch, &none(), &actors, 16);
                failed.extend(step.failed);
                let Some(r) = step.requests.first() else {
                    break;
                };
                assert_eq!(r.relay, B);
                *asked.entry(B).or_default() += r.ids.len();
                fetch.report(r.no, &r.ids, &[], End::Interrupted);
            }
            let of_b = usize::try_from(both).unwrap();
            assert_eq!(asked, BTreeMap::from([(B, 3 * of_b)]));
            assert!(failed.len() == of_b && failed.iter().all(|(n, _)| *n == S2));
            fetch.report(late.no, &[], &[], End::Interrupted);
            let mut of_a = Vec::new();
            loop {
                let step = step_of(&mut fetch, &none(), &actors, 16);
                assert_eq!(step.failed, []);
                if !step.ended.is_empty() {
                    assert_eq!(step.ended, [(S1, End::Done)]);
                    break;
                }
                let r = only(&step.requests);
                assert_eq!(r.relay, A);
                of_a.extend(r.ids.iter().copied());
                fetch.report(r.no, &[], &[], End::Interrupted);
            }
            of_a.sort_unstable();
            assert_eq!(of_a, (500..1_000).map(id).collect::<Vec<_>>());
        }
    }

    // Property: the bound of an id that nobody serves: three requests, and one more to each relay with an open session
    // that was not asked in them; a turn of the sweep gives none. The sessions of A, C and D want the id with two
    // attempts behind it, so A's failure is the third: C and D are asked once each, B, which has only a row, and E, in
    // the sweep, are not. Source of truth: docs/spec/collect.md#nip77 ("Unserved ids"), counted by hand.
    #[test]
    fn each_relay_with_a_session_is_asked_once_more() {
        let actors = all();
        let mut fetch = Fetch::default();
        let of = |attempts| [wanted(1, &[A, B, C, D, E], attempts)];
        fetch.add(S1, A, &of(2));
        fetch.sweep(SessionId(9), E, &of(0));
        let a = only(&step_beside(&mut fetch, &actors, &[E]).requests).clone();
        fetch.add(S2, C, &of(0));
        fetch.add(S3, D, &of(0));
        assert_eq!(
            fetch.report(a.no, &a.ids, &[], End::Interrupted),
            [(id(1), 3)]
        );
        let mut relays = vec![a.relay];
        let mut failed = Vec::new();
        loop {
            let step = step_of(&mut fetch, &none(), &actors, 16);
            failed.extend(step.failed);
            let Some(r) = step.requests.first() else {
                break;
            };
            relays.push(r.relay);
            assert_eq!(
                fetch.report(r.no, &r.ids, &[], End::Interrupted),
                [(id(1), 3)]
            );
        }
        assert_eq!(relays, [A, C, D]);
        let of_first = [(SessionId(9), id(1)), (S1, id(1))];
        assert_eq!(
            failed,
            [&of_first[..], &[(S2, id(1)), (S3, id(1))]].concat()
        );
        assert!(fetch.ids.is_empty() && fetch.sessions.is_empty());
    }

    // Property: what stops a request ends its session by one rule, late or not: a late request to the session's own relay
    // ends it `Refused`, `NoCredit` or `Interrupted`, by the reason, and one to another relay ends nothing, as another
    // holder is asked. Source of truth: docs/spec/collect.md#slow-request, #scheduler ("Budget") and #nip77.
    #[test]
    fn a_late_request_stops_only_a_session_of_its_relay() {
        let actors = actors(&[A, B]);
        for why in [End::Refused, End::NoCredit, End::Interrupted] {
            // S1 of A: `own` has its late request at A, the other one at B.
            for own in [true, false] {
                let mut fetch = Fetch::default();
                fetch.add(S1, A, &[wanted(1, &[A, B], 0)]);
                let mut r = only(&step_of(&mut fetch, &none(), &actors, 16).requests).clone();
                if !own {
                    fetch.report(r.no, &r.ids, &[], End::Interrupted);
                    r = only(&step_of(&mut fetch, &none(), &actors, 16).requests).clone();
                }
                assert_eq!(r.relay, if own { A } else { B });
                fetch.late(r.no, &HashSet::new());
                assert_eq!(fetch.report(r.no, &[], &r.ids, why), []);
                let step = step_of(&mut fetch, &none(), &actors, 16);
                if own {
                    assert_eq!((step.requests, step.ended), (vec![], vec![(S1, why)]));
                } else {
                    assert_eq!(only(&step.requests).ids, r.ids, "{why:?}");
                    assert_eq!(step.ended, []);
                }
            }
        }
    }

    // Property: a relay whose late request ended is asked for the ids of its own session again, also for those that went
    // into the queue of another holder meanwhile. Source of truth: docs/spec/collect.md#nip77, rule 1 (first the relay
    // that announced the id in the current session): of 10,000 ids that A and C have, A asks each one but those of the
    // request that C had by then. Race: the session of A brings its ids while the late request of another session is
    // open, and that one ends in the next moment.
    #[test]
    fn a_relay_that_was_late_is_asked_for_its_own_ids() {
        let actors = actors(&[A, B, C]);
        let mut fetch = Fetch::default();
        // S2 of B: B does not serve the id, so A is asked.
        fetch.add(S2, B, &[wanted(900_000, &[A, B], 0)]);
        let b = only(&step_of(&mut fetch, &none(), &actors, 16).requests).clone();
        fetch.report(b.no, &b.ids, &[], End::Interrupted);
        let late = only(&step_of(&mut fetch, &none(), &actors, 16).requests).clone();
        assert_eq!(late.relay, A);
        fetch.late(late.no, &HashSet::new());
        let ids: Vec<Wanted> = (0..10_000).map(|n| wanted(n, &[A, C], 0)).collect();
        fetch.add(S1, A, &ids);
        let step = step_of(&mut fetch, &none(), &actors, 16);
        let mut open = step.requests;
        assert!(open.iter().all(|r| r.relay != A), "A is late");
        fetch.report(late.no, &[], &[], End::Interrupted);
        let mut asked: BTreeMap<RelayId, usize> = BTreeMap::new();
        while !open.is_empty() {
            for r in std::mem::take(&mut open) {
                if r.session == S1 {
                    *asked.entry(r.relay).or_default() += r.ids.len();
                }
                fetch.report(r.no, &[], &[], End::Interrupted);
            }
            open = step_of(&mut fetch, &none(), &actors, 16).requests;
        }
        assert_eq!(asked, BTreeMap::from([(A, 9_500), (C, 500)]));
    }

    // Property: a relay whose actor runs a session gets no request, as it would wait behind the session: an id goes to
    // another holder, and one that no other holder has, or that each other one was asked for, waits for the end of the
    // session, then goes to its relay. So no id fails while a holder of it was never asked. Source of truth:
    // docs/spec/collect.md#nip77 (the order of the holders). Hostile: B announced id 1 and does not serve it. Race: the
    // session starts while ids wait in the queue of its relay.
    #[test]
    fn a_relay_in_a_session_gets_no_request() {
        let actors = actors(&[A, B]);
        let mut fetch = Fetch::default();
        // The first request of A takes its place; ids 1 and 2 wait in its queue.
        fetch.add(S3, A, &[wanted(9, &[A], 0)]);
        let first = only(&step_beside(&mut fetch, &actors, &[]).requests).clone();
        fetch.add(S1, A, &[wanted(1, &[A, B], 0), wanted(2, &[A], 0)]);
        assert_eq!(step_beside(&mut fetch, &actors, &[]).requests, []);
        fetch.report(first.no, &[], &[], End::Interrupted);
        let step = step_beside(&mut fetch, &actors, &[A]);
        let b = only(&step.requests).clone();
        assert_eq!((b.relay, &b.ids[..]), (B, &[id(1)][..]));
        assert_eq!(
            fetch.report(b.no, &b.ids, &[], End::Interrupted),
            [(id(1), 1)]
        );
        let step = step_beside(&mut fetch, &actors, &[A]);
        assert_eq!((step.requests, step.failed), (vec![], vec![]));
        let a = only(&step_beside(&mut fetch, &actors, &[]).requests).clone();
        assert_eq!((a.relay, &a.ids[..]), (A, &[id(1), id(2)][..]));
    }

    // Property: an id that its own relay did not serve waits for the first of its other holders to come back, not for the
    // one that it was queued for: of A and C, both in a session, C comes back first and is asked. An id that C does not
    // have stays in the queue of A. Source of truth: docs/spec/collect.md#slow-request. Hostile: B announced both ids and
    // serves none. Race: C comes back while the ids wait for A.
    #[test]
    fn an_id_goes_to_the_first_holder_that_is_back() {
        let actors = actors(&[A, B, C]);
        let mut fetch = Fetch::default();
        fetch.add(S1, B, &[wanted(1, &[A, B, C], 0), wanted(2, &[A, B], 0)]);
        let b = only(&step_beside(&mut fetch, &actors, &[A, C]).requests).clone();
        fetch.report(b.no, &b.ids, &[], End::Interrupted);
        let step = step_beside(&mut fetch, &actors, &[A, C]);
        assert_eq!(step, super::Step::default());
        assert!(!fetch.look_again(), "no relay is back");
        assert_eq!(step_beside(&mut fetch, &actors, &[A]).requests, []);
        assert!(fetch.look_again());
        let c = only(&step_beside(&mut fetch, &actors, &[A]).requests).clone();
        assert_eq!((c.relay, &c.ids[..]), (C, &[id(1)][..]));
        assert!(!fetch.look_again());
        fetch.report(c.no, &[], &[], End::Interrupted);
        let a = only(&step_beside(&mut fetch, &actors, &[]).requests).clone();
        assert_eq!((a.relay, &a.ids[..]), (A, &[id(2)][..]));
    }

    // Property: an id that only the session of the late relay waits for is not asked again of a holder that did not
    // serve it: it waits for its own relay, whose late request the session waits for too, and has its three attempts
    // only once that relay was asked. Source of truth: docs/spec/collect.md#slow-request (no session covers its window
    // with an id that its relay was never asked for). Hostile: B announced the id and does not serve it.
    #[test]
    fn an_id_waits_for_the_late_relay_of_its_only_session() {
        let actors = actors(&[A, B]);
        let mut fetch = Fetch::default();
        fetch.add(S1, A, &[wanted(1, &[A], 0)]);
        let late = only(&step_of(&mut fetch, &none(), &actors, 16).requests).clone();
        fetch.late(late.no, &HashSet::new());
        fetch.add(S1, A, &[wanted(2, &[A, B], 0)]);
        let b = only(&step_of(&mut fetch, &none(), &actors, 16).requests).clone();
        assert_eq!((b.relay, &b.ids[..]), (B, &[id(2)][..]));
        fetch.report(b.no, &b.ids, &[], End::Interrupted);
        assert_eq!(step_of(&mut fetch, &none(), &actors, 16).requests, []);
        fetch.report(late.no, &[], &[], End::Interrupted);
        let a = only(&step_of(&mut fetch, &none(), &actors, 16).requests).clone();
        assert_eq!((a.relay, &a.ids[..]), (A, &[id(2)][..]));
    }

    // Property: an id that sessions of several relays want goes to the one of them with the fewest ids in its queue, so
    // a relay with a long queue does not hold the ids that another one has too; and an id that waits in a long queue is
    // free for the sweep, one of a short queue or of an open request is not. Source of truth:
    // docs/spec/collect.md#sweep and #nip77, the order of the holders. B has served more bytes than A, which alone
    // would choose A.
    #[test]
    fn a_shared_id_goes_to_the_shorter_queue() {
        let mut fetch = Fetch::default();
        let backlog: Vec<Wanted> = (0..BACKLOG).map(|n| wanted(n, &[A], 0)).collect();
        fetch.add(S1, A, &backlog);
        fetch.add(S1, A, &[wanted(BACKLOG, &[A, B], 0)]);
        let served = BTreeMap::from([(B, 1_000_000)]);
        let actors = actors(&[A, B]);
        let a = only(&step_of(&mut fetch, &served, &actors, 16).requests).clone();
        assert_eq!(a.relay, A);
        assert!(!fetch.free(&a.ids[0], 2_000), "it is asked now");
        assert!(fetch.free(&id(BACKLOG), 2_000));
        assert!(!fetch.free(&id(BACKLOG), usize::try_from(BACKLOG).unwrap()));
        assert!(fetch.free(&id(BACKLOG + 1), 2_000), "nobody holds it");
        fetch.add(S2, B, &[wanted(BACKLOG, &[A, B], 0)]);
        let b = only(&step_of(&mut fetch, &served, &actors, 16).requests).clone();
        assert_eq!((b.relay, b.session, b.ids), (B, S2, vec![id(BACKLOG)]));
    }

    // Property: `give_back` takes the ids that no open request carries out of the session, for each other session they
    // stay, and the request that is out ends as ever. Source of truth: docs/spec/collect.md#sweep-turns, "The end of a
    // turn"; the numbers of this test.
    #[test]
    fn a_turn_gives_its_rows_back() {
        let mut fetch = Fetch::default();
        let ids: Vec<Wanted> = (0..1_200).map(|n| wanted(n, &[A, B], 0)).collect();
        fetch.add(S1, A, &ids);
        let actors = actors(&[A, B]);
        let r = only(&step_of(&mut fetch, &none(), &actors, 16).requests).clone();
        assert_eq!(r.ids.len(), IDS_PER_REQUEST);
        fetch.add(S2, A, &[wanted(1_199, &[A, B], 0)]);
        fetch.give_back(S1);
        assert_eq!((fetch.open(S1), fetch.open(S2)), (IDS_PER_REQUEST, 1));
        assert!(fetch.holds(&id(1_199)) && !fetch.holds(&id(1_198)));
        fetch.report(r.no, &[], &[], End::Interrupted);
        let step = step_of(&mut fetch, &none(), &actors, 16);
        assert_eq!(step.ended, [(S1, End::Done)]);
        assert_eq!(only(&step.requests).ids, [id(1_199)]);
        fetch.give_back(S3);
        assert_eq!(fetch.open(S2), 1);
    }
}
