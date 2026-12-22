//! The live budget (docs/spec/collect.md#relays, "The live budget. No rotation"): which of the relays that collect
//! reads hold a live socket, and why each other one does not. Pure: the history runner gives it what it knows of the
//! relays at each read of the registry, and starts and stops the live parts that it says.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::IpAddr;

use bigbrotr_core::RelayId;

use crate::config::{self, HISTORY_FLOOR};

/// The sockets of the collect share (docs/spec/flow.md#permits, "Sockets are computed"), as `config check` prints
/// them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Sockets {
    pub(super) live: usize,
    pub(super) history: usize,
}

impl Sockets {
    pub(super) fn of(share: &config::Collect) -> Sockets {
        let count = |n| usize::try_from(n).unwrap_or(usize::MAX);
        Sockets {
            live: count(share.live),
            history: count(share.history_pool),
        }
    }

    /// The live budget and the history pool with `relays` active relays. The configuration counts the relays of the
    /// file or of the seed list; when the registry has more, live takes sockets of the history pool down to its floor,
    /// and both together stay what the share holds.
    pub(super) fn split(self, relays: usize) -> Sockets {
        let all = self.live.saturating_add(self.history);
        let floor = usize::try_from(HISTORY_FLOOR).unwrap_or(usize::MAX);
        let live = relays.min(all.saturating_sub(floor)).max(self.live);
        Sockets {
            live,
            history: self.history.min(all - live),
        }
    }
}

/// What the placement knows of a relay with regard to live sockets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Standing {
    /// It holds a live place: its live socket is on this address, or was at its last connection. `None`: no address
    /// that a cap holds (it has not connected yet, a CDN, a proxy).
    Live(Option<IpAddr>),
    /// No dial of this run said that its addresses are full.
    Free,
    /// Its dial found no live place on any of its addresses, which are these; none while they are looked up.
    Full(Vec<IpAddr>),
}

/// A relay that collect reads now.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Candidate {
    pub(super) relay: RelayId,
    pub(super) standing: Standing,
    /// Its share of the last 7 days (`flow::Shares::week`); 0 with no sample.
    pub(super) alone: f64,
    /// Its line in the seed list.
    pub(super) seed: Option<usize>,
}

/// Why a relay has socket state `revisit`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reason {
    /// The collect share holds no more live sockets.
    LiveBudget,
    /// Each of its addresses has all its live sockets: more memory gives it none.
    AddressCap,
}

impl Reason {
    /// The words of docs/spec/collect.md#relays, rule 3.
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Reason::LiveBudget => "live budget",
            Reason::AddressCap => "address cap",
        }
    }
}

/// The relays with a live place, and the others, each with its reason.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Placement {
    pub(super) live: BTreeSet<RelayId>,
    pub(super) revisit: BTreeMap<RelayId, Reason>,
}

/// The placement of `candidates` with at most `budget` live sockets in all and `per_address` on one address. A relay
/// that holds a place keeps it, whatever comes, also past a budget that a new start made smaller. A free place goes to
/// the highest `alone`, then in the order of the seed list, relays outside it last, then by relay id. A relay whose
/// addresses are all full takes none, so the next one gets it.
pub(super) fn place(candidates: &[Candidate], budget: usize, per_address: usize) -> Placement {
    let mut placed = Placement::default();
    let mut on: HashMap<IpAddr, usize> = HashMap::new();
    let mut waits = Vec::new();
    for c in candidates {
        match &c.standing {
            Standing::Live(address) => {
                placed.live.insert(c.relay);
                if let Some(a) = address {
                    *on.entry(*a).or_default() += 1;
                }
            }
            Standing::Free | Standing::Full(_) => waits.push(c),
        }
    }
    let line = |c: &Candidate| c.seed.unwrap_or(usize::MAX);
    waits.sort_by(|a, b| {
        b.alone
            .total_cmp(&a.alone)
            .then_with(|| line(a).cmp(&line(b)))
            .then_with(|| a.relay.cmp(&b.relay))
    });
    for c in waits {
        let room = match &c.standing {
            Standing::Full(addresses) => {
                let free = |a: &&IpAddr| on.get(*a).copied().unwrap_or(0) < per_address;
                let Some(a) = addresses.iter().find(free) else {
                    placed.revisit.insert(c.relay, Reason::AddressCap);
                    continue;
                };
                Some(*a)
            }
            Standing::Live(_) | Standing::Free => None,
        };
        if placed.live.len() >= budget {
            placed.revisit.insert(c.relay, Reason::LiveBudget);
            continue;
        }
        placed.live.insert(c.relay);
        if let Some(a) = room {
            *on.entry(a).or_default() += 1;
        }
    }
    placed
}
