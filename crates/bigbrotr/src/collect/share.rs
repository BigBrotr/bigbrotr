//! The collect share while collect runs (docs/spec/flow.md#permits, "The sizes follow the relays"): what its connections
//! leave goes to the queues, and the number of connections follows the relays that collect has found. `Share::follow` is
//! the one place that gives each of them its size, from the numbers of `config::CollectShare::split`.

use std::sync::{Arc, RwLock};

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_net::neg::ListRoom;
use bigbrotr_store::chain::Quota;
use bigbrotr_store::dedupe::Recent;
use tokio::sync::watch;

use super::admit::{SharedMap, write_map};
use super::memory::Account;
use crate::config::{Collect, CollectShare, Demand};
use crate::status::stages::Sizes;

/// The parts that hold the memory of collect, for one run of the role. Clones share them.
#[derive(Clone)]
pub(super) struct Share {
    of: CollectShare,
    /// The pools of the actors, and the room of their NIP-77 lists: those of the process.
    pub(super) pool: Pool,
    pub(super) lists: ListRoom,
    /// The register of the governor's credit: a history pool that no actor takes from (`flow::Steer::wanted`).
    pub(super) wanted: Pool,
    pub(super) map: SharedMap,
    pub(super) account: Account,
    /// Of each lane.
    pub(super) cold_quota: Quota,
    pub(super) cold_per_relay: Quota,
    now: watch::Sender<Collect>,
}

impl Share {
    /// The parts at `sizes`, those of the relays that the file or the seed list names: the first read of the registry
    /// comes before any actor starts.
    pub(super) fn new(of: CollectShare, sizes: Collect, (pool, lists): (Pool, ListRoom)) -> Share {
        let share = Share {
            of,
            wanted: Pool::new(0, pool.size(PoolKind::History), 0),
            pool,
            lists,
            map: Arc::new(RwLock::new(Recent::new(sizes.map_bytes))),
            account: Account::new(sizes.lists),
            cold_quota: Quota::new(sizes.cold_total / 2),
            cold_per_relay: Quota::new(sizes.cold_per_relay),
            now: watch::Sender::new(sizes),
        };
        // The pools can have the sizes of the run before a pause.
        share.resize(&sizes);
        share
    }

    /// The connections for `relays`; each part takes the size that they leave. What a part holds above a smaller size
    /// goes with its holder: an epoch, a request, a session, a half of the map.
    pub(super) fn follow(&self, relays: Demand) -> Collect {
        let sizes = self.of.split(relays);
        if self
            .now
            .send_if_modified(|now| std::mem::replace(now, sizes) != sizes)
        {
            self.resize(&sizes);
            tracing::debug!(
                relays = relays.live,
                live = sizes.live,
                history = sizes.history_pool,
                "the connections follow the relays"
            );
        }
        sizes
    }

    /// The sizes of now, as the row of the governor says them (docs/spec/flow.md#status).
    pub(super) fn sizes(&self) -> Sizes {
        let now = self.now.borrow();
        let count = |n| u32::try_from(n).unwrap_or(u32::MAX);
        Sizes {
            live_connections: count(now.live),
            history_connections: count(now.history_pool),
            live_pool_bytes: now.live_bytes,
            cold_quota_bytes: now.cold_total,
            cold_per_relay_bytes: now.cold_per_relay,
        }
    }

    fn resize(&self, sizes: &Collect) {
        self.pool.resize(sizes.live_bytes, sizes.history_cap);
        self.wanted.resize(0, sizes.history_cap);
        self.lists.resize(sizes.rest);
        write_map(&self.map).resize(sizes.map_bytes);
        self.account.resize(sizes.lists);
        self.cold_quota.set(sizes.cold_total / 2);
        self.cold_per_relay.set(sizes.cold_per_relay);
    }
}
