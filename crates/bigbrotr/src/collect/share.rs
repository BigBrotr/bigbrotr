//! The collect share while collect runs (docs/spec/flow.md#sizes-follow): what its connections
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
use crate::config::{Collect, CollectShare, Demand, SOCKET};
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
    /// goes with its holder: an epoch, a request, a session, a half of the map. The connections whose memory a queue has
    /// not given back are not in `most`, so live gets them at a later read.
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
        match self.above().div_ceil(SOCKET) {
            0 => sizes,
            held => Collect {
                most: sizes.sockets().saturating_sub(held),
                ..sizes
            },
        }
    }

    /// The bytes that the queues hold above their sizes. Not the dedupe map, whose half can stay for hours, nor the cold
    /// rows: an eighth of the difference each.
    fn above(&self) -> u64 {
        let pool = |kind| self.pool.in_use(kind).saturating_sub(self.pool.size(kind));
        pool(PoolKind::Live)
            .saturating_add(pool(PoolKind::History))
            .saturating_add(self.lists.above())
            .saturating_add(self.account.above())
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::collect::memory::READING;
    use crate::config::{Connections, part_for};

    // Property (#2955): a registry that jumps from 100 to 2,500 relays opens no connection whose memory a queue still
    // holds: with the pools and the lists full, the connections and what the queues hold stay inside what the share has
    // for both, and one connection more would not. Each queue that lets go gives live its places, and with nothing held
    // live has all of them. Race: the jump comes while every byte is held. Source of truth:
    // docs/spec/flow.md#sizes-follow, the sum by hand.
    #[test]
    fn a_jump_opens_what_the_queues_gave_back() {
        let of = CollectShare {
            bytes: part_for(3_000),
            bandwidth: Some(5_000_000),
            connections: Connections::Auto,
        };
        let first = of.split(Demand::of(100));
        let pools = (Pool::new(0, 0, 0), ListRoom::of_rest(0));
        let share = Share::new(of, first, pools);
        let live = share.pool.try_take(PoolKind::Live, first.live_bytes);
        let history = share.pool.try_take_past_credit(first.history_cap);
        // Readings without lists, until no room is left.
        let mut lists: Vec<_> = std::iter::from_fn(|| share.account.charge(false)).collect();
        let held = first.lists / READING * READING;
        let mut permits = vec![history.unwrap(), live.unwrap()];
        let jump = Demand {
            live_held: 100,
            ..Demand::of(2_500)
        };
        let sizes = of.split(jump);
        // Each queue with what it held at first: it can fill its new size again.
        let mut queues = [
            (sizes.history_cap, first.history_cap),
            (sizes.live_bytes, first.live_bytes),
            (sizes.lists, held),
        ];
        let room = sizes.sockets() * SOCKET + queues.iter().map(|(size, _)| size).sum::<u64>();
        let mut open = 0;
        for queue in 0..3 {
            let now = share.follow(jump).live_beside(0);
            let held: u64 = queues.iter().map(|(size, held)| size.max(held)).sum();
            assert!(now > open && now * SOCKET + held <= room, "{queue}: {now}");
            assert!((now + 1) * SOCKET + held > room, "{queue}: {now}");
            open = now;
            queues[queue].1 = 0;
            match permits.is_empty() {
                true => lists.clear(),
                false => drop(permits.remove(0)),
            }
        }
        assert_eq!(share.follow(jump), sizes);
    }
}
