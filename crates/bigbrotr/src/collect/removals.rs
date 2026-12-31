//! What a session proves of the ids that its relay gave before (docs/spec/collect.md#audit): those that are gone, those
//! that are back, and the horizons below which the relay holds nothing. An audit gives all three, a walk the known ids
//! that its checks found not served, and every session the ids that it found again. The rows wait in the hub for the
//! final row of the session (`Stage::release`), and go out when it stands (`Proved::stands`).

use std::collections::{BTreeMap, HashMap, HashSet};

use bigbrotr_core::doc::TransitionState;
use bigbrotr_core::session::Status;
use bigbrotr_core::{Access, EventId, Kind, RelayId, Window};
use bigbrotr_net::actor::{CheckedId, IdOutcome};
use bigbrotr_store::chain::Item;
use bigbrotr_store::dedupe::first_held;
use bigbrotr_store::writer::{Retention, SessionRow, Transition};
use bigbrotr_store::{Error, Store};

use super::memory::Charge;
use super::scheduler::samples::Known;
use super::spot::{AskedKinds, Targets};

/// An id of a have list: `created_at` and the id.
const HAVE_ID: u64 = 40;
/// A `gone` row that the chain holds.
const ROW: u64 = 72;
const _: () = assert!(size_of::<Transition>() == 72, "ROW is its size");
/// The ids whose kinds and versions one step reads.
const STEP: usize = 10_000;

/// The lost ids of one kind above the horizon of the whole relay, and below every event of the kind that it holds, that
/// make the first horizon of the kind (start value): fewer are holes. One that its author deleted, or that expired, does
/// not count. A relay that drops its notes after a month and keeps its profiles has no horizon of its own, and the rule by
/// which it drops them is no unexplained loss.
const OWN: usize = 10;

/// What the relay of an audit holds in its window.
#[derive(Debug, Default)]
pub(super) struct Holds {
    /// The oldest `created_at` of the ids that both sides have and of its need ids whose body it knew or got.
    pub(super) oldest: Option<u64>,
    /// The same for each kind, of those need ids alone: the record has the others.
    of_kind: BTreeMap<Kind, u64>,
    /// The targets of deletion requests that it served by id, of the window of the audit or not.
    served: Vec<(Kind, u64)>,
    /// The targets of deletion requests that its list leaves out and of which nothing tells whether it holds them.
    untold: HashSet<EventId>,
}

impl Holds {
    /// The relay holds an event of this `created_at`.
    fn holds(&mut self, created_at: u64) {
        let oldest = self.oldest.get_or_insert(created_at);
        *oldest = created_at.min(*oldest);
    }

    /// The relay holds an event of this kind and `created_at` that is no id of both sides.
    fn needs(&mut self, kind: Kind, created_at: u64) {
        self.holds(created_at);
        let oldest = self.of_kind.entry(kind).or_insert(created_at);
        *oldest = created_at.min(*oldest);
    }

    /// With the targets of deletion requests that it served, those of `window` and of the kinds that the audit asked.
    pub(super) fn with_served(mut self, window: Window, kinds: &AskedKinds) -> Holds {
        for (kind, at) in std::mem::take(&mut self.served) {
            if window.contains(at) && kinds.claimed(kind) {
                self.needs(kind, at);
            }
        }
        self
    }
}

/// What the reconciliation of an audit gave, until its final row.
#[derive(Debug, Default)]
pub(super) struct Audited {
    /// The size of its local set.
    pub(super) compared: u64,
    /// The start of the piece that it compared last, and the local ids there.
    last: (u64, u64),
    /// The ids of the local set that the relay no longer lists.
    pub(super) have: Vec<(u64, EventId)>,
    pub(super) held: Holds,
    /// The kinds that it makes claims about.
    pub(super) kinds: AskedKinds,
    /// What `have` takes in RAM.
    charge: Charge,
}

impl Audited {
    pub(super) fn new(charge: Charge, kinds: AskedKinds) -> Audited {
        Audited {
            charge,
            kinds,
            ..Audited::default()
        }
    }

    /// It compared the piece from `t_from` on, with `local` ids of its set.
    pub(super) fn compares(&mut self, t_from: u64, local: u64) {
        self.compared = self.compared.saturating_add(local);
        self.last = (t_from, local);
    }

    /// It covers `claimed` alone. The piece below, its last one, is not shown whole (docs/spec/collect.md#set-proof): what
    /// its set lacks there proves nothing, and was not compared.
    pub(super) fn covers(&mut self, claimed: Window) {
        self.have.retain(|(at, _)| claimed.contains(*at));
        let (t_from, local) = self.last;
        if t_from < claimed.t_from {
            self.compared = self.compared.saturating_sub(local);
        }
    }

    /// The relay holds an event of this `created_at`.
    pub(super) fn holds(&mut self, created_at: u64) {
        self.held.holds(created_at);
    }

    /// The relay holds a need id of this kind and `created_at`.
    pub(super) fn needs(&mut self, kind: Kind, created_at: u64) {
        self.held.needs(kind, created_at);
    }

    pub(super) fn have(&mut self, created_at: u64, id: EventId) {
        let grows = self.have.len() == self.have.capacity();
        self.have.push((created_at, id));
        if grows {
            let n = u64::try_from(self.have.capacity()).unwrap_or(u64::MAX);
            self.charge.set(n.saturating_mul(HAVE_ID));
        }
    }

    /// What `came` of the targets of deletion requests, which are in no sample of its have ids: its list says nothing of
    /// them. The relay holds one that it served, one that it did not serve is gone, and nothing tells of the others.
    /// Returns whether it proves one gone.
    pub(super) fn targets(&mut self, targets: &Targets, came: &[CheckedId]) -> bool {
        let came: HashMap<EventId, IdOutcome> = came.iter().map(|c| (c.id, c.outcome)).collect();
        let asked: HashMap<EventId, &Known> = targets.sampled.all().map(|k| (k.id, k)).collect();
        // One that the record says the relay lost is in no have list, and the relay holds it all the same.
        let served = asked
            .values()
            .filter(|k| came.get(&k.id) == Some(&IdOutcome::Served));
        self.held
            .served
            .extend(served.map(|k| (k.kind, k.created_at)));
        let mut is_gone = false;
        self.have.retain(|(_, id)| {
            if !asked.contains_key(id) && !targets.served.contains(id) {
                return true;
            }
            let outcome = came.get(id);
            let gone = outcome == Some(&IdOutcome::NotServed);
            is_gone |= gone;
            if !gone && outcome != Some(&IdOutcome::Served) {
                self.held.untold.insert(*id);
            }
            gone
        });
        is_gone
    }

    /// The ids of its have list are read, in order: what they prove is a second list.
    pub(super) fn reads(&mut self) {
        self.have.sort_unstable();
        let n = u64::try_from(self.have.capacity()).unwrap_or(u64::MAX);
        self.charge.set(n.saturating_mul(2 * HAVE_ID));
    }

    /// What it `proved`, with its size and the room of the ids that are gone, until their rows go.
    pub(super) fn proves(mut self, proved: Proved) -> Proved {
        self.have = Vec::new();
        let n = u64::try_from(proved.gone.capacity()).unwrap_or(u64::MAX);
        self.charge.set(n.saturating_mul(HAVE_ID));
        Proved {
            compared: self.compared,
            charge: self.charge,
            ..proved
        }
    }
}

/// The relay holds nothing with a `created_at` in `[t_from, t_min)` but of the kinds `skipped`, of which it says
/// nothing; the local set had `n` ids there that the session proves gone. No kind is in two horizons of one session.
#[derive(Debug)]
pub(super) struct Horizon {
    pub(super) t_from: u64,
    pub(super) t_min: u64,
    pub(super) n: u64,
    pub(super) skipped: Vec<(u16, u16)>,
}

/// What the final row of a session says of the ids that its relay gave before.
#[derive(Debug, Default)]
pub(super) struct Proved {
    pub(super) compared: u64,
    /// Its relay did not serve by id some ids of its have list, of the sample or targets of a deletion request. With none
    /// asked, a list of versions alone (`spot::have_sample`), nothing tells a lost id from one that the relay leaves out
    /// of its set.
    pub(super) checked: bool,
    pub(super) gone: Vec<(u64, EventId)>,
    pub(super) back: Vec<(u64, EventId)>,
    pub(super) horizons: Vec<Horizon>,
    /// With an end that stands every target of a deletion request that its relay gave first up to this time is asked: one of
    /// them is back, and another end writes no row of it (docs/spec/collect.md#spot-checks).
    pub(super) asked_to_ms: Option<i64>,
    /// What `gone` takes in RAM, and then its rows.
    pub(super) charge: Charge,
}

impl Proved {
    /// Whether what a session proved goes with its end `status`. What a check of a walk proved stands, whatever stopped the
    /// walk after it; a comparison of sets, `by_set`, says nothing before its end.
    pub(super) fn stands(by_set: bool, status: Status) -> bool {
        match status {
            Status::Ok => true,
            Status::Violation | Status::Inconsistent => false,
            _ => !by_set,
        }
    }

    /// The rows beside the final row `row`, with the ids that are gone from its window, at `at_ms`: its start, or that of the first
    /// session that it goes on for, as the relay said what it holds after that (docs/spec/data.md#transitions). One at a
    /// time, as an item takes seven times the room of its id. With them the room of those that the chain holds until the
    /// record has them.
    pub(super) fn rows(
        self,
        row: &SessionRow,
        at_ms: i64,
    ) -> (impl Iterator<Item = Item> + use<>, Charge) {
        let (session, relay, access) = (row.id, row.relay, row.access);
        // A clock that was set back puts no end before the start.
        let ended_ms = row.ended_ms.max(at_ms);
        let transition = move |(created_at, id), state| {
            Item::Transition(Transition {
                created_at,
                id,
                relay,
                at_ms,
                ended_ms,
                state,
                session,
            })
        };
        let mut of = self;
        let window = Window {
            t_from: row.t_from,
            t_to: row.t_to,
        };
        // The check of a stretch that the walk does not claim proves nothing.
        of.gone.retain(|(at, _)| window.contains(*at));
        let mut room = of.charge;
        room.set(u64::try_from(of.gone.len()).map_or(u64::MAX, |n| n.saturating_mul(ROW)));
        let gone = of.gone.into_iter();
        let gone = gone.map(move |id| transition(id, TransitionState::Gone));
        let back = of.back.into_iter();
        let horizons = of.horizons.into_iter().map(move |h| {
            Item::Retention(Retention {
                relay,
                at_ms,
                ended_ms,
                session,
                access,
                t_from: h.t_from,
                t_min: h.t_min,
                n: h.n,
                skipped: h.skipped,
            })
        });
        let back = back.map(move |id| transition(id, TransitionState::Back));
        (gone.chain(back).chain(horizons), room)
    }
}

/// What an `ok` audit of `window` proves gone (docs/spec/collect.md#audit), by the rule of
/// docs/spec/data.md#silence: `have` are the ids that the relay no longer lists, and `held` is what it holds. An id
/// below the oldest event that the relay holds there is below a horizon, for all kinds together or for its kind alone;
/// any other one is gone from a range that the relay serves.
pub(super) async fn gone(
    store: &Store,
    relay: RelayId,
    window: Window,
    have: &[(u64, EventId)],
    held: Holds,
    (access, kinds, ended_ms): (Access, &AskedKinds, i64),
) -> Result<Proved, Error> {
    let held = held.with_served(window, kinds);
    let mut lost: BTreeMap<Kind, Vec<(u64, EventId)>> = BTreeMap::new();
    for ids in have.chunks(STEP) {
        let mut given = store.given_by(relay, ids, i64::MAX, access).await?;
        given.retain(|(.., kind)| !kind.is_restricted() && kinds.claimed(*kind));
        let versions = given.iter().filter(|(.., kind)| kind.has_versions());
        let versions: Vec<(u64, EventId)> = versions.map(|&(at, id, _)| (at, id)).collect();
        let newest = store.newest_versions(&versions).await?;
        given.retain(|(_, id, kind)| !kind.has_versions() || newest.contains(id));
        for (created_at, id, kind) in given {
            lost.entry(kind).or_default().push((created_at, id));
        }
    }
    let mut proved = Proved::default();
    let whole = held.oldest.unwrap_or(window.t_to).min(window.t_to);
    lost.values_mut().for_each(|ids| ids.sort_unstable());
    let of = (relay, access);
    let of_kinds = horizons_of_kinds(
        store,
        of,
        (whole, window.t_to),
        have,
        &held,
        &lost,
        ended_ms,
    );
    let of_kinds = of_kinds.await?;
    let mut skipped = kinds.not_claimed();
    let mut below = 0;
    for (kind, ids) in lost {
        let own = of_kinds.get(&kind);
        let n = under(&ids, *own.unwrap_or(&whole));
        if let Some(t_min) = own {
            proved.horizons.push(Horizon {
                t_from: window.t_from,
                t_min: *t_min,
                n: count(n),
                skipped: all_but(kind),
            });
            skipped.push((kind.0, kind.0));
        } else {
            below += n;
        }
        proved.gone.extend_from_slice(&ids[n..]);
    }
    if below > 0 {
        proved.horizons.push(Horizon {
            t_from: window.t_from,
            t_min: whole,
            n: count(below),
            skipped: closed(skipped),
        });
    }
    Ok(proved)
}

/// The kinds of `lost` that `relay` drops sooner than the rest, each with the oldest `created_at` that it holds of the kind
/// from `whole` on, where all that it holds starts; the end with none (docs/spec/data.md#transitions, "The horizon of a
/// kind"). The ids that an earlier audit proved gone count too: a relay that drops a kind loses a few of it a day.
async fn horizons_of_kinds(
    store: &Store,
    (relay, access): (RelayId, Access),
    (whole, end): (u64, u64),
    have: &[(u64, EventId)],
    held: &Holds,
    lost: &BTreeMap<Kind, Vec<(u64, EventId)>>,
    ended_ms: i64,
) -> Result<BTreeMap<Kind, u64>, Error> {
    let above = lost.iter().filter(|(_, ids)| under(ids, whole) < ids.len());
    let kinds: Vec<Kind> = above.map(|(kind, _)| *kind).collect();
    let mut found = BTreeMap::new();
    if kinds.is_empty() {
        return Ok(found);
    }
    let goes_on = store.kinds_with_a_horizon(relay).await?;
    // One of which nothing tells is not where the kind starts: the relay can have dropped it with the others.
    let is_gone =
        |id: &(u64, EventId)| have.binary_search(id).is_ok() || held.untold.contains(&id.1);
    for (kind, first) in first_held(store, (relay, access), (whole, end), &kinds, is_gone).await? {
        let t_min = first.at.into_iter().chain(held.of_kind.get(&kind).copied());
        let t_min = t_min.min().unwrap_or(end);
        let ids = &lost[&kind];
        let mut gone = ids[under(ids, whole)..under(ids, t_min)].to_vec();
        if gone.is_empty() {
            continue;
        }
        gone.extend_from_slice(&first.lost[..under(&first.lost, t_min)]);
        let needed = if goes_on.contains(&kind) { 1 } else { OWN };
        if gone.len() >= needed
            && store.unexplained(relay, &gone, ended_ms, needed).await? >= needed
        {
            found.insert(kind, t_min);
        }
    }
    Ok(found)
}

/// How many of `ids`, sorted, are below `t_min`.
fn under(ids: &[(u64, EventId)], t_min: u64) -> usize {
    ids.partition_point(|(at, _)| *at < t_min)
}

/// The runs of every kind but `kind`.
fn all_but(Kind(kind): Kind) -> Vec<(u16, u16)> {
    let below = kind.checked_sub(1).map(|last| (0, last));
    let above = kind.checked_add(1).map(|first| (first, u16::MAX));
    below.into_iter().chain(above).collect()
}

/// The runs in order, those that touch as one: `retention.kind` reads from their gap the one kind that they leave out.
fn closed(mut runs: Vec<(u16, u16)>) -> Vec<(u16, u16)> {
    runs.sort_unstable();
    let mut all: Vec<(u16, u16)> = Vec::new();
    for (first, last) in runs {
        match all.last_mut() {
            Some((_, end)) if end.checked_add(1) == Some(first) => *end = last,
            _ => all.push((first, last)),
        }
    }
    all
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: when each other kind that an audit asked has a horizon of its own, the row of the whole relay leaves out
    // every kind but one, as two runs with that kind between them, and touching runs are one: the column `kind` of
    // `retention` names it by the end of the first run. Source of truth: the runs by hand, for a session of the kinds 1
    // and 7.
    #[test]
    fn runs_that_touch_are_one() {
        let kinds = AskedKinds {
            asked: Some(vec![1, 7]),
            skipped: Vec::new(),
        };
        let mut skipped = kinds.not_claimed();
        skipped.push((1, 1));
        assert_eq!(closed(skipped), [(0, 6), (8, u16::MAX)]);
        assert_eq!(closed(all_but(Kind(0))), [(1, u16::MAX)]);
        assert_eq!(closed(Vec::new()), []);
    }
}
