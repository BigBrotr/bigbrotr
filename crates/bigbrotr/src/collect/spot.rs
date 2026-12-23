//! The ids of the spot checks (docs/spec/collect.md#spot-checks): collect chooses them and the actor asks them by id,
//! so collect sends no `REQ` of its own. The admission stage holds the claims of each NIP-77 session (`Claims`): its
//! need ids whose body is known, which are its `neg` sightings until its samples pass (with those of the bodies that
//! come on other relays meanwhile), and a random sample of its have ids. `history::Checker` adds what the record says:
//! the missing known ids of a walk's stretch (`missing_known`) and, for both, the ids held elsewhere, and gives the
//! actor the ids. No id of a kind of the restricted set is in a sample (docs/spec/collect.md#restricted). The actor
//! says what came of each id (`Report::Checked`), and with the claim of each id (`Sampled`) that says how each check
//! went and gives its `samples` rows, which wait in the stage for the final row of the session.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;

use bigbrotr_core::session::Status;
use bigbrotr_core::{EventId, Kind, RelayId, SessionId, Window};
use bigbrotr_net::actor::{CheckedId, IdOutcome, Samples};
use bigbrotr_store::coverage::Held;
use bigbrotr_store::dedupe::KnownId;
use bigbrotr_store::writer::{Claim, SampleOutcome, SampleRow};

use super::scheduler::samples::{self, Known, Reservoir};
use crate::metrics::{SpotKind, SpotResult};

/// A check asks no id whose `created_at` is later than this before the start of its session: such an event can have
/// reached the relay after its answer (docs/spec/collect.md#spot-checks, "Only settled ids").
const SETTLED_S: u64 = 3_600;

/// What the stage holds of the claims of one NIP-77 session, from its need and have lists to its end.
#[derive(Debug)]
pub(super) struct Claims {
    /// The need ids whose body is stored or in an open epoch: the `neg` sightings of the session, held until its
    /// samples pass (docs/spec/collect.md#nip77, "Announced is not served").
    announced: Arc<Vec<KnownId>>,
    /// The bodies that came on other relays for ids that the session wanted, while it waited for its end: their rows
    /// go with the end, after the sightings that it gives.
    arrived: Arc<Vec<KnownId>>,
    /// A random sample of the have ids: a have list can name every id of a local set, so only the sample is held.
    have: Reservoir,
    seed: u64,
    /// The actor got the ids of its samples (`answered`). With `provenance = "off"` it asks none, and the session has
    /// no `neg` sighting; at the stop of the runner nobody answers, and an `ok` end proves nothing.
    asked: bool,
    verdict: Option<Verdict>,
}

/// The end of a NIP-77 session as its claims take it (docs/spec/collect.md#spot-checks, "What a failed check does").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    /// `ok` after its samples passed: every held `neg` sighting goes.
    Passed,
    /// `inconsistent` or `violation`: the session's own claims, its held need ids and its `wanted` rows, are void.
    Failed,
    /// Any other end, or `ok` with no samples asked (provenance `off`, an empty window): no sample proved the held need
    /// ids, so they are dropped. A `wanted` row stays a claim of the relay, which a body that comes later turns into a
    /// `neg` sighting (docs/spec/collect.md#nip77, "When a body arrives"), so a body that came while it waited does too.
    Unproved,
}

/// What the end of a NIP-77 session hands on: the `neg` sightings of its need ids, and the bodies of its wanted ids
/// that came while it waited, whose rows now go (`Stage::verdict`).
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Ended {
    pub(super) sightings: Vec<KnownId>,
    pub(super) arrived: Vec<KnownId>,
}

impl Claims {
    /// `seed`: one that the relay cannot guess.
    pub(super) fn new(seed: u64) -> Claims {
        Claims {
            announced: Arc::default(),
            arrived: Arc::default(),
            have: Reservoir::new(seed),
            seed,
            asked: false,
            verdict: None,
        }
    }

    pub(super) fn answered(&mut self) {
        self.asked = true;
    }

    pub(super) fn need(&mut self, known: KnownId) {
        Arc::make_mut(&mut self.announced).push(known);
    }

    /// The ids that it holds, but for the sample.
    pub(super) fn len(&self) -> usize {
        self.announced.len() + self.arrived.len()
    }

    /// The actor has not reported the end.
    pub(super) fn waits(&self) -> bool {
        self.verdict.is_none()
    }

    /// The body of an id that this session wanted came on another relay while the session waits for its end
    /// (docs/spec/collect.md#nip77, "When a body arrives"): its sighting and the delete of its row wait for the end
    /// too. It is a need id whose body is known now, so the need sample can take it.
    pub(super) fn hold(&mut self, known: KnownId) {
        Arc::make_mut(&mut self.arrived).push(known);
    }

    /// A have id that the map knows. One that it does not know may be of a kind that no check asks, so it is never
    /// sampled. The actor names each have id of a session once.
    pub(super) fn have(&mut self, known: KnownId) {
        if samples::checked(known.kind()) {
            self.have.offer(of_map(&known));
        }
    }

    /// Two of the three samples of `Report::Samples`: at most 20 need ids whose body is known and 20 have ids, at
    /// random. The ids that the relay announced go with them: none of these is held elsewhere only.
    pub(super) fn samples(&mut self) -> (Sampled, Named) {
        let known: Vec<Known> = self
            .announced
            .iter()
            .chain(self.arrived.iter())
            .map(of_map)
            .collect();
        let have = std::mem::replace(&mut self.have, Reservoir::new(self.seed));
        let sampled = Sampled(vec![
            (SpotKind::Need, samples::random(&known, self.seed)),
            (SpotKind::Have, have.ids()),
        ]);
        let named = Named::Announced([Arc::clone(&self.announced), Arc::clone(&self.arrived)]);
        (sampled, named)
    }

    /// The end that the actor reported with `status`, once: a second end, the final row of the session, gives
    /// nothing. `ok` comes only when every sample passed. The arrivals of a failed session are its caller's to sort:
    /// the rows that it alone wanted are void, those that another session of the relay wanted too are not
    /// (`Stage::verdict`).
    pub(super) fn verdict(&mut self, status: Status) -> Option<(Verdict, Ended)> {
        if self.verdict.is_some() {
            return None;
        }
        let verdict = match status {
            Status::Ok if self.asked => Verdict::Passed,
            Status::Inconsistent | Status::Violation => Verdict::Failed,
            _ => Verdict::Unproved,
        };
        self.verdict = Some(verdict);
        self.have = Reservoir::new(self.seed);
        let announced = Arc::unwrap_or_clone(std::mem::take(&mut self.announced));
        let arrived = Arc::unwrap_or_clone(std::mem::take(&mut self.arrived));
        let sightings = if verdict == Verdict::Passed {
            announced
        } else {
            Vec::new()
        };
        Some((verdict, Ended { sightings, arrived }))
    }
}

fn of_map(k: &KnownId) -> Known {
    Known {
        id: k.id(),
        kind: k.kind(),
        created_at: k.created_at(),
    }
}

/// The ids that a relay gave or announced in a session, which no sample of the ids held elsewhere may ask. The record
/// can still say that only other relays gave them: a sighting of the relay waits for its epoch or, by NIP-77, for the
/// end of the session. By NIP-77 an id that the relay has and did not announce is in its local set, so in the record.
#[derive(Debug)]
pub(super) enum Named {
    /// The ids that a walk returned in the stretch, as `hash` gives them, with their `created_at`. The key of the hash
    /// is of this process, so no relay can choose an id that hides another one.
    Returned {
        ids: HashMap<u64, u64>,
        hash: RandomState,
    },
    /// The need ids of a NIP-77 session whose body is known, before and after it asked.
    Announced([Arc<Vec<KnownId>>; 2]),
}

impl Named {
    /// The ids that a walk returned, with their `created_at`, under a hasher of their own.
    #[cfg(test)]
    pub(super) fn walked(ids: impl IntoIterator<Item = (EventId, u64)>) -> Named {
        let hash = RandomState::new();
        let ids = ids.into_iter();
        Named::Returned {
            ids: ids.map(|(id, at)| (hash.hash_one(id), at)).collect(),
            hash,
        }
    }

    /// How many of them lie in `window`.
    pub(super) fn within(&self, window: Window) -> usize {
        let inside = |at: u64| window.contains(at);
        match self {
            Named::Returned { ids, .. } => ids.values().filter(|at| inside(**at)).count(),
            Named::Announced(lists) => lists
                .iter()
                .flat_map(|l| l.iter())
                .filter(|k| inside(k.created_at()))
                .count(),
        }
    }

    /// A walk returned `id`.
    fn returned(&self, id: &EventId) -> bool {
        match self {
            Named::Returned { ids, hash } => ids.contains_key(&hash.hash_one(id)),
            Named::Announced(_) => false,
        }
    }

    /// Takes them out of `held`.
    fn leave_out(&self, held: &mut Vec<Held>) {
        match self {
            Named::Returned { .. } => held.retain(|h| !self.returned(&h.id)),
            Named::Announced(lists) => {
                // `held` is the short side: a session can announce 1,000,000 ids.
                let asked: HashSet<EventId> = held.iter().map(|h| h.id).collect();
                let named: HashSet<EventId> = lists
                    .iter()
                    .flat_map(|l| l.iter())
                    .map(KnownId::id)
                    .filter(|id| asked.contains(id))
                    .collect();
                held.retain(|h| !named.contains(&h.id));
            }
        }
    }
}

/// What a session claims at a check: a stretch of a walk, or the window of a NIP-77 session, as the stage saw it.
#[derive(Debug)]
pub(super) struct Stretch {
    pub(super) window: Window,
    /// The start of the session, in Unix seconds.
    pub(super) started: u64,
    /// The seconds that the walk could not read whole: it claims nothing there (docs/spec/collect.md#req-walk).
    pub(super) saturated: Vec<u64>,
    /// The kinds that the session asked; `None` for every kind.
    pub(super) kinds: Option<Vec<u16>>,
    /// The kinds that collect skips, as runs: the session claims nothing about them, and a copy of one that the relay
    /// sent is not in `named`.
    pub(super) skipped: Vec<(u16, u16)>,
    pub(super) named: Named,
}

impl Stretch {
    /// The part of the window whose ids a check can ask (`SETTLED_S`).
    pub(super) fn settled(&self) -> Window {
        let top = self.started.saturating_sub(SETTLED_S).saturating_add(1);
        Window {
            t_from: self.window.t_from,
            t_to: self.window.t_to.min(top).max(self.window.t_from),
        }
    }

    /// The last instant, in Unix ms, at which the relay can have given an id first that a walk misses: the start of the
    /// session. An old event can reach the relay after the page of its second too.
    pub(super) fn given_by(&self) -> i64 {
        i64::try_from(self.started.saturating_mul(1_000)).unwrap_or(i64::MAX)
    }

    /// The ids of `known`, the ids that the relay gave this installation with their `created_at`, that a walk claims to
    /// have read and did not return, but for their kind.
    pub(super) fn missing<'a>(
        &'a self,
        known: &'a [(u64, EventId)],
    ) -> impl Iterator<Item = &'a (u64, EventId)> {
        known
            .iter()
            .filter(|(at, id)| self.read(*at) && !self.named.returned(id))
    }

    /// The session claims to have read the second `at`.
    fn read(&self, at: u64) -> bool {
        self.settled().contains(at) && !self.saturated.contains(&at)
    }

    /// The session claims to have read every event of `kind` at the second `at`.
    fn claims(&self, at: u64, kind: Kind) -> bool {
        self.read(at)
            && self.kinds.as_ref().is_none_or(|k| k.contains(&kind.0))
            && !self
                .skipped
                .iter()
                .any(|&(first, last)| (first..=last).contains(&kind.0))
    }

    /// Leaves in `held`, ids that the archive has from other relays only, those that the claims of the session say the
    /// relay does not have (docs/spec/collect.md#spot-checks, "absence of ids held elsewhere").
    pub(super) fn absent(&self, held: &mut Vec<Held>) {
        held.retain(|h| self.claims(h.created_at, h.kind));
        self.named.leave_out(held);
    }
}

/// How many missing known ids the stretch of a walk has, and the sample of them (docs/spec/collect.md#spot-checks), of
/// `missing`, the ids of `Stretch::missing` with their kinds. One of a kind that no check asks (`samples::checked`) is in
/// neither: its absence says nothing, and the count is of the ids that the sample is drawn from.
pub(super) fn missing_known(
    mut missing: Vec<Known>,
    stretch: &Stretch,
    seed: u64,
) -> (u64, Vec<Known>) {
    missing.retain(|k| samples::checked(k.kind) && stretch.claims(k.created_at, k.kind));
    let count = u64::try_from(missing.len()).unwrap_or(u64::MAX);
    (count, samples::random(&missing, seed))
}

/// The ids that one check asks, by their claim.
#[derive(Debug)]
pub(super) struct Sampled(pub(super) Vec<(SpotKind, Vec<Known>)>);

impl Sampled {
    /// The ids of the claim `kind`.
    pub(super) fn ids(&self, kind: SpotKind) -> Vec<EventId> {
        let of = self.0.iter().filter(|(k, _)| *k == kind);
        of.flat_map(|(_, ids)| ids.iter().map(|k| k.id)).collect()
    }

    /// The samples of a NIP-77 session, as its actor takes them.
    pub(super) fn samples(&self) -> Samples {
        Samples {
            need: self.ids(SpotKind::Need),
            have: self.ids(SpotKind::Have),
            elsewhere: self.ids(SpotKind::Elsewhere),
        }
    }

    /// How each claim did (docs/spec/collect.md#spot-checks), from what `came` of the ids whose request went out: a
    /// need sample fails with one id not served, every other sample with one served; else one id that is not checkable
    /// leaves the claim untested. A claim with no id in `came` is no check.
    pub(super) fn results(&self, came: &[CheckedId]) -> Vec<(SpotKind, SpotResult)> {
        self.0
            .iter()
            .filter_map(|(kind, ids)| {
                let any = |outcome| {
                    let mut of = came.iter().filter(|c| c.outcome == outcome);
                    of.any(|c| ids.iter().any(|k| k.id == c.id))
                };
                let (against, with) = match kind {
                    SpotKind::Need => (IdOutcome::NotServed, IdOutcome::Served),
                    _ => (IdOutcome::Served, IdOutcome::NotServed),
                };
                let result = if any(against) {
                    SpotResult::Failed
                } else if any(IdOutcome::NotCheckable) {
                    SpotResult::NotCheckable
                } else if any(with) {
                    SpotResult::Passed
                } else {
                    return None;
                };
                Some((*kind, result))
            })
            .collect()
    }

    /// The `samples` rows of the check in `session` of `relay` (docs/spec/data.md#samples): one for each id in `came`,
    /// so none for an id whose request did not go out.
    pub(super) fn rows(
        &self,
        relay: RelayId,
        session: SessionId,
        came: &[CheckedId],
    ) -> Vec<SampleRow> {
        let mut rows = Vec::with_capacity(came.len());
        for (kind, ids) in &self.0 {
            let claim = match kind {
                SpotKind::Need => Claim::Announced,
                SpotKind::Have | SpotKind::Walk => Claim::Known,
                SpotKind::Elsewhere => Claim::Elsewhere,
                // The probe is no session.
                SpotKind::Probe => continue,
            };
            for k in ids {
                let Some(c) = came.iter().find(|c| c.id == k.id) else {
                    continue;
                };
                rows.push(SampleRow {
                    relay,
                    session,
                    id: k.id,
                    created_at: k.created_at,
                    kind: k.kind,
                    claim,
                    outcome: match c.outcome {
                        IdOutcome::Served => SampleOutcome::Served,
                        IdOutcome::NotServed => SampleOutcome::NotServed,
                        IdOutcome::NotCheckable => SampleOutcome::NotCheckable,
                    },
                    asked_at_ms: c.asked_ms,
                });
            }
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use bigbrotr_core::permit::{Pool, PoolKind};
    use bigbrotr_core::session::Status;
    use bigbrotr_core::verify::admit;
    use bigbrotr_core::{
        Event, EventId, Kind, KindPolicy, Level, Method, Received, RelayId, SessionId, Window,
    };
    use bigbrotr_replay::fixtures;
    use bigbrotr_store::coverage::Held;
    use bigbrotr_store::dedupe::{Hold, KnownId, Map};

    use super::{
        Arc, CheckedId, Claims, Ended, IdOutcome, Known, Named, Sampled, Stretch, Verdict,
    };
    use crate::metrics::{SpotKind, SpotResult};

    fn id(n: u32) -> EventId {
        let mut b = [0; 32];
        b[..4].copy_from_slice(&n.to_be_bytes());
        EventId(b)
    }

    fn ids(known: &[Known]) -> Vec<EventId> {
        known.iter().map(|k| k.id).collect()
    }

    /// The start of a session more than 1 h after every second of these tests.
    const LATER: u64 = 1_000_000;

    /// A walk returned the ids `ns`, each with its number as its second.
    fn returned(ns: &[u32]) -> Named {
        Named::walked(ns.iter().map(|n| (id(*n), u64::from(*n))))
    }

    // Property: the missing known ids of a stretch are the known ids in it, outside its saturated seconds, of an asked
    // kind outside the restricted set and the skipped kinds and of a known kind, created at least 1 h before the
    // session started, that the walk did not return: the count is of all of them, the sample all of them when there are
    // 20 or fewer, else 20 of them.
    // Source of truth: docs/spec/collect.md#spot-checks (the row "REQ walk", "at most 20, random; all if fewer", "Only
    // settled ids", "the count of all missing known ids of its stretches, of which the check samples at most 20"),
    // #req-walk (a saturated second claims nothing), #restricted (rule 1); the cases written out here.
    #[test]
    fn missing_known_case_table() {
        let w = Window {
            t_from: 100,
            t_to: 200,
        };
        // Id n at second n, of kind 1, but 30023, 4 and 1059 for ids 149 to 151, and no kind in the record for 152.
        let known: Vec<(u64, EventId)> = (90..210).map(|n| (u64::from(n), id(n))).collect();
        let missing_known = |stretch: &Stretch| {
            let missing = stretch.missing(&known).filter(|(at, _)| *at != 152);
            let missing = missing.map(|&(created_at, id)| Known {
                id,
                kind: Kind(match created_at {
                    149 => 30_023,
                    150 => 4,
                    151 => 1059,
                    _ => 1,
                }),
                created_at,
            });
            super::missing_known(missing.collect(), stretch, 3)
        };
        let stretch = Stretch {
            window: Window {
                t_from: 140,
                t_to: 160,
            },
            started: 157 + 3_600,
            saturated: vec![141, 155],
            kinds: None,
            skipped: Vec::new(),
            named: returned(&[142, 143, 199]),
        };
        let (count, sample) = missing_known(&stretch);
        let mut got = ids(&sample);
        got.sort();
        let want: Vec<EventId> = [140, 144, 145, 146, 147, 148, 153, 154, 156, 157]
            .map(id)
            .to_vec();
        assert_eq!((count, got), (10, want));

        let whole = |kinds| Stretch {
            window: w,
            started: LATER,
            saturated: Vec::new(),
            kinds,
            skipped: Vec::new(),
            named: returned(&[]),
        };
        let none = (0, Vec::new());
        assert_eq!(missing_known(&whole(Some(vec![7]))), none);
        let (count, sample) = missing_known(&whole(Some(vec![1, 4])));
        let mut got = ids(&sample);
        // 100 ids, less those of kinds 30023, 4 and 1059 and the one of no known kind.
        assert_eq!((count, got.len()), (96, 20));
        got.retain(|i| *i == id(150));
        assert!(
            got.is_empty(),
            "a kind 4 id asked by name is still restricted"
        );
        let mut whole = whole(None);
        whole.skipped = vec![(1, 3)];
        assert_eq!(
            missing_known(&whole),
            none,
            "a skipped kind, though the walk asked every kind"
        );
        whole.skipped = vec![(0, 0), (2, 9)];
        let (count, got) = missing_known(&whole);
        let set: HashSet<EventId> = ids(&got).into_iter().collect();
        assert_eq!((count, got.len(), set.len()), (96, 20, 20));
        assert!(set.iter().all(|i| {
            let n = u32::from_be_bytes(i.0[..4].try_into().unwrap());
            (100..200).contains(&n) && !(149..=152).contains(&n)
        }));
    }

    /// The `KnownId` of each event, as the map gives it once a copy of it entered.
    fn known(events: &[Event]) -> Vec<KnownId> {
        let pool = Pool::new(1 << 20, 1 << 20, 1 << 20);
        let mut map = Map::new();
        events
            .iter()
            .map(|e| {
                let r = Received {
                    relay: RelayId(1),
                    session: SessionId(1),
                    method: Method::Live,
                    raw: e.to_json().into(),
                    recv_ms: 0,
                    permit: pool.try_take(PoolKind::Live, 1).unwrap(),
                };
                let copy = admit(&r, &KindPolicy::all(Level::Full), 512 << 10, |_| None).unwrap();
                map.enter(&copy, 1, Hold::Arrival);
                map.known_id(&e.id).unwrap()
            })
            .collect()
    }

    // Property: of the ids that other relays gave, a session claims the absence of those in its window, of a kind it
    // asked and does not skip, outside its saturated seconds, created at least 1 h before it started, and named by it
    // nowhere: not returned by its walk, and not announced, before or after it asked, by its NIP-77 relay. A window
    // whose settled part is empty claims nothing, also one whose session started in the first hour of 1970. Source of
    // truth: docs/spec/collect.md#spot-checks (the rows "absence of ids held elsewhere" and the rule "Only settled
    // ids"); the cases written out here.
    #[test]
    fn absent_case_table() {
        let events: Vec<Event> = (100_u64..)
            .zip([1_u16; 6])
            .map(|(at, k)| {
                fixtures::signed(
                    &fixtures::keys()[0],
                    at,
                    Kind(k),
                    Vec::new(),
                    format!("{at}"),
                )
            })
            .collect();
        let of_event = known(&events);
        let held = |id, created_at, kind| Held {
            id,
            kind: Kind(kind),
            created_at,
            copies: 1,
        };
        let pool = || -> Vec<Held> {
            let own = events.iter().map(|e| held(e.id, e.created_at, 1));
            own.chain([
                held(id(99), 99, 1),
                held(id(7), 104, 7),
                held(id(106), 106, 1),
            ])
            .collect()
        };
        let at = |named, started, saturated: &[u64], kinds: Option<Vec<u16>>| {
            let stretch = Stretch {
                window: Window {
                    t_from: 100,
                    t_to: 106,
                },
                started,
                saturated: saturated.to_vec(),
                kinds,
                skipped: vec![(2, 6), (8, 9)],
                named,
            };
            let mut got = pool();
            stretch.absent(&mut got);
            let mut got: Vec<(u64, u16)> = got.iter().map(|h| (h.created_at, h.kind.0)).collect();
            got.sort_unstable();
            got
        };
        let walk =
            |ns: &[usize]| Named::walked(ns.iter().map(|n| (events[*n].id, events[*n].created_at)));
        let neg = |need: &[usize], arrived: &[usize]| {
            let list = |ns: &[usize]| Arc::new(ns.iter().map(|n| of_event[*n]).collect());
            Named::Announced([list(need), list(arrived)])
        };
        let all = [
            (100, 1),
            (101, 1),
            (102, 1),
            (103, 1),
            (104, 1),
            (104, 7),
            (105, 1),
        ];
        let but = |out: &[(u64, u16)]| {
            let mut v = all.to_vec();
            v.retain(|x| !out.contains(x));
            v
        };
        assert_eq!(at(walk(&[]), LATER, &[], None), all, "the window alone");
        assert_eq!(
            at(neg(&[], &[]), LATER, &[], None),
            all,
            "nothing announced"
        );
        assert_eq!(
            at(walk(&[1, 3]), LATER, &[], None),
            but(&[(101, 1), (103, 1)])
        );
        assert_eq!(
            at(neg(&[1], &[3]), LATER, &[], None),
            but(&[(101, 1), (103, 1)])
        );
        assert_eq!(
            at(walk(&[]), LATER, &[102], None),
            but(&[(102, 1)]),
            "saturated"
        );
        assert_eq!(
            at(walk(&[]), LATER, &[], Some(vec![7])),
            [(104, 7)],
            "kinds"
        );
        let mut got = pool();
        let skips = Stretch {
            window: Window {
                t_from: 100,
                t_to: 106,
            },
            started: LATER,
            saturated: Vec::new(),
            kinds: None,
            skipped: vec![(7, 7)],
            named: walk(&[]),
        };
        skips.absent(&mut got);
        assert_eq!(got.len(), 6);
        assert!(got.iter().all(|h| h.kind == Kind(1)), "a skipped kind");
        let settled = at(walk(&[]), 102 + 3_600, &[], None);
        assert_eq!(
            settled,
            [(100, 1), (101, 1), (102, 1)],
            "1 h, to the second"
        );
        assert!(
            at(walk(&[]), 99 + 3_600, &[], None).is_empty(),
            "nothing settled"
        );
        assert!(at(walk(&[]), 0, &[], None).is_empty(), "no start time");
    }

    // Property: what each claim of a check counts, from what came of its ids. The need sample passes only when every id
    // came and fails with one that was asked to the end and did not; a have, walk or elsewhere sample fails with one
    // that came and passes when the relay answered for all without one; an id that is not checkable leaves its claim
    // `not_checkable` unless another id fails it. A sample with no id, or whose request never went out, counts nothing.
    // Hostile: a relay that serves one id of 3 and closes, one that refuses the request. Source of truth:
    // docs/spec/collect.md#spot-checks (the table of the claims, "Not checkable", the table of what each check writes);
    // the cases written out here.
    #[test]
    fn results_case_table() {
        use SpotKind::{Elsewhere, Have, Need, Walk};
        use SpotResult::{Failed, NotCheckable, Passed};
        // The ids 1 to 3 are the need sample, 11 to 13 the have one, 21 to 23 the walk's, 31 to 33 those held
        // elsewhere.
        let of = |ns: &[u32]| {
            let known = |n: &u32| Known {
                id: id(*n),
                kind: Kind(1),
                created_at: u64::from(*n),
            };
            ns.iter().map(known).collect::<Vec<_>>()
        };
        let all = Sampled(vec![
            (Need, of(&[1, 2, 3])),
            (Have, of(&[11, 12, 13])),
            (Walk, of(&[21, 22, 23])),
            (Elsewhere, of(&[31, 32, 33])),
            (SpotKind::Probe, Vec::new()),
        ]);
        type Case<'a> = (&'a str, [&'a [u32]; 3], &'a [(SpotKind, SpotResult)]);
        let cases: &[Case<'_>] = &[
            (
                "need served",
                [&[1, 2, 3], &[11, 12, 13, 31, 32, 33], &[]],
                &[(Need, Passed), (Have, Passed), (Elsewhere, Passed)],
            ),
            (
                "one need id not served, one not checkable",
                [&[1], &[2], &[3]],
                &[(Need, Failed)],
            ),
            (
                "a cut need sample",
                [&[1], &[], &[2, 3]],
                &[(Need, NotCheckable)],
            ),
            (
                "one have id served",
                [&[1, 2, 3, 12], &[11, 13, 31, 32, 33], &[]],
                &[(Need, Passed), (Have, Failed), (Elsewhere, Passed)],
            ),
            (
                "one id served, then a close",
                [&[22], &[], &[21, 23, 31, 32, 33]],
                &[(Walk, Failed), (Elsewhere, NotCheckable)],
            ),
            (
                "walk answered",
                [&[33], &[21, 22, 23, 31, 32], &[]],
                &[(Walk, Passed), (Elsewhere, Failed)],
            ),
            (
                "request refused",
                [&[], &[], &[11, 12, 13, 31, 32, 33]],
                &[(Have, NotCheckable), (Elsewhere, NotCheckable)],
            ),
            ("not sent", [&[], &[], &[]], &[]),
        ];
        for (name, lists, want) in cases {
            let outcomes = [
                IdOutcome::Served,
                IdOutcome::NotServed,
                IdOutcome::NotCheckable,
            ];
            let came: Vec<CheckedId> = (lists.iter().zip(outcomes))
                .flat_map(|(ns, outcome)| ns.iter().map(move |n| (*n, outcome)))
                .map(|(n, outcome)| CheckedId {
                    id: id(n),
                    outcome,
                    asked_ms: i64::from(n),
                })
                .collect();
            assert_eq!(all.results(&came), *want, "{name}");
        }
    }

    // Property: the need sample is taken from the held need ids and the held arrivals, the have sample from the have
    // ids, both without an id of a restricted kind, the have sample also without one of a kind with versions. The end
    // decides once:
    // `ok` after the actor got its samples gives every held need id its `neg` sighting; `inconsistent` and `violation`
    // fail and give none; any other end, and `ok` with no samples asked, proves nothing and gives none. On every end
    // the held arrivals are handed on, so their rows can go (race: a body before the end; the end decides what it
    // gives). Source of truth: docs/spec/collect.md#nip77 ("Announced is not served", "When a body arrives"),
    // #spot-checks (the NIP-77 rows, "What a failed check does"), #restricted (rule 1); the kinds of the events made
    // here.
    #[test]
    fn claims_sample_and_verdict() {
        let keys = fixtures::keys();
        let events: Vec<Event> = (1_000_u64..)
            .zip([1_u16, 4, 1059, 78, 30078, 7, 0, 10002, 30023])
            .map(|(at, k)| fixtures::signed(&keys[0], at, Kind(k), Vec::new(), format!("{at}")))
            .collect();
        let held = known(&events);
        let kept: Vec<EventId> = vec![events[0].id, events[5].id];
        for status in Status::ALL {
            let mut c = Claims::new(9);
            for k in &held[..5] {
                c.need(*k);
            }
            for k in &held {
                c.have(*k);
            }
            assert!(c.waits());
            c.hold(held[5]);
            let (s, named) = c.samples();
            let Named::Announced([need, arrived]) = &named else {
                panic!("a NIP-77 session names what it announced");
            };
            assert_eq!(
                (need.as_slice(), arrived.as_slice()),
                (&held[..5], &held[5..6])
            );
            c.answered();
            for kind in [SpotKind::Need, SpotKind::Have] {
                let mut got = s.ids(kind);
                got.sort();
                let mut want = kept.clone();
                want.sort();
                assert_eq!(got, want, "{status:?}");
            }
            assert!(s.ids(SpotKind::Elsewhere).is_empty());
            let (verdict, ended) = c.verdict(status).unwrap();
            let want = match status {
                Status::Ok => Verdict::Passed,
                Status::Inconsistent | Status::Violation => Verdict::Failed,
                _ => Verdict::Unproved,
            };
            assert_eq!(verdict, want, "{status:?}");
            let sightings = if status == Status::Ok {
                held[..5].to_vec()
            } else {
                Vec::new()
            };
            assert_eq!(
                ended,
                Ended {
                    sightings,
                    arrived: vec![held[5]]
                },
                "{status:?}"
            );
            assert!(!c.waits());
            assert_eq!(c.verdict(Status::Ok), None, "once");
        }
        // Asked, and the runner stopped before anybody answered.
        let mut c = Claims::new(9);
        c.need(held[0]);
        let _ = c.samples();
        assert_eq!(c.verdict(Status::Ok).unwrap().0, Verdict::Unproved);
        // With provenance `off`: no samples, so an `ok` end proves nothing.
        let mut c = Claims::new(9);
        c.need(held[0]);
        c.hold(held[5]);
        let (verdict, ended) = c.verdict(Status::Ok).unwrap();
        assert_eq!(verdict, Verdict::Unproved);
        assert_eq!(
            ended,
            Ended {
                sightings: Vec::new(),
                arrived: vec![held[5]]
            }
        );
    }
}
