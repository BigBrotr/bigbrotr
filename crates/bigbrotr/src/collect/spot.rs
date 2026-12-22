//! The ids of the spot checks (docs/spec/collect.md#spot-checks): collect chooses them and the actor asks them by id,
//! so collect sends no `REQ` of its own. The admission stage holds the claims of each NIP-77 session (`Claims`): its
//! need ids whose body is known, which are its `neg` sightings until its samples pass (with those of the bodies that
//! come on other relays meanwhile), and a random sample of its have ids. `history::Checker` adds what the record says:
//! the missing known ids of a walk's stretch (`missing_known`) and, for both, the ids held elsewhere, and gives the
//! actor the ids. No id of a kind of the restricted set is in a sample (docs/spec/collect.md#restricted). The stage sees
//! which of them come (`Sampled`), and with the end of the session that says how each check went.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bigbrotr_core::session::Status;
use bigbrotr_core::{EventId, Kind, Window};
use bigbrotr_net::actor::Samples;
use bigbrotr_store::coverage::Held;
use bigbrotr_store::dedupe::KnownId;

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

    /// A have id with the kind of its body, `None` when the map does not know it: an unknown kind may be one of the
    /// restricted set, so such an id is never sampled. The actor names each have id of a session once.
    pub(super) fn have(&mut self, id: EventId, kind: Option<Kind>) {
        if kind.is_some_and(|k| !k.is_restricted()) {
            self.have.offer(id);
        }
    }

    /// Two of the three samples of `Report::Samples`: at most 20 need ids whose body is known and 20 have ids, at
    /// random. The ids that the relay announced go with them: none of these is held elsewhere only.
    pub(super) fn samples(&mut self) -> (Samples, Named) {
        let known: Vec<Known> = self
            .announced
            .iter()
            .chain(self.arrived.iter())
            .map(|k| Known {
                id: k.id(),
                kind: k.kind(),
            })
            .collect();
        let have = std::mem::replace(&mut self.have, Reservoir::new(self.seed));
        let samples = Samples {
            need: samples::random(&known, self.seed),
            have: have.ids(),
            elsewhere: Vec::new(),
        };
        let named = Named::Announced([Arc::clone(&self.announced), Arc::clone(&self.arrived)]);
        (samples, named)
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

/// The ids that a relay gave or announced in a session, which no sample of the ids held elsewhere may ask. The record
/// can still say that only other relays gave them: a sighting of the relay waits for its epoch or, by NIP-77, for the end
/// of the session. By NIP-77 an id that the relay has and did not announce is in its local set, so in the record.
#[derive(Debug)]
pub(super) enum Named {
    /// The ids that a walk returned in the stretch, with their `created_at`.
    Returned(HashMap<EventId, u64>),
    /// The need ids of a NIP-77 session whose body is known, before and after it asked.
    Announced([Arc<Vec<KnownId>>; 2]),
}

impl Named {
    /// How many of them lie in `window`.
    pub(super) fn within(&self, window: Window) -> usize {
        let inside = |at: u64| window.contains(at);
        match self {
            Named::Returned(ids) => ids.values().filter(|at| inside(**at)).count(),
            Named::Announced(lists) => lists
                .iter()
                .flat_map(|l| l.iter())
                .filter(|k| inside(k.created_at()))
                .count(),
        }
    }

    /// Takes them out of `held`.
    fn leave_out(&self, held: &mut Vec<Held>) {
        match self {
            Named::Returned(ids) => held.retain(|h| !ids.contains_key(&h.id)),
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

    /// The session claims to have read every event of `kind` at the second `at`.
    fn claims(&self, at: u64, kind: Kind) -> bool {
        self.settled().contains(at)
            && !self.saturated.contains(&at)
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

/// The sample of the missing known ids of the stretch of a walk (docs/spec/collect.md#spot-checks): the ids of
/// `known`, the ids that the relay gave this installation with their `created_at`, that the walk claims to have read
/// and did not return, and whose kind `kind_of` names.
pub(super) fn missing_known(
    known: &[(u64, EventId)],
    stretch: &Stretch,
    kind_of: impl Fn(&EventId) -> Option<Kind>,
    seed: u64,
) -> Vec<EventId> {
    let returned = |id: &EventId| match &stretch.named {
        Named::Returned(ids) => ids.contains_key(id),
        Named::Announced(_) => false,
    };
    let missing: Vec<Known> = known
        .iter()
        .filter(|(_, id)| !returned(id))
        .filter_map(|(at, id)| {
            let kind = kind_of(id)?;
            stretch.claims(*at, kind).then_some(Known { id: *id, kind })
        })
        .collect();
    samples::random(&missing, seed)
}

/// The ids that one check asks, by their claim, and those of them that came as a body that passed admission.
#[derive(Debug)]
pub(super) struct Sampled {
    /// The bottom of what the check proves.
    from: u64,
    asked: Vec<(SpotKind, Vec<EventId>)>,
    served: HashSet<EventId>,
}

impl Sampled {
    /// `asked`: the samples of the check of `window`; an empty one is no check.
    pub(super) fn new(window: Window, asked: Vec<(SpotKind, Vec<EventId>)>) -> Sampled {
        Sampled {
            from: window.t_from,
            asked: asked
                .into_iter()
                .filter(|(_, ids)| !ids.is_empty())
                .collect(),
            served: HashSet::new(),
        }
    }

    /// The session got a copy of `id`.
    pub(super) fn copy(&mut self, id: &EventId) {
        if self.asked.iter().any(|(_, ids)| ids.contains(id)) {
            self.served.insert(*id);
        }
    }

    /// How each claim did; `end`: the status and the written window of the session that ended after this check, `None`
    /// for a walk that went on. The actor reports no answer to a request, only the end, so: a check whose request did
    /// not go out (`refused`, `no_credit`) gives nothing, one with no end of its answer is not checkable, and one whose
    /// `CLOSED auth-required:` left nothing served reads `passed`, unless need ids beside it show it.
    pub(super) fn results(&self, end: Option<(Status, Window)>) -> Vec<(SpotKind, SpotResult)> {
        let status = end.map(|(status, _)| status);
        let neg = self
            .asked
            .iter()
            .any(|(kind, _)| matches!(kind, SpotKind::Need | SpotKind::Have));
        let answered = match end {
            None | Some((Status::Ok | Status::Inconsistent | Status::Saturated, _)) => true,
            Some((Status::Violation, _)) if neg => true,
            // The walk went on below the stretch, and ended there.
            Some((_, window)) => !window.is_empty() && window.t_from <= self.from,
        };
        let served = |ids: &[EventId]| ids.iter().filter(|id| self.served.contains(id)).count();
        // A need id that no answer served ends the session `violation`, unless the relay refused the request.
        let refused = status != Some(Status::Violation)
            && self
                .asked
                .iter()
                .any(|(kind, ids)| *kind == SpotKind::Need && served(ids) < ids.len());
        self.asked
            .iter()
            .filter_map(|(kind, ids)| {
                let result = match (kind, served(ids)) {
                    (SpotKind::Need, n) if n == ids.len() => SpotResult::Passed,
                    (SpotKind::Need, _) if status == Some(Status::Violation) => SpotResult::Failed,
                    (SpotKind::Need, _) => SpotResult::NotCheckable,
                    (_, n) if n > 0 => SpotResult::Failed,
                    _ if answered && !refused => SpotResult::Passed,
                    _ => SpotResult::NotCheckable,
                };
                let unsent = matches!(status, Some(Status::Refused | Status::Budget));
                (result != SpotResult::NotCheckable || !unsent).then_some((*kind, result))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use bigbrotr_core::permit::{Pool, PoolKind};
    use bigbrotr_core::session::Status;
    use bigbrotr_core::verify::admit;
    use bigbrotr_core::{
        Event, EventId, Kind, KindPolicy, Level, Method, Received, RelayId, SessionId, Window,
    };
    use bigbrotr_replay::fixtures;
    use bigbrotr_store::coverage::Held;
    use bigbrotr_store::dedupe::{Hold, KnownId, Map};

    use super::{Arc, Claims, Ended, Named, Sampled, Stretch, Verdict, missing_known};
    use crate::metrics::{SpotKind, SpotResult};

    fn id(n: u32) -> EventId {
        let mut b = [0; 32];
        b[..4].copy_from_slice(&n.to_be_bytes());
        EventId(b)
    }

    /// The start of a session more than 1 h after every second of these tests.
    const LATER: u64 = 1_000_000;

    /// A walk returned the ids `ns`, each with its number as its second.
    fn returned(ns: &[u32]) -> Named {
        Named::Returned(ns.iter().map(|n| (id(*n), u64::from(*n))).collect())
    }

    // Property: the missing known ids of a stretch are the known ids in it, outside its saturated seconds, of an asked
    // kind outside the restricted set and the skipped kinds and of a known kind, created at least 1 h before the session started, that the
    // walk did not return; all of them when there are 20 or fewer, else 20 of them.
    // Source of truth: docs/spec/collect.md#spot-checks (the row "REQ walk", "at most 20, random; all if fewer", "Only
    // settled ids"),
    // #req-walk (a saturated second claims nothing), #restricted (rule 1); the cases written out here.
    #[test]
    fn missing_known_case_table() {
        let w = Window {
            t_from: 100,
            t_to: 200,
        };
        // Id n at second n, of kind 1, but 4 and 1059 for ids 150 and 151, and no kind known for 152.
        let kinds: HashMap<EventId, Kind> = (90..210)
            .filter(|n| *n != 152)
            .map(|n| {
                let kind = match n {
                    150 => 4,
                    151 => 1059,
                    _ => 1,
                };
                (id(n), Kind(kind))
            })
            .collect();
        let known: Vec<(u64, EventId)> = (90..210).map(|n| (u64::from(n), id(n))).collect();
        let kind_of = |i: &EventId| kinds.get(i).copied();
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
        let mut got = missing_known(&known, &stretch, kind_of, 3);
        got.sort();
        let want: Vec<EventId> = [140, 144, 145, 146, 147, 148, 149, 153, 154, 156, 157]
            .map(id)
            .to_vec();
        assert_eq!(got, want);

        let whole = |kinds| Stretch {
            window: w,
            started: LATER,
            saturated: Vec::new(),
            kinds,
            skipped: Vec::new(),
            named: returned(&[]),
        };
        assert!(missing_known(&known, &whole(Some(vec![7])), kind_of, 3).is_empty());
        let mut got = missing_known(&known, &whole(Some(vec![1, 4])), kind_of, 3);
        assert_eq!(got.len(), 20);
        got.retain(|i| *i == id(150));
        assert!(
            got.is_empty(),
            "a kind 4 id asked by name is still restricted"
        );
        let mut whole = whole(None);
        whole.skipped = vec![(1, 3)];
        assert!(
            missing_known(&known, &whole, kind_of, 3).is_empty(),
            "a skipped kind, though the walk asked every kind"
        );
        whole.skipped = vec![(0, 0), (2, 9)];
        let got = missing_known(&known, &whole, kind_of, 3);
        let set: HashSet<EventId> = got.iter().copied().collect();
        assert_eq!((got.len(), set.len()), (20, 20));
        assert!(set.iter().all(|i| {
            let n = u32::from_be_bytes(i.0[..4].try_into().unwrap());
            (100..200).contains(&n) && ![150, 151, 152].contains(&n)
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
    // asked and does not skip, outside its saturated seconds, created at least 1 h before it started, and named by it nowhere: not
    // returned by its walk, and not announced, before or after it asked, by its NIP-77 relay. A window whose settled part
    // is empty claims nothing, also one whose session started in the first hour of 1970. Source of truth:
    // docs/spec/collect.md#spot-checks (the rows "absence of ids held elsewhere" and the rule "Only settled ids"); the
    // cases written out here.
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
        let walk = |ns: &[usize]| {
            Named::Returned(
                ns.iter()
                    .map(|n| (events[*n].id, events[*n].created_at))
                    .collect(),
            )
        };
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

    // Property: what each claim of a check counts, for each way its session can go on. The need sample passes only when
    // every id came, fails when the session ended `violation` with one that did not, and else says nothing. A have, walk
    // or elsewhere sample fails when one of its ids came and passes when none did and the request got its answer; it says
    // nothing when the answer has no end, or when the need ids of the same request show that the relay refused it. An
    // empty sample is no check, and a request that never went out counts nothing. Hostile: a relay that serves one id of
    // 20 and closes, one that refuses each request by id, one whose session is lost while it waits. Source of truth:
    // docs/spec/collect.md#spot-checks (the table of the claims, "An answer that is not one", "How often it runs"); the
    // cases written out here.
    #[test]
    fn results_case_table() {
        use SpotKind::{Elsewhere, Have, Need, Walk};
        use SpotResult::{Failed, NotCheckable, Passed};
        use Status::{Budget, Inconsistent, Interrupted, Ok, Refused, Saturated, Violation};
        let w = |t_from, t_to| Window { t_from, t_to };
        let (read, none, above) = (w(50, 200), w(100, 100), w(150, 200));
        // The ids 1 to 3 are the need sample, 11 to 13 the have one, 21 to 23 the walk's, 31 to 33 those held elsewhere.
        let ids = |kind| match kind {
            Need => 1..4,
            Have => 11..14,
            Walk => 21..24,
            _ => 31..34,
        };
        type Case<'a> = (
            &'a str,
            &'a [SpotKind],
            &'a [u32],
            Option<(Status, Window)>,
            &'a [(SpotKind, SpotResult)],
        );
        let neg: &[SpotKind] = &[Need, Have, Elsewhere];
        let walk: &[SpotKind] = &[Walk, Elsewhere];
        let cases: &[Case<'_>] = &[
            (
                "neg ok",
                neg,
                &[1, 2, 3],
                Some((Ok, read)),
                &[(Need, Passed), (Have, Passed), (Elsewhere, Passed)],
            ),
            (
                "neg need not served",
                neg,
                &[1, 2],
                Some((Violation, none)),
                &[(Need, Failed), (Have, Passed), (Elsewhere, Passed)],
            ),
            (
                "neg have served",
                neg,
                &[1, 2, 3, 12],
                Some((Inconsistent, none)),
                &[(Need, Passed), (Have, Failed), (Elsewhere, Passed)],
            ),
            (
                "neg elsewhere served",
                neg,
                &[1, 2, 3, 31],
                Some((Inconsistent, none)),
                &[(Need, Passed), (Have, Passed), (Elsewhere, Failed)],
            ),
            (
                "neg request refused",
                neg,
                &[],
                Some((Ok, read)),
                &[
                    (Need, NotCheckable),
                    (Have, NotCheckable),
                    (Elsewhere, NotCheckable),
                ],
            ),
            (
                "neg lost before the answer",
                neg,
                &[1],
                Some((Interrupted, none)),
                &[
                    (Need, NotCheckable),
                    (Have, NotCheckable),
                    (Elsewhere, NotCheckable),
                ],
            ),
            ("neg not sent", neg, &[], Some((Budget, none)), &[]),
            (
                "neg paused before the request",
                neg,
                &[],
                Some((Refused, none)),
                &[],
            ),
            (
                "neg with no need id known",
                &[Have],
                &[],
                Some((Ok, read)),
                &[(Have, Passed)],
            ),
            (
                "walk went on",
                walk,
                &[],
                None,
                &[(Walk, Passed), (Elsewhere, Passed)],
            ),
            (
                "walk served a missing id and went on",
                walk,
                &[21],
                None,
                &[(Walk, Failed), (Elsewhere, Passed)],
            ),
            (
                "walk ok",
                walk,
                &[],
                Some((Ok, read)),
                &[(Walk, Passed), (Elsewhere, Passed)],
            ),
            (
                "walk with a full second",
                walk,
                &[],
                Some((Saturated, read)),
                &[(Walk, Passed), (Elsewhere, Passed)],
            ),
            (
                "walk inconsistent",
                walk,
                &[33],
                Some((Inconsistent, none)),
                &[(Walk, Passed), (Elsewhere, Failed)],
            ),
            (
                "walk lost below the checked stretch",
                walk,
                &[],
                Some((Interrupted, read)),
                &[(Walk, Passed), (Elsewhere, Passed)],
            ),
            (
                "walk lost before the answer",
                walk,
                &[],
                Some((Interrupted, above)),
                &[(Walk, NotCheckable), (Elsewhere, NotCheckable)],
            ),
            (
                "walk lost after a served id",
                walk,
                &[22],
                Some((Interrupted, above)),
                &[(Walk, Failed), (Elsewhere, NotCheckable)],
            ),
            ("walk with no credit", walk, &[], Some((Budget, above)), &[]),
            ("nothing asked", &[], &[], Some((Ok, read)), &[]),
        ];
        for (name, kinds, served, end, want) in cases {
            let asked = [Need, Have, Walk, Elsewhere].map(|k| {
                let ids = if kinds.contains(&k) { ids(k) } else { 0..0 };
                (k, ids.map(id).collect::<Vec<_>>())
            });
            let mut s = Sampled::new(w(100, 200), asked.to_vec());
            // Twice, and an id that no sample asked: neither changes a count.
            for n in served.iter().chain(*served).chain(&[90]) {
                s.copy(&id(*n));
            }
            assert_eq!(s.results(*end), *want, "{name}");
        }
    }

    // Property: the need sample is taken from the held need ids and the held arrivals, the have sample from the have
    // ids, both without an id of a restricted kind or an id whose kind the map does not know. The end decides once:
    // `ok` after the actor got its samples gives every held need id its `neg` sighting; `inconsistent` and `violation` fail and give
    // none; any other end, and `ok` with no samples asked, proves nothing and gives none. On every end the held
    // arrivals are handed on, so their rows can go (race: a body before the end; the end decides what it gives). Source
    // of truth: docs/spec/collect.md#nip77 ("Announced is not served", "When a body arrives"), #spot-checks (the NIP-77
    // rows, "What a failed check does"), #restricted (rule 1); the kinds of the events made here.
    #[test]
    fn claims_sample_and_verdict() {
        let keys = fixtures::keys();
        let events: Vec<Event> = (1_000_u64..)
            .zip([1_u16, 4, 1059, 78, 30078, 7])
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
                c.have(k.id(), Some(k.kind()));
            }
            c.have(id(3), None);
            assert!(c.waits());
            c.hold(held[5]);
            let (s, named) = c.samples();
            let Named::Announced([need, arrived]) = &named else {
                panic!("a NIP-77 session names what it announced");
            };
            assert_eq!(
                (need.as_slice(), arrived.as_slice()),
                (&held[..5], &held[5..])
            );
            c.answered();
            for sample in [&s.need, &s.have] {
                let mut got = sample.clone();
                got.sort();
                let mut want = kept.clone();
                want.sort();
                assert_eq!(got, want, "{status:?}");
            }
            assert!(s.elsewhere.is_empty());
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
