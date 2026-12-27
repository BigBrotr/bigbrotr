//! What an `ok` session proves of the ids that its relay gave before (docs/spec/collect.md#audit): those that are gone,
//! those that are back, and the horizon below which the relay holds nothing. An audit gives all three, a walk the known
//! ids that its checks found not served, and every session the ids that it found again. The rows wait in the hub for
//! the final row of the session, and none goes out beside another end than `ok` (`Stage::release`).

use bigbrotr_core::doc::TransitionState;
use bigbrotr_core::session::Status;
use bigbrotr_core::{EventId, RelayId, Window};
use bigbrotr_store::chain::Item;
use bigbrotr_store::writer::{Retention, SessionRow, Transition};
use bigbrotr_store::{Error, Store};

use super::memory::Charge;
use super::spot::AskedKinds;

/// An id of a have list: `created_at` and the id.
const HAVE_ID: u64 = 40;
/// The ids whose kinds and versions one step reads.
const STEP: usize = 10_000;

/// What the reconciliation of an audit gave, until its final row.
#[derive(Debug, Default)]
pub(super) struct Audited {
    /// The size of its local set.
    pub(super) compared: u64,
    /// The ids of the local set that the relay no longer lists.
    pub(super) have: Vec<(u64, EventId)>,
    /// The oldest `created_at` that the relay holds in the window, of the ids that both sides have and of its need ids
    /// whose body is here.
    pub(super) oldest: Option<u64>,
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
        self.oldest = Some(self.oldest.map_or(created_at, |o| o.min(created_at)));
    }

    pub(super) fn have(&mut self, ids: impl IntoIterator<Item = (u64, EventId)>) {
        self.have.extend(ids);
        let n = u64::try_from(self.have.capacity()).unwrap_or(u64::MAX);
        self.charge.set(n.saturating_mul(HAVE_ID));
    }
}

/// The relay holds nothing with a `created_at` in `[t_from, t_min)`, where the local set had `n` ids that a session can
/// prove gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Horizon {
    pub(super) t_from: u64,
    pub(super) t_min: u64,
    pub(super) n: u64,
}

/// What the final row of a session says of the ids that its relay gave before.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Proved {
    pub(super) compared: u64,
    pub(super) gone: Vec<(u64, EventId)>,
    pub(super) back: Vec<(u64, EventId)>,
    pub(super) horizon: Option<Horizon>,
}

impl Proved {
    /// The rows beside the final row `row`: none but of an `ok` session.
    pub(super) fn rows(self, row: &SessionRow) -> Vec<Item> {
        if row.status != Status::Ok {
            return Vec::new();
        }
        let of = |state| {
            move |(created_at, id)| {
                Item::Transition(Transition {
                    created_at,
                    id,
                    relay: row.relay,
                    at_ms: row.ended_ms,
                    state,
                    session: row.id,
                })
            }
        };
        let mut rows: Vec<Item> = (self.gone.into_iter())
            .map(of(TransitionState::Gone))
            .collect();
        rows.extend(self.back.into_iter().map(of(TransitionState::Back)));
        rows.extend(self.horizon.map(|h| {
            Item::Retention(Retention {
                relay: row.relay,
                at_ms: row.ended_ms,
                session: row.id,
                access: row.access,
                t_from: h.t_from,
                t_min: h.t_min,
                n: h.n,
            })
        }));
        rows
    }
}

/// What an `ok` audit of `window` proves gone (docs/spec/collect.md#audit), by the rule of
/// docs/spec/data.md#silence: `have` are the ids that the relay no longer lists, and `oldest` is the oldest `created_at` that
/// it holds there, `None` when it holds nothing. An id at or above that second is gone from a range that the relay
/// serves; those below it are one horizon, when one of them can be proven gone: a replaced version alone shows none.
pub(super) async fn gone(
    store: &Store,
    relay: RelayId,
    window: Window,
    have: &[(u64, EventId)],
    oldest: Option<u64>,
    kinds: &AskedKinds,
) -> Result<Proved, Error> {
    let t_min = oldest.unwrap_or(window.t_to).min(window.t_to);
    let mut proved = Proved::default();
    let (mut n, mut is_proven) = (0, false);
    for ids in have.chunks(STEP) {
        let (mut versions, mut gone) = (Vec::new(), Vec::new());
        for (created_at, id, kind) in store.given_by(relay, ids, i64::MAX).await? {
            if kind.is_restricted() || !kinds.claimed(kind) {
                continue;
            }
            let below = created_at < t_min;
            n += u64::from(below);
            match (kind.has_versions(), below) {
                (true, true) if is_proven => {}
                (true, _) => versions.push((created_at, id)),
                (false, true) => is_proven = true,
                (false, false) => gone.push((created_at, id)),
            }
        }
        let newest = store.newest_versions(&versions).await?;
        versions.retain(|(_, id)| newest.contains(id));
        is_proven |= versions.iter().any(|(at, _)| *at < t_min);
        gone.extend(versions.into_iter().filter(|(at, _)| *at >= t_min));
        proved.gone.append(&mut gone);
    }
    proved.horizon = is_proven.then_some(Horizon {
        t_from: window.t_from,
        t_min,
        n,
    });
    Ok(proved)
}
