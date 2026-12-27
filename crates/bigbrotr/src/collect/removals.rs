//! What an `ok` session proves of the ids that its relay gave before (docs/spec/collect.md#audit): those that are gone,
//! those that are back, and the horizons below which the relay holds nothing. An audit gives all three, a walk the
//! known ids that its checks found not served, and every session the ids that it found again. The rows wait in the hub
//! for the final row of the session, and none goes out beside another end than `ok` (`Stage::release`).

use std::collections::BTreeMap;

use bigbrotr_core::doc::TransitionState;
use bigbrotr_core::session::Status;
use bigbrotr_core::{Access, EventId, Kind, RelayId, Window};
use bigbrotr_store::chain::Item;
use bigbrotr_store::dedupe::{KnownId, relay_ids};
use bigbrotr_store::writer::{Retention, SessionRow, Transition};
use bigbrotr_store::{Error, Store};

use super::history::read_spans;
use super::memory::Charge;
use super::spot::AskedKinds;

/// An id of a have list: `created_at` and the id.
const HAVE_ID: u64 = 40;
/// The ids whose kinds and versions one step reads.
const STEP: usize = 10_000;

/// The lost ids of one kind above the horizon of the whole relay, and below every event of the kind that it holds, that
/// make a horizon of the kind (start value): fewer are holes. A relay that drops its notes after a month and keeps its
/// profiles has no horizon of its own, and the rule by which it drops them is no unexplained loss.
const OWN: usize = 10;

/// What the relay of an audit holds in its window.
#[derive(Debug, Default)]
pub(super) struct Holds {
    /// The oldest `created_at` of the ids that both sides have and of its need ids whose body is here.
    pub(super) oldest: Option<u64>,
    /// The same for each kind, of those need ids alone: the record has the others.
    of_kind: BTreeMap<Kind, u64>,
}

/// What the reconciliation of an audit gave, until its final row.
#[derive(Debug, Default)]
pub(super) struct Audited {
    /// The size of its local set.
    pub(super) compared: u64,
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

    /// The relay holds an event of this `created_at`.
    pub(super) fn holds(&mut self, created_at: u64) {
        let oldest = self.held.oldest.get_or_insert(created_at);
        *oldest = created_at.min(*oldest);
    }

    /// The relay holds the need id `known`.
    pub(super) fn needs(&mut self, known: &KnownId) {
        let at = known.created_at();
        self.holds(at);
        let oldest = self.held.of_kind.entry(known.kind()).or_insert(at);
        *oldest = at.min(*oldest);
    }

    pub(super) fn have(&mut self, created_at: u64, id: EventId) {
        let grows = self.have.len() == self.have.capacity();
        self.have.push((created_at, id));
        if grows {
            let n = u64::try_from(self.have.capacity()).unwrap_or(u64::MAX);
            self.charge.set(n.saturating_mul(HAVE_ID));
        }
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
    /// Its relay did not serve by id some ids of its have list. With none asked, a list of versions alone
    /// (`spot::have_sample`), nothing tells a lost id from one that the relay leaves out of its set.
    pub(super) checked: bool,
    pub(super) gone: Vec<(u64, EventId)>,
    pub(super) back: Vec<(u64, EventId)>,
    pub(super) horizons: Vec<Horizon>,
    /// What `gone` takes in RAM.
    pub(super) charge: Charge,
}

impl Proved {
    /// The rows beside the final row `row`: none but of an `ok` session. One at a time, as a row takes seven times the
    /// room of its id.
    pub(super) fn rows(self, row: &SessionRow) -> impl Iterator<Item = Item> + use<> {
        let (session, relay, at_ms, access) = (row.id, row.relay, row.ended_ms, row.access);
        let transition = move |(created_at, id), state| {
            Item::Transition(Transition {
                created_at,
                id,
                relay,
                at_ms,
                state,
                session,
            })
        };
        let of = if row.status == Status::Ok {
            self
        } else {
            Proved::default()
        };
        let room = of.charge;
        let gone = of.gone.into_iter().map(move |id| {
            // The room of the list goes back with the list.
            let _ = &room;
            transition(id, TransitionState::Gone)
        });
        let back = of.back.into_iter();
        let horizons = of.horizons.into_iter().map(move |h| {
            Item::Retention(Retention {
                relay,
                at_ms,
                session,
                access,
                t_from: h.t_from,
                t_min: h.t_min,
                n: h.n,
                skipped: h.skipped,
            })
        });
        gone.chain(back.map(move |id| transition(id, TransitionState::Back)))
            .chain(horizons)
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
    held: &Holds,
    (access, kinds): (Access, &AskedKinds),
) -> Result<Proved, Error> {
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
    let mut skipped = kinds.not_claimed();
    let mut below = 0;
    for (kind, mut ids) in lost {
        ids.sort_unstable();
        let under = |t_min: u64| ids.partition_point(|(at, _)| *at < t_min);
        let mut n = under(whole);
        if ids.len() - n >= OWN {
            let t_min = oldest_held(store, relay, window, have, kind).await?;
            let t_min = held.of_kind.get(&kind).map_or(t_min, |at| t_min.min(*at));
            if under(t_min) >= n + OWN {
                n = under(t_min);
                proved.horizons.push(Horizon {
                    t_from: window.t_from,
                    t_min,
                    n: count(n),
                    skipped: all_but(kind),
                });
                skipped.push((kind.0, kind.0));
                proved.gone.extend_from_slice(&ids[n..]);
                continue;
            }
        }
        below += n;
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

/// The oldest `created_at` of the events of `kind` that the record says `relay` holds in `window`, but for `have`,
/// sorted; the end of the window with none. It reads up to that event, so one read for a kind that the relay keeps.
async fn oldest_held(
    store: &Store,
    relay: RelayId,
    window: Window,
    have: &[(u64, EventId)],
    kind: Kind,
) -> Result<u64, Error> {
    for span in read_spans(window) {
        let read = (span.t_from, span.t_to);
        let of_kind = relay_ids(store, read, relay, Some(&[kind]), usize::MAX).await?;
        let mut ids = of_kind.ids.into_iter();
        if let Some((at, _)) = ids.find(|id| have.binary_search(id).is_err()) {
            return Ok(at);
        }
    }
    Ok(window.t_to)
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
