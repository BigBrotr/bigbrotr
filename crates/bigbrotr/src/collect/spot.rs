//! The ids of the spot checks (docs/spec/collect.md#spot-checks): collect chooses them and the actor asks them by id,
//! so collect sends no `REQ` of its own. The admission stage holds the claims of each NIP-77 session (`Claims`): its
//! need ids whose body is known, which are its `neg` sightings until its samples pass, the ids of its open piece, and a
//! random sample of its have ids. `history::Checker` adds what the record says:
//! the missing known ids of a walk's stretch (`missing_known`) and, for both, the ids held elsewhere, and gives the
//! actor the ids. No id of a kind of the restricted set is in a sample (docs/spec/collect.md#restricted). The actor
//! says what came of each id (`Report::Checked`), and with the claim of each id (`Sampled`) that says how each check
//! went and gives its `samples` rows, which wait in the stage for the final row of the session.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;

use bigbrotr_core::policy::BELOW_SINCE;
use bigbrotr_core::session::Status;
use bigbrotr_core::time::Partition;
use bigbrotr_core::{EventId, Kind, RelayId, SessionId, Window};
use bigbrotr_net::actor::{CheckedId, IdOutcome, Oldest, Samples};
use bigbrotr_store::coverage::Held;
use bigbrotr_store::dedupe::KnownId;
use bigbrotr_store::writer::{Claim, SampleOutcome, SampleRow};

use super::memory;
use super::removals::Audited;
use super::scheduler::piece::Piece;
use super::scheduler::samples::{self, Known, Reservoir};
use super::scheduler::unserved::Tally;
use crate::metrics::{SpotKind, SpotResult};

/// A check asks no id whose `created_at` is later than this before the start of its session: such an event can have
/// reached the relay after its answer (docs/spec/collect.md#spot-checks, "Only settled ids").
const SETTLED_S: u64 = 3_600;

/// This many need ids of a sample that the relay does not serve give the verdict at once (start value).
const MANY: usize = 10;
/// The unserved ids of a piece that the rest below its cut does not ask again (start value).
const FAILED: usize = 1_000;
/// The most need ids that a session asks after its sample: 10 requests of 500 (start value).
const MORE: usize = 5_000;

/// The kinds that a session makes claims about: those that it asked and that collect keeps.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct AskedKinds {
    /// The kinds of its filter; `None` for every kind.
    pub(super) asked: Option<Vec<u16>>,
    /// The kinds at `skip`, as runs `[first, last]` (docs/spec/collect.md#sessions, the key `skipped`). A filter with
    /// no kinds asks for them too, but collect keeps no copy of one, so a check that asks an id of such a kind cannot
    /// say that the relay served it.
    pub(super) skipped: Vec<(u16, u16)>,
}

impl AskedKinds {
    /// The kinds that the session says nothing of, as runs `[first, last]`.
    pub(super) fn not_claimed(&self) -> Vec<(u16, u16)> {
        let mut runs: Vec<(u16, u16)> = Vec::new();
        for kind in (0..=u16::MAX).filter(|k| !self.claimed(Kind(*k))) {
            match runs.last_mut() {
                Some((_, last)) if last.checked_add(1) == Some(kind) => *last = kind,
                _ => runs.push((kind, kind)),
            }
        }
        runs
    }

    /// Whether a check asks ids that other relays gave: of a session of the present state, which claims few kinds and
    /// hardly one of which a check can ask an id (`samples::checked`), none.
    pub(super) fn has_checked(&self) -> bool {
        let of_history = |k: &u16| !BELOW_SINCE.contains(&Kind(*k));
        let checked =
            |k: &u16| of_history(k) && samples::checked(Kind(*k)) && self.claimed(Kind(*k));
        self.asked.as_ref().is_none_or(|k| k.iter().any(checked))
    }

    pub(super) fn claimed(&self, kind: Kind) -> bool {
        self.asked.as_ref().is_none_or(|k| k.contains(&kind.0))
            && !self
                .skipped
                .iter()
                .any(|&(first, last)| (first..=last).contains(&kind.0))
    }
}

/// What the stage holds of the claims of one NIP-77 session, from its need and have lists to its end.
#[derive(Debug)]
pub(super) struct Claims {
    /// The need ids whose body is stored or in an open epoch: the `neg` sightings of the session, held until its
    /// samples pass (docs/spec/collect.md#nip77, "Announced is not served").
    announced: Arc<Vec<KnownId>>,
    /// The ids that it asked its relay for their bodies, as `hash` gives them: the record can say of one that other
    /// relays alone gave it, while the copy of this relay waits for its epoch. The key of the hash is of this process, so
    /// no relay can choose an id that hides another one.
    bodies: Arc<Vec<u64>>,
    hash: RandomState,
    /// The piece whose bodies it asks (docs/spec/collect.md#nip77, "Bodies"); `None` between two pieces.
    pub(super) piece: Option<Piece>,
    /// The end of the last piece, and whether the next one names these ids again (`unsaid`).
    pub(super) last: Last,
    pub(super) goes_below: bool,
    pub(super) tally: Tally,
    have: Haves,
    seed: u64,
    kinds: AskedKinds,
    /// The actor got the ids of its samples (`answered`). With `provenance = "off"` it asks none, and the session has
    /// no `neg` sighting; at the stop of the runner nobody answers, and an `ok` end proves nothing.
    asked: bool,
    /// `announced` can hold an id twice: the relay named one outside the piece of its `created_at`.
    twice: bool,
    needs: Needs,
    /// Of an audit: what its reconciliation says of the ids that the relay gave before.
    pub(super) audited: Option<Audited>,
}

/// The ids of a piece that the next one can name again, when a cut leaves its oldest second to it: the session counted each
/// and asked it as often as it asks one (docs/spec/collect.md#neg-cut).
#[derive(Debug, Default)]
pub(super) struct Last {
    pub(super) oldest: Option<Oldest>,
    /// At most `FAILED`: the relay decides how many it does not serve, and one above these is asked again.
    unserved: HashSet<EventId>,
}

impl Last {
    pub(super) fn of(oldest: Option<Oldest>, unserved: &[EventId]) -> Last {
        Last {
            oldest,
            unserved: unserved.iter().take(FAILED).copied().collect(),
        }
    }

    /// Takes its ids out of `ids`, and returns the oldest second of those that the relay names again.
    pub(super) fn takes(&self, ids: &mut Vec<EventId>) -> Option<Oldest> {
        let mut again = None;
        ids.retain(|id| {
            let there = self.oldest.as_ref().filter(|o| o.ids.contains(id));
            if let Some(o) = there {
                Oldest::holds(&mut again, o.at, *id);
            }
            there.is_none() && !self.unserved.contains(id)
        });
        again
    }

    fn len(&self) -> usize {
        self.oldest.as_ref().map_or(0, |o| o.ids.len()) + self.unserved.len()
    }
}

/// What came of the need ids whose body is known and that the session asked (docs/spec/collect.md#nip77, "Unserved
/// ids").
#[derive(Debug, Default)]
struct Needs {
    /// The ids that the relay answered for: it served them, or it did not (`unserved`).
    asked: u64,
    unserved: HashSet<EventId>,
    /// The relay gave no answer that says it for one of them.
    unsure: bool,
    /// The ids that it asks after its sample, until they are answered.
    more: Option<Sampled>,
    went_on: bool,
}

/// What a session does after an answer for its need ids.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Asked {
    /// Too few of the sample tell enough: it asks these too.
    More(Vec<EventId>),
    /// Of its `known` need ids the relay answered for `asked`, and did not serve `failed`. `result`: how the check ends
    /// when that is not too many; `None` with no answer.
    Done {
        known: u64,
        asked: u64,
        failed: Vec<EventId>,
        result: Option<SpotResult>,
    },
}

impl Claims {
    /// `seed`: one that the relay cannot guess.
    pub(super) fn new(seed: u64, hash: RandomState, kinds: AskedKinds) -> Claims {
        Claims {
            announced: Arc::default(),
            bodies: Arc::default(),
            hash,
            piece: None,
            last: Last::default(),
            goes_below: false,
            tally: Tally::default(),
            have: Haves::of(seed),
            seed,
            kinds,
            asked: false,
            twice: false,
            needs: Needs::default(),
            audited: None,
        }
    }

    pub(super) fn answered(&mut self) {
        self.asked = true;
    }

    /// It asks its relay for the bodies of `ids`, not all of them for the first time.
    pub(super) fn asks(&mut self, ids: &[EventId]) {
        let bodies = Arc::make_mut(&mut self.bodies);
        bodies.extend(ids.iter().map(|id| self.hash.hash_one(id)));
    }

    /// Takes out of `ids` those that it asked its relay for.
    pub(super) fn not_asked(&self, ids: &mut Vec<EventId>) {
        let bodies: HashSet<u64> = self.bodies.iter().copied().collect();
        ids.retain(|id| !bodies.contains(&self.hash.hash_one(id)));
    }

    /// The need ids `known`, whose body came from elsewhere; `twice`: another piece can have named one of them.
    pub(super) fn need(&mut self, known: Vec<KnownId>, twice: bool) {
        self.twice |= twice;
        if let Some(audited) = &mut self.audited {
            (known.iter()).for_each(|k| audited.needs(k.kind(), k.created_at()));
        }
        let announced = Arc::make_mut(&mut self.announced);
        if announced.is_empty() {
            *announced = known;
        } else {
            announced.extend(known);
        }
    }

    /// The need sample can ask ids of `kind`. One of a kind with versions too: a relay serves what it announced.
    fn checks(&self, kind: Kind) -> bool {
        !kind.is_restricted() && self.kinds.claimed(kind)
    }

    /// The need ids whose body is known, each once, but those of a kind that no check asks (`checks`).
    fn needs(&self) -> impl Iterator<Item = &KnownId> {
        self.announced.iter().filter(|k| self.checks(k.kind()))
    }

    /// What `came` of the need ids of `sampled`: the sample of the session, or the ids that it asked after it. `more`:
    /// the session can ask them.
    pub(super) fn answered_needs(
        &mut self,
        sampled: &Sampled,
        came: &[CheckedId],
        more: bool,
    ) -> Asked {
        let of_need: HashSet<EventId> = sampled.ids(SpotKind::Need).into_iter().collect();
        for c in came.iter().filter(|c| of_need.contains(&c.id)) {
            match c.outcome {
                IdOutcome::Served => self.needs.asked += 1,
                IdOutcome::NotServed => {
                    self.needs.asked += 1;
                    self.needs.unserved.insert(c.id);
                }
                IdOutcome::NotCheckable => self.needs.unsure = true,
            }
        }
        let known = u64::try_from(self.needs().count()).unwrap_or(u64::MAX);
        let few = (1..MANY).contains(&self.needs.unserved.len()) && !self.needs.went_on;
        if few && self.needs.asked < known {
            if more {
                // Not the seed of the sample: the same choices again would name its neighbours.
                let mut rest = Reservoir::of(MORE, self.seed.rotate_left(32));
                let left = self.needs().filter(|k| !of_need.contains(&k.id()));
                left.map(of_map).for_each(|k| rest.offer(k));
                let rest = rest.ids();
                let ids = rest.iter().map(|k| k.id).collect();
                self.needs.went_on = true;
                self.needs.more = Some(Sampled(vec![(SpotKind::Need, rest)]));
                return Asked::More(ids);
            }
            self.needs.unsure = true;
        }
        let result = if self.needs.unsure {
            Some(SpotResult::NotCheckable)
        } else {
            (self.needs.asked > 0).then_some(SpotResult::Passed)
        };
        Asked::Done {
            known,
            asked: self.needs.asked,
            failed: self.needs.unserved.iter().copied().collect(),
            result,
        }
    }

    /// The ids that the session asked after its sample, once.
    pub(super) fn more(&mut self) -> Option<Sampled> {
        self.needs.more.take()
    }

    /// What it takes in RAM, but for the samples.
    pub(super) fn bytes(&self) -> u64 {
        let of = |n: usize, each: u64| u64::try_from(n).unwrap_or(u64::MAX).saturating_mul(each);
        [
            of(self.announced.len(), memory::ANNOUNCED),
            of(self.bodies.len(), memory::ASKED),
            of(self.piece.as_ref().map_or(0, Piece::len), memory::WAITING),
            of(self.tally.len() + self.last.len(), memory::UNSERVED),
        ]
        .into_iter()
        .fold(0, u64::saturating_add)
    }

    /// A have id. The actor names each one of a session once.
    pub(super) fn have(&mut self, created_at: u64, id: EventId) {
        self.have.offer(created_at, id);
        if let Some(audited) = &mut self.audited {
            audited.have(created_at, id);
        }
    }

    /// What the lists of the last piece said of `window` is no answer (`Report::Cut`): the next piece names `ids` of it
    /// again, and the local set has `local` there.
    pub(super) fn unsaid(&mut self, window: Window, ids: u64, local: u64) {
        self.goes_below = ids > 0;
        self.tally.again(ids);
        self.have.unsaid(window);
        if let Some(audited) = &mut self.audited {
            audited.unsaid(window, local);
        }
    }

    /// For `Report::Samples`: the sample of the need ids whose body is known, at most 20 at random, and the have ids that
    /// the sample of them is drawn from. The ids that the relay announced go with them: none of these is held elsewhere
    /// only.
    pub(super) fn samples(&mut self) -> (Sampled, Vec<(u64, EventId)>, Named) {
        if std::mem::take(&mut self.twice) {
            let announced = Arc::make_mut(&mut self.announced);
            announced.sort_unstable_by_key(KnownId::id);
            announced.dedup();
        }
        let known: Vec<Known> = self.needs().map(of_map).collect();
        let sampled = Sampled(vec![(SpotKind::Need, samples::random(&known, self.seed))]);
        let named = Named::Announced {
            known: Arc::clone(&self.announced),
            bodies: Arc::clone(&self.bodies),
            hash: self.hash.clone(),
        };
        // They stay: a session that goes on for this one can ask for its samples again.
        (sampled, self.have.clone().ids(), named)
    }

    /// The `neg` sightings that the end `status` of the session gives, and what an audit compared, once, with which it
    /// gives up every list. `ok` comes only when every sample passed, and a relay gets no sighting of an id that it did
    /// not serve to them.
    pub(super) fn ends(&mut self, status: Status) -> (Vec<KnownId>, Option<Audited>) {
        self.have = Haves::of(self.seed);
        (self.bodies, self.piece) = (Arc::default(), None);
        let mut announced = Arc::unwrap_or_clone(std::mem::take(&mut self.announced));
        let unserved = std::mem::take(&mut self.needs).unserved;
        let audited = self.audited.take();
        if status != Status::Ok || !self.asked {
            return (Vec::new(), None);
        }
        if !unserved.is_empty() {
            announced.retain(|k| !unserved.contains(&k.id()));
        }
        (announced, audited)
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
    /// The need ids of a NIP-77 session whose body came from elsewhere, and those that it asked its relay for, as `hash`
    /// gives them.
    Announced {
        known: Arc<Vec<KnownId>>,
        bodies: Arc<Vec<u64>>,
        hash: RandomState,
    },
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

    /// How many of them lie in `window`, but for those that a NIP-77 session asked its relay for.
    pub(super) fn within(&self, window: Window) -> usize {
        let inside = |at: u64| window.contains(at);
        match self {
            Named::Returned { ids, .. } => ids.values().filter(|at| inside(**at)).count(),
            Named::Announced { known, .. } => {
                known.iter().filter(|k| inside(k.created_at())).count()
            }
        }
    }

    /// The seconds of them, but for those that it asked its relay for: the record has no body of these, so it says of none
    /// that the relay lost it.
    pub(super) fn seconds(&self) -> BTreeSet<u64> {
        match self {
            Named::Returned { ids, .. } => ids.values().copied().collect(),
            Named::Announced { known, .. } => known.iter().map(KnownId::created_at).collect(),
        }
    }

    /// Those of `ids`, a short list, that it holds: a session can announce 1,000,000 ids.
    pub(super) fn among(&self, ids: impl IntoIterator<Item = EventId>) -> HashSet<EventId> {
        match self {
            Named::Returned { .. } => ids.into_iter().filter(|id| self.returned(id)).collect(),
            Named::Announced {
                known,
                bodies,
                hash,
            } => {
                let asked: HashMap<u64, EventId> =
                    ids.into_iter().map(|id| (hash.hash_one(id), id)).collect();
                (known.iter().map(|k| hash.hash_one(k.id())))
                    .chain(bodies.iter().copied())
                    .filter_map(|id| asked.get(&id).copied())
                    .collect()
            }
        }
    }

    /// A walk returned `id`.
    fn returned(&self, id: &EventId) -> bool {
        match self {
            Named::Returned { ids, hash } => ids.contains_key(&hash.hash_one(id)),
            Named::Announced { .. } => false,
        }
    }

    /// Takes them out of `held`.
    fn leave_out(&self, held: &mut Vec<Held>) {
        let named = self.among(held.iter().map(|h| h.id));
        held.retain(|h| !named.contains(&h.id));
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
    /// A copy of a skipped kind that the relay sent is not in `named`.
    pub(super) kinds: AskedKinds,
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
    pub(super) fn claims(&self, at: u64, kind: Kind) -> bool {
        self.read(at) && self.kinds.claimed(kind)
    }

    /// Leaves in `held`, ids that the archive has from other relays only, those that the claims of the session say the
    /// relay does not have (docs/spec/collect.md#spot-checks, "absence of ids held elsewhere").
    pub(super) fn absent(&self, held: &mut Vec<Held>) {
        held.retain(|h| self.claims(h.created_at, h.kind));
        self.named.leave_out(held);
    }
}

/// The have ids that `have_sample` draws from: the versions of a replaceable event that a relay replaced are most of some
/// lists, and no check asks them.
const HAVE: usize = 1_000;

/// `HAVE` of the have ids of a session at random, and `SAMPLE` of each month, so that a month with few of them is tested
/// beside one with many; with their `created_at`. A have list can name every id of a local set, so only these are held.
/// Their kinds come from the record (`have_sample`).
#[derive(Clone, Debug)]
struct Haves {
    all: Reservoir<(u64, EventId)>,
    months: BTreeMap<Partition, Reservoir<(u64, EventId)>>,
    seed: u64,
}

impl Haves {
    fn of(seed: u64) -> Haves {
        Haves {
            all: Reservoir::of(HAVE, seed),
            months: BTreeMap::new(),
            seed,
        }
    }

    fn offer(&mut self, created_at: u64, id: EventId) {
        self.all.offer((created_at, id));
        let month = self.months.entry(Partition::of(created_at));
        let month = month.or_insert_with(|| Reservoir::of(samples::SAMPLE, self.seed));
        month.offer((created_at, id));
    }

    /// None of `window` stays.
    fn unsaid(&mut self, window: Window) {
        let stays = |(at, _): &(u64, EventId)| !window.contains(*at);
        self.all.retain(stays);
        self.months.values_mut().for_each(|m| m.retain(stays));
    }

    /// Each id once.
    fn ids(self) -> Vec<(u64, EventId)> {
        let mut ids = self.all.ids();
        ids.extend(self.months.into_values().flat_map(Reservoir::ids));
        ids.sort_unstable();
        ids.dedup();
        ids
    }
}

/// The sample of the have ids, of `have` with their kinds from the record: none of a kind that no check asks
/// (`samples::checked`) or that the session did not ask.
pub(super) fn have_sample(mut have: Vec<Known>, kinds: &AskedKinds, seed: u64) -> Vec<Known> {
    have.retain(|k| samples::checked(k.kind) && kinds.claimed(k.kind));
    samples::of_months(&have, seed)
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
    (count, samples::of_months(&missing, seed))
}

/// The targets of deletion requests that a session asks after its checks (docs/spec/collect.md#spot-checks).
#[derive(Debug)]
pub(super) struct Targets {
    /// `SpotKind::DeletedTarget` alone.
    pub(super) sampled: Sampled,
    /// With them every request that its relay gave first up to this time is asked; `None`: they are of earlier ones.
    pub(super) to_ms: Option<i64>,
    /// Those of the window of the session that the relay served by id before, asked now or not.
    pub(super) served: HashSet<EventId>,
    /// Those asked that a walk did not return.
    pub(super) missed: HashSet<EventId>,
    /// Those asked that the record says the relay lost.
    pub(super) lost: HashSet<EventId>,
}

/// The ids that one check asks, by their claim.
#[derive(Debug)]
pub(super) struct Sampled(pub(super) Vec<(SpotKind, Vec<Known>)>);

impl Sampled {
    /// The ids of every claim.
    pub(super) fn all(&self) -> impl Iterator<Item = &Known> {
        self.0.iter().flat_map(|(_, ids)| ids)
    }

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

    /// The months of the ids that `came` as served, of every claim but the need sample: each contradicts the absence
    /// that the session claims there.
    pub(super) fn holes(&self, came: &[CheckedId]) -> BTreeSet<Partition> {
        let served = |id: EventId| {
            let of = |c: &CheckedId| c.id == id && c.outcome == IdOutcome::Served;
            came.iter().any(of)
        };
        let of = self.0.iter().filter(|(kind, _)| *kind != SpotKind::Need);
        of.flat_map(|(_, ids)| ids)
            .filter(|k| served(k.id))
            .map(|k| Partition::of(k.created_at))
            .collect()
    }

    /// How each claim but the need sample (`Claims::answered_needs`) did (docs/spec/collect.md#spot-checks), from what
    /// `came` of the ids whose request went out: it fails with one id served; else one id that is not checkable leaves
    /// the claim untested. A claim with no id in `came` is no check.
    pub(super) fn results(&self, came: &[CheckedId]) -> Vec<(SpotKind, SpotResult)> {
        self.0
            .iter()
            .filter(|(kind, _)| *kind != SpotKind::Need)
            .filter_map(|(kind, ids)| {
                let any = |outcome| {
                    let mut of = came.iter().filter(|c| c.outcome == outcome);
                    of.any(|c| ids.iter().any(|k| k.id == c.id))
                };
                let result = if any(IdOutcome::Served) {
                    SpotResult::Failed
                } else if any(IdOutcome::NotCheckable) {
                    SpotResult::NotCheckable
                } else if any(IdOutcome::NotServed) {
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
        let came: HashMap<EventId, &CheckedId> = came.iter().map(|c| (c.id, c)).collect();
        for (kind, ids) in &self.0 {
            let claim = match kind {
                SpotKind::Need => Claim::Announced,
                SpotKind::Have | SpotKind::Walk => Claim::Known,
                SpotKind::Elsewhere => Claim::Elsewhere,
                SpotKind::DeletedTarget => Claim::DeletedTarget,
                // The probe is no session.
                SpotKind::Probe => continue,
            };
            for k in ids {
                let Some(c) = came.get(&k.id) else {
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
    use bigbrotr_store::dedupe::{KnownId, Recent};

    use super::{
        Arc, Asked, AskedKinds, BuildHasher, CheckedId, Claims, IdOutcome, Known, Named,
        RandomState, Sampled, Stretch,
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
            kinds: AskedKinds::default(),
            named: returned(&[142, 143, 199]),
        };
        let (count, sample) = missing_known(&stretch);
        let mut got = ids(&sample);
        got.sort();
        let want: Vec<EventId> = [140, 144, 145, 146, 147, 148, 153, 154, 156, 157]
            .map(id)
            .to_vec();
        assert_eq!((count, got), (10, want));

        let whole = |asked| Stretch {
            window: w,
            started: LATER,
            saturated: Vec::new(),
            kinds: AskedKinds {
                asked,
                skipped: Vec::new(),
            },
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
        whole.kinds.skipped = vec![(1, 3)];
        assert_eq!(
            missing_known(&whole),
            none,
            "a skipped kind, though the walk asked every kind"
        );
        whole.kinds.skipped = vec![(0, 0), (2, 9)];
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
        let mut map = Recent::default();
        events
            .iter()
            .map(|e| {
                let r = Received {
                    relay: RelayId(1),
                    session: SessionId(1),
                    method: Method::Live,
                    access: bigbrotr_core::Access::Anon,
                    raw: e.to_json().into(),
                    recv_ms: 0,
                    permit: pool.try_take(PoolKind::Live, 1).unwrap(),
                };
                let copy = admit(&r, &KindPolicy::all(Level::Full), 512 << 10, |_| None).unwrap();
                map.enter(&copy, 1);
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
        let at = |named, started, saturated: &[u64], asked: Option<Vec<u16>>| {
            let stretch = Stretch {
                window: Window {
                    t_from: 100,
                    t_to: 106,
                },
                started,
                saturated: saturated.to_vec(),
                kinds: AskedKinds {
                    asked,
                    skipped: vec![(2, 6), (8, 9)],
                },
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
        let neg = |need: &[usize], asked: &[usize]| {
            let hash = RandomState::new();
            let asked = asked.iter().map(|n| hash.hash_one(events[*n].id));
            Named::Announced {
                known: Arc::new(need.iter().map(|n| of_event[*n]).collect()),
                bodies: Arc::new(asked.collect()),
                hash,
            }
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
            kinds: AskedKinds {
                asked: None,
                skipped: vec![(7, 7)],
            },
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

    // Property: how the need sample goes on. With each id served, or none checkable, the session is done; 10 of 20 not
    // served give the verdict at once, 1 to 9 only when there is no other known id, else the session asks at most 5,000
    // more, none of the sample and none of a restricted kind, and is done with what came of them. A sample that the
    // session cannot go on from says nothing on its own. The ids not served get no sighting at the end.
    // Hostile: a relay that serves one id of the 20 and closes. Restricted: kind 1059 among the known ids.
    // Source of truth: the numbers of docs/spec/collect.md#nip77, "Unserved ids", by hand.
    #[test]
    fn need_sample_case_table() {
        use IdOutcome::{NotCheckable, NotServed, Served};
        type Case = (
            usize,
            [usize; 3],
            bool,
            Result<(u64, u64, usize, Option<SpotResult>), usize>,
        );
        let held = known(&fixtures::synthetic(5_990));
        let (passed, unsure) = (Some(SpotResult::Passed), Some(SpotResult::NotCheckable));
        // The known ids; of the sample those served, not served and not checkable; it can ask more; done, or how many
        // more.
        let cases: [Case; 9] = [
            (0, [0, 0, 0], true, Ok((0, 0, 0, None))),
            (5, [5, 0, 0], true, Ok((5, 5, 0, passed))),
            (100, [20, 0, 0], true, Ok((100, 20, 0, passed))),
            (100, [1, 0, 19], true, Ok((100, 1, 0, unsure))),
            (20, [11, 9, 0], true, Ok((20, 20, 9, passed))),
            (100, [10, 10, 0], true, Ok((100, 20, 10, passed))),
            (100, [11, 9, 0], true, Err(80)),
            (5_990, [19, 1, 0], true, Err(5_000)),
            (100, [19, 1, 0], false, Ok((100, 20, 1, unsure))),
        ];
        for (n, [served, not, no_answer], more, want) in cases {
            let case = format!("{n} known: {served} served, {not} not, {no_answer} no answer");
            let mut c = claims(3, AskedKinds::default());
            c.need(held[..n].to_vec(), false);
            let (sampled, ..) = c.samples();
            let outcomes = [
                (served, Served),
                (not, NotServed),
                (no_answer, NotCheckable),
            ];
            let outcomes = outcomes
                .into_iter()
                .flat_map(|(n, o)| std::iter::repeat_n(o, n));
            let checked = |(id, outcome)| CheckedId {
                id,
                outcome,
                asked_ms: 1,
            };
            let sample = sampled.ids(SpotKind::Need);
            let came: Vec<CheckedId> = sample.iter().copied().zip(outcomes).map(checked).collect();
            assert_eq!(came.len(), n.min(20), "{case}");
            match (c.answered_needs(&sampled, &came, more), want) {
                (
                    Asked::Done {
                        known,
                        asked,
                        failed,
                        result,
                    },
                    Ok(want),
                ) => assert_eq!((known, asked, failed.len(), result), want, "{case}"),
                (Asked::More(ids), Err(want)) => {
                    let set: HashSet<EventId> = ids.iter().copied().collect();
                    assert_eq!((ids.len(), set.len()), (want, want), "{case}");
                    assert!(sample.iter().all(|id| !set.contains(id)), "{case}");
                }
                (got, want) => panic!("{case}: {got:?} for {want:?}"),
            }
        }

        // 31 known ids and 10 of kind 1059; 1 of the sample is not served; of the 11 asked then 2 are not.
        let keys = fixtures::keys();
        let sealed = |at| fixtures::signed(&keys[0], at, Kind(1059), Vec::new(), String::new());
        let sealed = known(&(1..11).map(sealed).collect::<Vec<_>>());
        let mut c = claims(4, AskedKinds::default());
        c.need([&held[..31], &sealed[..]].concat(), false);
        let (sampled, ..) = c.samples();
        c.answered();
        let answer = |ids: &[EventId], not: usize| -> Vec<CheckedId> {
            let of = |(i, id): (usize, &EventId)| CheckedId {
                id: *id,
                outcome: if i < not { NotServed } else { Served },
                asked_ms: 1,
            };
            ids.iter().enumerate().map(of).collect()
        };
        let sample = sampled.ids(SpotKind::Need);
        let Asked::More(more) = c.answered_needs(&sampled, &answer(&sample, 1), true) else {
            panic!("one of 20 says too little");
        };
        assert_eq!(more.len(), 11);
        let sealed: HashSet<EventId> = sealed.iter().map(KnownId::id).collect();
        assert!(more.iter().chain(&sample).all(|id| !sealed.contains(id)));
        let asked = c.more().unwrap();
        assert_eq!(asked.ids(SpotKind::Need), more);
        assert!(c.more().is_none(), "once");
        let last = more.clone();
        let done = c.answered_needs(&asked, &answer(&last, 2), true);
        let Asked::Done {
            known,
            asked,
            mut failed,
            result,
        } = done
        else {
            panic!("asked once");
        };
        assert_eq!((known, asked, result), (31, 31, passed));
        let mut want = vec![sample[0], last[0], last[1]];
        want.sort_unstable();
        failed.sort_unstable();
        assert_eq!(failed, want);
        let sightings = c.ends(Status::Ok).0;
        assert_eq!(sightings.len(), 38);
        assert!(sightings.iter().all(|k| !want.contains(&k.id())));
    }

    // Property: what each claim of a check but the need sample counts, from what came of its ids. It fails with one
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
                &[(Have, Passed), (Elsewhere, Passed)],
            ),
            (
                "one have id served",
                [&[1, 2, 3, 12], &[11, 13, 31, 32, 33], &[]],
                &[(Have, Failed), (Elsewhere, Passed)],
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

    /// The claims of a session with the seed `seed`.
    fn claims(seed: u64, kinds: AskedKinds) -> Claims {
        Claims::new(seed, RandomState::new(), kinds)
    }

    // Property: the need sample is taken from the need ids whose body is known, the have sample from the have ids, both
    // without an id of a restricted kind, of one that the session did not ask or of one at `skip`, though the relay
    // announced it, the have sample also without one of a kind with versions. A session that goes on for another one can
    // ask for them again. The end decides once: `ok` after the actor got its samples gives every such need id its `neg`
    // sighting; any other end, and `ok` with no samples asked, gives none. An id whose body the session asked its relay
    // for is no id held elsewhere only. Source of truth: docs/spec/collect.md#nip77 ("Announced is not served"),
    // #spot-checks (the NIP-77 rows, "What a failed check does"), #restricted (rule 1); the kinds of the events made
    // here.
    #[test]
    fn claims_sample_and_sightings() {
        let keys = fixtures::keys();
        let events: Vec<Event> = (1_000_u64..)
            .zip([1_u16, 4, 1059, 78, 30078, 7, 0, 10002, 30023])
            .map(|(at, k)| fixtures::signed(&keys[0], at, Kind(k), Vec::new(), format!("{at}")))
            .collect();
        let held = known(&events);
        let of = |asked: Option<&[u16]>, skipped: &[(u16, u16)]| AskedKinds {
            asked: asked.map(<[u16]>::to_vec),
            skipped: skipped.to_vec(),
        };
        let cases = [
            (of(None, &[]), vec![events[0].id, events[5].id]),
            (of(None, &[(2, 6), (7, 9)]), vec![events[0].id]),
            (of(Some(&[4, 7]), &[]), vec![events[5].id]),
        ];
        let every = cases
            .iter()
            .flat_map(|(kinds, kept)| Status::ALL.map(|status| (kinds, kept, status)));
        for (kinds, kept, status) in every {
            let mut c = claims(9, kinds.clone());
            for k in &held[..5] {
                c.need(vec![*k], false);
            }
            for k in &held {
                c.have(k.created_at(), k.id());
            }
            c.asks(&[held[5].id()]);
            let _ = c.samples();
            let (s, have, named) = c.samples();
            let all: Vec<_> = held.iter().map(|k| (k.created_at(), k.id())).collect();
            assert_eq!(have, all);
            let Named::Announced {
                known,
                bodies,
                hash,
            } = &named
            else {
                panic!("a NIP-77 session names what it announced");
            };
            assert_eq!(known.as_slice(), &held[..5]);
            assert_eq!(bodies.as_slice(), [hash.hash_one(held[5].id())]);
            let mut asked = vec![held[4].id(), held[5].id()];
            c.not_asked(&mut asked);
            assert_eq!(asked, [held[4].id()]);
            c.answered();
            let have = super::have_sample(held.iter().map(super::of_map).collect(), kinds, 9);
            let have = have.iter().map(|k| k.id).collect();
            // The need ids are the first five.
            let mut want_need = kept.clone();
            want_need.retain(|id| events[..5].iter().any(|e| e.id == *id));
            for (mut got, mut want) in [(s.ids(SpotKind::Need), want_need), (have, kept.clone())] {
                got.sort();
                want.sort();
                assert_eq!(got, want, "{status:?}");
            }
            assert!(s.ids(SpotKind::Elsewhere).is_empty());
            let want = if status == Status::Ok {
                &held[..5]
            } else {
                &[]
            };
            assert_eq!(c.ends(status).0, want, "{status:?}");
            assert_eq!(c.bytes(), 0);
            assert!(c.ends(Status::Ok).0.is_empty(), "once");
        }
        // A month with few have ids beside one with many: 20 of it are in the list that the sample is drawn from.
        let mut c = claims(9, AskedKinds::default());
        let (oct, nov) = (1_697_328_000, 1_700_000_000);
        for n in 0..30_030_u64 {
            let mut id = [0; 32];
            id[..8].copy_from_slice(&n.to_be_bytes());
            c.have(if n < 30 { oct } else { nov }, EventId(id));
        }
        let have = c.samples().1;
        assert!(have.iter().filter(|(at, _)| *at == oct).count() >= 20);
        assert!((1_000..=1_040).contains(&have.len()));
        // Asked, and the runner stopped before anybody answered; or `provenance = "off"`, with no samples.
        for asks in [true, false] {
            let mut c = claims(9, AskedKinds::default());
            c.need(vec![held[0]], false);
            if asks {
                let _ = c.samples();
            }
            assert!(c.ends(Status::Ok).0.is_empty());
        }
    }
}
