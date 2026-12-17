//! The flow control of collect (docs/spec/flow.md#permits, docs/spec/flow.md#governor,
//! docs/spec/flow.md#cold-quota): the byte pools that `Derived` sizes, the governor loop on a store of its own, and the
//! steering of the actors by what it decides and by the cold bytes of the writer. Three rules meet here:
//!
//! - the history pool gives a permit only up to the governor's credit, and to none while the cold total holds; the
//!   governor's value stays meanwhile, so history does not climb from 0 again after the hold;
//! - a relay with `COLD_PER_RELAY` bytes in the cold buffers is not read until they go out;
//! - the live state of the governor closes the live subscriptions: every one at `closed`, the relays above the
//!   sole-source value at `sole_closed`; each opens again, with its gap asked as `req`, when the state allows it.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use bigbrotr_core::RelayId;
use bigbrotr_core::permit::{Credit, Pool};
use bigbrotr_net::actor::{Handle, LiveSub};
use bigbrotr_store::governor::{self, Clock, Governor, Live};
use bigbrotr_store::writer::{Ack, ColdBytes};
use bigbrotr_store::{Error, Store, disk};
use tokio::sync::{mpsc, watch};

use crate::config::{self, Derived};

/// `SoleSourceHigh` (docs/spec/flow.md#alerts): a relay that gave more than this share of the new bodies of the last
/// 24 h closes its live subscription first past the history guard (start value).
pub(super) const SOLE_SOURCE_HIGH: f64 = 0.25;
/// The share of a relay is counted in buckets of this many milliseconds, over `SHARE_BUCKETS` of them.
const SHARE_BUCKET_MS: i64 = 3_600_000;
const SHARE_BUCKETS: usize = 24;
/// The chain times of acknowledged epochs that wait for the next governor tick; past it a time is dropped, never
/// waited for (the governor takes the median of a tick).
const CHAIN_TIMES: usize = 64;

/// The three pools of collect: live and the message pool at their size, history at the cap, its credit 0 until the
/// governor raises it (docs/spec/flow.md#permits).
pub(super) fn pools(d: &Derived) -> Pool {
    Pool::new(
        d.collect.live_bytes,
        d.collect.history_cap,
        config::MESSAGE_POOL,
    )
}

/// The governor's limits from the configuration: the cap of the history pool, `disk_free_min` and
/// `transfer_per_month` (0: no limit).
pub(super) fn limits(d: &Derived, disk_free_min: config::DiskFreeMin) -> governor::Limits {
    governor::Limits {
        max: d.collect.history_cap,
        disk_free_min: match disk_free_min {
            config::DiskFreeMin::Auto => disk::DiskFreeMin::Auto,
            config::DiskFreeMin::Bytes(b) => disk::DiskFreeMin::Bytes(b),
            config::DiskFreeMin::Percent(p) => disk::DiskFreeMin::Percent(p),
        },
        transfer_per_month: d.transfer_per_month.unwrap_or(0),
    }
}

/// The new bodies that each relay gave, in hourly buckets over the last 24 h (`relay_status.sole_source`,
/// docs/spec/flow.md#governor). A body is counted for the relay whose copy made it new, once: every later copy of it
/// is known. The admission stage counts; the flow reads. Clones share the counts.
#[derive(Clone, Default)]
pub(super) struct Shares(Arc<Mutex<VecDeque<Bucket>>>);

/// One hour of `Shares`: its number since 1970, and the new bodies of each relay in it.
type Bucket = (i64, HashMap<RelayId, u64>);

impl Shares {
    /// `relay` gave a new body at `now_ms`.
    pub(super) fn new_body(&self, relay: RelayId, now_ms: i64) {
        let bucket = now_ms.div_euclid(SHARE_BUCKET_MS);
        let mut buckets = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if buckets.back().is_none_or(|(b, _)| *b < bucket) {
            buckets.push_back((bucket, HashMap::new()));
        }
        if let Some((_, counts)) = buckets.back_mut() {
            *counts.entry(relay).or_default() += 1;
        }
        while buckets.len() > SHARE_BUCKETS {
            buckets.pop_front();
        }
    }

    /// The relays whose share of the new bodies of the 24 h before `now_ms` is above `share`.
    pub(super) fn above(&self, share: f64, now_ms: i64) -> HashSet<RelayId> {
        let first = now_ms.div_euclid(SHARE_BUCKET_MS) - i64::try_from(SHARE_BUCKETS).unwrap_or(0);
        let buckets = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut sums: HashMap<RelayId, u64> = HashMap::new();
        for (_, counts) in buckets.iter().filter(|(b, _)| *b > first) {
            for (relay, n) in counts {
                *sums.entry(*relay).or_default() += n;
            }
        }
        let total: u64 = sums.values().sum();
        sums.into_iter()
            .filter(|&(_, n)| ratio(n, total) > share)
            .map(|(relay, _)| relay)
            .collect()
    }
}

// The lint guards against a silent cut; a share needs a float, and its last bits change no comparison.
#[allow(clippy::as_conversions)]
fn ratio(a: u64, b: u64) -> f64 {
    if b == 0 { 0.0 } else { a as f64 / b as f64 }
}

/// What collect asks of its actors and of the history pool, kept so that each order goes out once, at its change.
pub(super) struct Steer {
    /// The credit of the history pool of the actors.
    pub(super) credit: Credit,
    /// The credit that the governor sets: a register outside the pool, so that a cold hold sets the pool to 0 while
    /// the governor's value stays (docs/spec/flow.md#cold-quota, item 1).
    pub(super) wanted: Credit,
    pub(super) actors: Arc<BTreeMap<RelayId, Handle>>,
    pub(super) shares: Shares,
    /// The relays whose reads wait for their cold rows, and those whose live subscription is closed.
    held: HashSet<RelayId>,
    closed: HashSet<RelayId>,
    live: Live,
}

impl Steer {
    pub(super) fn new(
        credit: Credit,
        wanted: Credit,
        actors: Arc<BTreeMap<RelayId, Handle>>,
        shares: Shares,
    ) -> Steer {
        Steer {
            credit,
            wanted,
            actors,
            shares,
            held: HashSet::new(),
            closed: HashSet::new(),
            live: Live::Reading,
        }
    }

    /// The history pool takes the governor's credit, or 0 while the cold total holds.
    pub(super) fn credit(&self, cold: &ColdBytes) {
        self.credit
            .set(if cold.hold { 0 } else { self.wanted.get() });
    }

    /// Each relay at `COLD_PER_RELAY` cold bytes or more stops its reads; below, it reads again.
    pub(super) fn cold(&mut self, cold: &ColdBytes) {
        for (relay, actor) in self.actors.iter() {
            let over = cold
                .relays
                .get(relay)
                .is_some_and(|&b| b >= config::COLD_PER_RELAY);
            if over != self.held.contains(relay) {
                actor.hold_reads(over);
                if over {
                    self.held.insert(*relay);
                } else {
                    self.held.remove(relay);
                }
            }
        }
    }

    /// The live state of the governor at `now_ms`: `closed` closes every live subscription, `sole_closed` those of
    /// the relays above `SOLE_SOURCE_HIGH`, `reading` none. A subscription that the state no longer closes opens
    /// again, and its actor asks the gap as `req` (docs/spec/collect.md#live, rule 4).
    pub(super) fn live(&mut self, live: Live, now_ms: i64) {
        let closed: HashSet<RelayId> = match live {
            Live::Reading => HashSet::new(),
            Live::Closed => self.actors.keys().copied().collect(),
            Live::SoleClosed => self.shares.above(SOLE_SOURCE_HIGH, now_ms),
        };
        for (relay, actor) in self.actors.iter() {
            let close = closed.contains(relay);
            if close != self.closed.contains(relay) {
                actor.live(if close { LiveSub::Close } else { LiveSub::Open });
            }
        }
        self.closed = closed
            .into_iter()
            .filter(|r| self.actors.contains_key(r))
            .collect();
        if live != self.live {
            tracing::info!(
                live = live.as_str(),
                closed = self.closed.len(),
                "live subscriptions follow the governor"
            );
            self.live = live;
        }
    }
}

/// A new store for the governor after its connection failed: the PostgreSQL connection of a `Store` is never opened
/// again, so without a new one the `governor` row would stop at the first restart of PostgreSQL.
pub(super) type Connect =
    Box<dyn Fn() -> Pin<Box<dyn Future<Output = Result<Store, Error>> + Send>> + Send>;

/// The governor loop of collect and the steering of the actors by its state and by the cold bytes.
pub(super) struct Flow {
    pub(super) governor: Governor,
    pub(super) steer: Steer,
    pub(super) cold: watch::Receiver<ColdBytes>,
    /// The acknowledgements of the chain: each gives the governor its chain time.
    pub(super) acks: watch::Receiver<Option<Ack>>,
    pub(super) chain_times: mpsc::Sender<Duration>,
    pub(super) connect: Connect,
}

impl Flow {
    /// Runs until `clock` ends. The cold bytes act at once, never at the tick: the quota protects memory
    /// (docs/spec/flow.md#cold-quota). A tick whose row was not written opens a new store for the next one.
    pub(super) async fn run(mut self, mut store: Store, mut clock: impl Clock) {
        let mut cold_open = true;
        let mut acks_open = true;
        self.on_cold();
        loop {
            tokio::select! {
                at = clock.tick() => {
                    let Some(at) = at else { return };
                    if let Some(fresh) = self.tick(&store, at).await {
                        store = fresh;
                    }
                }
                changed = self.cold.changed(), if cold_open => match changed {
                    Ok(()) => self.on_cold(),
                    Err(_) => cold_open = false,
                },
                changed = self.acks.changed(), if acks_open => match changed {
                    Ok(()) => {
                        let ack = *self.acks.borrow_and_update();
                        if let Some(a) = ack {
                            // A full channel drops the time: the chain never waits for the governor.
                            let _ = self.chain_times.try_send(Duration::from_millis(u64::from(a.chain_ms)));
                        }
                    }
                    Err(_) => acks_open = false,
                },
            }
        }
    }

    fn on_cold(&mut self) {
        let cold = self.cold.borrow_and_update().clone();
        self.steer.cold(&cold);
        self.steer.credit(&cold);
    }

    /// One governor tick at `at`; a new store when the row was not written and one could be opened.
    async fn tick(&mut self, store: &Store, at: SystemTime) -> Option<Store> {
        let fresh = match self.governor.tick(store, at).await {
            Ok(state) => {
                self.steer.live(state.live, unix_ms(at));
                None
            }
            Err(e) => {
                tracing::warn!(error = %e, "governor row not written; the governor opens a new store");
                match (self.connect)().await {
                    Ok(s) => Some(s),
                    Err(e) => {
                        tracing::warn!(error = %e, "the governor has no new store yet");
                        None
                    }
                }
            }
        };
        self.steer.credit(&self.cold.borrow());
        fresh
    }
}

fn unix_ms(at: SystemTime) -> i64 {
    at.duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// The channel of the chain times, sized as the governor takes them.
pub(super) fn chain_times() -> (mpsc::Sender<Duration>, mpsc::Receiver<Duration>) {
    mpsc::channel(CHAIN_TIMES)
}

#[cfg(test)]
mod tests;
