//! The ids of the spot checks (docs/spec/collect.md#spot-checks): collect chooses them and the actor asks them by id,
//! so collect sends no `REQ` of its own. The admission stage holds the claims of each NIP-77 session (`Claims`): its
//! need ids whose body is known, which are its `neg` sightings until its samples pass (with those of the bodies that
//! come on other relays meanwhile), and a random sample of its have ids. `history::Checker` adds what the record says:
//! the missing known ids of a walk's stretch (`missing_known`) and, for both, the ids held elsewhere, and gives the
//! actor the ids. No id of a kind of the restricted set is in a sample (docs/spec/collect.md#restricted). The actor
//! says what came of each id (`Report::Checked`), and with the claim of each id (`Sampled`) that says how each check
//! went and gives its `samples` rows, which wait in the stage for the final row of the session.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;

use bigbrotr_core::session::Status;
use bigbrotr_core::time::Partition;
use bigbrotr_core::{EventId, Kind, RelayId, SessionId, Window};
use bigbrotr_net::actor::{CheckedId, IdOutcome, Samples};
use bigbrotr_store::coverage::Held;
use bigbrotr_store::dedupe::KnownId;
use bigbrotr_store::writer::{Claim, SampleOutcome, SampleRow};

use super::removals::Audited;
use super::scheduler::samples::{self, Known, Reservoir};
use crate::metrics::{SpotKind, SpotResult};

/// A check asks no id whose `created_at` is later than this before the start of its session: such an event can have
/// reached the relay after its answer (docs/spec/collect.md#spot-checks, "Only settled ids").
const SETTLED_S: u64 = 3_600;

/// This many need ids of a sample that the relay does not serve give the verdict at once (start value).
const MANY: usize = 10;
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
    /// The bodies that came on other relays for ids that the session wanted, while it waited for its end: their rows
    /// go with the end, after the sightings that it gives.
    arrived: Arc<Vec<KnownId>>,
    have: Haves,
    seed: u64,
    kinds: AskedKinds,
    /// The actor got the ids of its samples (`answered`). With `provenance = "off"` it asks none, and the session has
    /// no `neg` sighting; at the stop of the runner nobody answers, and an `ok` end proves nothing.
    asked: bool,
    /// `announced` can hold an id twice: the relay named one outside the piece of its `created_at`.
    twice: bool,
    /// The session stopped before the end of its window (docs/spec/collect.md#nip77, "Pieces").
    pub(super) cut: bool,
    needs: Needs,
    /// Of an audit: what its reconciliation says of the ids that the relay gave before.
    pub(super) audited: Option<Audited>,
    verdict: Option<Verdict>,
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
#[derive(Debug, Default)]
pub(super) struct Ended {
    pub(super) sightings: Vec<KnownId>,
    pub(super) arrived: Vec<KnownId>,
    /// The known ids that the relay did not serve: those of `arrived` among them give no sighting.
    pub(super) unserved: HashSet<EventId>,
    /// Of an audit whose samples passed.
    pub(super) audited: Option<Audited>,
}

impl Claims {
    /// `seed`: one that the relay cannot guess.
    pub(super) fn new(seed: u64, kinds: AskedKinds) -> Claims {
        Claims {
            announced: Arc::default(),
            arrived: Arc::default(),
            have: Haves::of(seed),
            seed,
            kinds,
            asked: false,
            twice: false,
            cut: false,
            needs: Needs::default(),
            audited: None,
            verdict: None,
        }
    }

    pub(super) fn answered(&mut self) {
        self.asked = true;
    }

    /// The need ids `known` of a finished piece; `twice`: another piece can have named one of them.
    pub(super) fn need(&mut self, known: Vec<KnownId>, twice: bool) {
        self.twice |= twice;
        if let Some(audited) = &mut self.audited {
            known.iter().for_each(|k| audited.holds(k.created_at()));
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
        let all = self.announced.iter().chain(self.arrived.iter());
        all.filter(|k| self.checks(k.kind()))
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
        if let Some(audited) = &mut self.audited {
            audited.holds(known.created_at());
        }
        Arc::make_mut(&mut self.arrived).push(known);
    }

    /// A have id. The actor names each one of a session once.
    pub(super) fn have(&mut self, created_at: u64, id: EventId) {
        self.have.offer(created_at, id);
        if let Some(audited) = &mut self.audited {
            audited.have(created_at, id);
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
        let have = std::mem::replace(&mut self.have, Haves::of(self.seed));
        let sampled = Sampled(vec![(SpotKind::Need, samples::random(&known, self.seed))]);
        let named = Named::Announced([Arc::clone(&self.announced), Arc::clone(&self.arrived)]);
        (sampled, have.ids(), named)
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
        self.have = Haves::of(self.seed);
        let mut announced = Arc::unwrap_or_clone(std::mem::take(&mut self.announced));
        let arrived = Arc::unwrap_or_clone(std::mem::take(&mut self.arrived));
        let unserved = std::mem::take(&mut self.needs).unserved;
        let audited = (self.audited.take()).filter(|_| verdict == Verdict::Passed);
        let sightings = if verdict == Verdict::Passed {
            if !unserved.is_empty() {
                announced.retain(|k| !unserved.contains(&k.id()));
            }
            announced
        } else {
            Vec::new()
        };
        let ended = Ended {
            sightings,
            arrived,
            unserved,
            audited,
        };
        Some((verdict, ended))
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

    /// The seconds of them.
    pub(super) fn seconds(&self) -> BTreeSet<u64> {
        match self {
            Named::Returned { ids, .. } => ids.values().copied().collect(),
            Named::Announced(lists) => {
                let ids = lists.iter().flat_map(|l| l.iter());
                ids.map(KnownId::created_at).collect()
            }
        }
    }

    /// Those of `ids`, a short list, that it holds: a session can announce 1,000,000 ids.
    pub(super) fn among(&self, ids: impl IntoIterator<Item = EventId>) -> HashSet<EventId> {
        let mut asked: HashSet<EventId> = ids.into_iter().collect();
        match self {
            Named::Returned { .. } => {
                asked.retain(|id| self.returned(id));
                asked
            }
            Named::Announced(lists) => {
                let ids = lists.iter().flat_map(|l| l.iter()).map(KnownId::id);
                ids.filter(|id| asked.contains(id)).collect()
            }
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
    fn claims(&self, at: u64, kind: Kind) -> bool {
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
#[derive(Debug)]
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

/// The targets of deletion requests that a session asks after its checks (docs/spec/collect.md#spot-checks): those whose
/// request its relay gave first up to `to_ms`.
#[derive(Debug)]
pub(super) struct Targets {
    pub(super) sampled: Sampled,
    pub(super) to_ms: i64,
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
        Arc, Asked, AskedKinds, CheckedId, Claims, IdOutcome, Known, Named, Sampled, Stretch,
        Verdict,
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
    // session cannot go on from says nothing on its own. The ids not served get no sighting at the end, whether the
    // relay announced them or their body came later.
    // Hostile: a relay that serves one id of the 20 and closes. Restricted: kind 1059 among the known ids. Race: a body
    // that came between the sample and its answer is one of those asked after it.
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
            let mut c = Claims::new(3, AskedKinds::default());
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

        // 30 known ids and 10 of kind 1059; 1 of the sample is not served; a body comes; of the 11 asked then 2 are not.
        let keys = fixtures::keys();
        let sealed = |at| fixtures::signed(&keys[0], at, Kind(1059), Vec::new(), String::new());
        let sealed = known(&(1..11).map(sealed).collect::<Vec<_>>());
        let mut c = Claims::new(4, AskedKinds::default());
        c.need([&held[..30], &sealed[..]].concat(), false);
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
        c.hold(held[30]);
        let Asked::More(more) = c.answered_needs(&sampled, &answer(&sample, 1), true) else {
            panic!("one of 20 says too little");
        };
        assert_eq!(more.len(), 11);
        assert!(more.contains(&held[30].id()));
        let sealed: HashSet<EventId> = sealed.iter().map(KnownId::id).collect();
        assert!(more.iter().chain(&sample).all(|id| !sealed.contains(id)));
        let asked = c.more().unwrap();
        assert_eq!(asked.ids(SpotKind::Need), more);
        assert!(c.more().is_none(), "once");
        // The body that came is one of the two.
        let mut last = more.clone();
        let at = last.iter().position(|id| *id == held[30].id()).unwrap();
        last.swap(0, at);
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
        let (verdict, ended) = c.verdict(Status::Ok).unwrap();
        assert_eq!(verdict, Verdict::Passed);
        assert_eq!(ended.sightings.len(), 38, "but for the two announced ones");
        assert!(ended.sightings.iter().all(|k| !want.contains(&k.id())));
        assert_eq!(ended.arrived, [held[30]], "its row goes");
        assert!(ended.unserved.contains(&held[30].id()));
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

    // Property: the need sample is taken from the held need ids and the held arrivals, the have sample from the have
    // ids, both without an id of a restricted kind, of one that the session did not ask or of one at `skip`, though the
    // relay announced it, the have sample also without one of a kind with versions. The end decides once:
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
            let mut c = Claims::new(9, kinds.clone());
            for k in &held[..5] {
                c.need(vec![*k], false);
            }
            for k in &held {
                c.have(k.created_at(), k.id());
            }
            assert!(c.waits());
            c.hold(held[5]);
            let (s, have, named) = c.samples();
            let all: Vec<_> = held.iter().map(|k| (k.created_at(), k.id())).collect();
            assert_eq!(have, all);
            let Named::Announced([need, arrived]) = &named else {
                panic!("a NIP-77 session names what it announced");
            };
            assert_eq!(
                (need.as_slice(), arrived.as_slice()),
                (&held[..5], &held[5..6])
            );
            c.answered();
            let have = super::have_sample(held.iter().map(super::of_map).collect(), kinds, 9);
            let have = have.iter().map(|k| k.id).collect();
            for mut got in [s.ids(SpotKind::Need), have] {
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
            assert_eq!(ended.sightings, sightings, "{status:?}");
            assert_eq!(ended.arrived, vec![held[5]], "{status:?}");
            assert_eq!(ended.unserved, HashSet::new(), "{status:?}");
            assert!(!c.waits());
            assert!(c.verdict(Status::Ok).is_none(), "once");
        }
        // A month with few have ids beside one with many: 20 of it are in the list that the sample is drawn from.
        let mut c = Claims::new(9, AskedKinds::default());
        let (oct, nov) = (1_697_328_000, 1_700_000_000);
        for n in 0..30_030_u64 {
            let mut id = [0; 32];
            id[..8].copy_from_slice(&n.to_be_bytes());
            c.have(if n < 30 { oct } else { nov }, EventId(id));
        }
        let have = c.samples().1;
        assert!(have.iter().filter(|(at, _)| *at == oct).count() >= 20);
        assert!((1_000..=1_040).contains(&have.len()));
        // Asked, and the runner stopped before anybody answered.
        let mut c = Claims::new(9, AskedKinds::default());
        c.need(vec![held[0]], false);
        let _ = c.samples();
        assert_eq!(c.verdict(Status::Ok).unwrap().0, Verdict::Unproved);
        // With provenance `off`: no samples, so an `ok` end proves nothing.
        let mut c = Claims::new(9, AskedKinds::default());
        c.need(vec![held[0]], false);
        c.hold(held[5]);
        let (verdict, ended) = c.verdict(Status::Ok).unwrap();
        assert_eq!(verdict, Verdict::Unproved);
        assert_eq!(ended.sightings, Vec::new());
        assert_eq!(ended.arrived, vec![held[5]]);
        assert_eq!(ended.unserved, HashSet::new());
    }
}
