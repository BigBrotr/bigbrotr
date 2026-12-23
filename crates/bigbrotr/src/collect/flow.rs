//! The flow control of collect (docs/spec/flow.md#permits, docs/spec/flow.md#governor,
//! docs/spec/flow.md#cold-quota): the byte pools that `Derived` sizes, the governor loop on a store of its own, and the
//! steering of the actors by what it decides and by the cold bytes of the writer. The relay status rows (`rows`) are
//! written at the tick of the governor, and the schema lock and the lock `prune_pause` are read at that tick, the schema
//! lock also at the end of its connection (`Schema`). Three rules meet here:
//!
//! - the history pool gives a permit only up to the governor's credit, and to none while the cold total holds; the
//!   governor's value stays meanwhile, so history does not climb from 0 again after the hold;
//! - a relay with `COLD_PER_RELAY` bytes in the cold buffers is not read until they go out;
//! - the live state of the governor closes the live subscriptions: every one at `closed`, the relays above the
//!   seen-on-no-other value at `no_other_closed`; each opens again, with its gap asked as `req`, when the state allows
//!   it.
//!
//! At each tick the relay status rows go first, then the stage summary of the same instant (`stages`), then the
//! governor row that carries it: the summary counts the socket states that those rows hold.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard};
use std::time::{Duration, SystemTime};

use bigbrotr_core::metrics::PermitMetrics;
use bigbrotr_core::permit::{Credit, Pool, PoolKind};
use bigbrotr_core::{EventId, Method, RelayId};
use bigbrotr_net::actor::{Handle, LiveSub};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_store::governor::{self, Clock, Governor, Live, Neg};
use bigbrotr_store::migrations::{self, Mode, SchemaLock};
use bigbrotr_store::ops::prune;
use bigbrotr_store::transfer::Received;
use bigbrotr_store::writer::{Ack, ColdBytes};
use bigbrotr_store::{Error, Store};
use prometheus_client::metrics::gauge::Gauge;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::MissedTickBehavior;

use super::admit::SharedMap;
use super::memory::{self, Account, Guard};
use super::rows::{Rows, Seen};
use super::stages::{self, Reading, Tally};
use crate::config::{self, Derived};
use crate::date::{now_ms, unix_ms};
use crate::metrics::BigbrotrMetrics;
use crate::render::form::ratio;
use crate::status::stages::NoOther;

/// `SeenOnNoOtherHigh` (docs/spec/flow.md#alerts): a relay whose seen-on-no-other share is above this value closes its
/// live subscription first past the history guard (start value).
pub(super) const SEEN_ON_NO_OTHER_HIGH: f64 = 0.25;
/// The seen-on-no-other share is counted in buckets of this many milliseconds, over `SHARE_BUCKETS` of them.
const SHARE_BUCKET_MS: i64 = 3_600_000;
const SHARE_BUCKETS: usize = 24;
/// The chain times of acknowledged epochs that wait for the next governor tick; past it a time is dropped, never
/// waited for (the governor takes the median of a tick).
const CHAIN_TIMES: usize = 64;

/// The three pools of collect: live and the message pool at their size, history at the cap, its credit 0 until the
/// governor raises it (docs/spec/flow.md#permits). The gauges of `metrics` show them on `/metrics`: one call per
/// process, as a second pool on the same handle would write into the same series.
pub(super) fn pools(d: &Derived, metrics: &PermitMetrics) -> Pool {
    Pool::with_metrics(
        d.collect.live_bytes,
        d.collect.history_cap,
        config::MESSAGE_POOL,
        metrics,
    )
}

/// The governor's limits from the configuration: the cap of the history pool, `disk_free_min` and
/// `transfer_per_month` (0: no limit).
pub(super) fn limits(d: &Derived, disk_free_min: config::DiskFreeMin) -> governor::Limits {
    governor::Limits {
        max: d.collect.history_cap,
        disk_free_min: disk_free_min.of_store(),
        transfer_per_month: d.transfer_per_month.unwrap_or(0),
    }
}

/// The sample of the seen-on-no-other share: 1 id in `every`, and no share while fewer than `floor` sampled ids are in
/// the 24 h (docs/spec/flow.md#seen-on-no-other).
#[derive(Clone, Copy, Debug)]
pub(super) struct Sample {
    pub(super) every: u64,
    pub(super) floor: u64,
}

/// The sample of docs/spec/flow.md#seen-on-no-other: 1 id in 64, at least 1,000 ids.
pub(super) const SAMPLE: Sample = Sample {
    every: 64,
    floor: 1_000,
};

/// The seen-on-no-other share of each relay (docs/spec/flow.md#seen-on-no-other): of the sampled bodies that a live
/// copy made new in the last 24 h, the share whose first copy came on the relay's live subscription and of which no
/// other relay gave a copy since. The admission stage tells it every copy; the flow reads. Clones share the counts.
#[derive(Clone)]
pub(super) struct Shares(Arc<Mutex<Sampled>>);

impl Default for Shares {
    fn default() -> Shares {
        Shares::new(SAMPLE)
    }
}

struct Sampled {
    sample: Sample,
    /// Since when the sample counts, Unix ms: the first copy or the first tick.
    since_ms: Option<i64>,
    /// The key of the process: a relay cannot choose ids that fall in the sample.
    key: RandomState,
    /// Each sampled id that live made new in the 24 h: the relay of its first copy, its hour, and whether that relay
    /// is still alone on it.
    ids: HashMap<EventId, First>,
    /// The hours of the 24 h, oldest first.
    hours: VecDeque<Hour>,
}

#[derive(Clone, Copy)]
struct First {
    relay: RelayId,
    hour: i64,
    alone: bool,
}

/// One hour: its number since 1970, the sampled ids that live made new in it, and those still alone, by relay.
struct Hour {
    hour: i64,
    new: u64,
    alone: HashMap<RelayId, u64>,
}

impl Shares {
    pub(super) fn new(sample: Sample) -> Shares {
        Shares(Arc::new(Mutex::new(Sampled {
            sample,
            since_ms: None,
            key: RandomState::new(),
            ids: HashMap::new(),
            hours: VecDeque::new(),
        })))
    }

    /// A copy of `id` from `relay` at `now_ms`, by `method`; `new`: it made the body new. Every copy that reaches
    /// admission comes here, whatever its method and its verdict.
    pub(super) fn copy(
        &self,
        relay: RelayId,
        id: &EventId,
        method: Method,
        new: bool,
        now_ms: i64,
    ) {
        let mut s = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        s.since_ms.get_or_insert(now_ms);
        if !s.key.hash_one(id).is_multiple_of(s.sample.every.max(1)) {
            return;
        }
        if new && method == Method::Live {
            s.first(relay, *id, now_ms.div_euclid(SHARE_BUCKET_MS));
        } else {
            s.also(relay, id);
        }
    }

    /// The relays whose share in the 24 h before `now_ms` is above `share`; none while the sample is under its floor.
    pub(super) fn above(&self, share: f64, now_ms: i64) -> HashSet<RelayId> {
        self.of(now_ms)
            .unwrap_or_default()
            .into_iter()
            .filter(|&(_, s)| s > share)
            .map(|(relay, _)| relay)
            .collect()
    }

    /// What the part of collect says of the sample at `now_ms`.
    pub(super) fn sample(&self, now_ms: i64) -> NoOther {
        let enough = self.of(now_ms).is_some();
        let mut s = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        NoOther {
            since_ms: *s.since_ms.get_or_insert(now_ms),
            enough,
        }
    }

    /// The share of each relay alone on a body in the 24 h before `now_ms`; a relay that is not in the map has 0.
    /// `None` while the sample is under its floor: no relay has a share.
    pub(super) fn of(&self, now_ms: i64) -> Option<HashMap<RelayId, f64>> {
        let first = now_ms.div_euclid(SHARE_BUCKET_MS) - i64::try_from(SHARE_BUCKETS).unwrap_or(0);
        let s = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut alone: HashMap<RelayId, u64> = HashMap::new();
        let mut new = 0;
        for h in s.hours.iter().filter(|h| h.hour > first) {
            new += h.new;
            for (relay, n) in &h.alone {
                *alone.entry(*relay).or_default() += n;
            }
        }
        (new >= s.sample.floor).then(|| {
            alone
                .into_iter()
                .map(|(relay, n)| (relay, ratio(n, new)))
                .collect()
        })
    }
}

impl Sampled {
    /// A sampled id that a live copy of `relay` made new in `hour`.
    fn first(&mut self, relay: RelayId, id: EventId, hour: i64) {
        if self.hours.back().is_none_or(|h| h.hour < hour) {
            self.hours.push_back(Hour {
                hour,
                new: 0,
                alone: HashMap::new(),
            });
            // The hours that left the 24 h leave with their ids: the sample holds one day.
            let first = hour - i64::try_from(SHARE_BUCKETS).unwrap_or(0);
            if self.hours.front().is_some_and(|h| h.hour <= first) {
                self.hours.retain(|h| h.hour > first);
                self.ids.retain(|_, f| f.hour > first);
            }
        }
        let Some(h) = self.hours.back_mut() else {
            return;
        };
        // A body that the dedupe map made new twice (its id left the map) keeps its first relay.
        if self.ids.contains_key(&id) {
            return;
        }
        h.new += 1;
        *h.alone.entry(relay).or_default() += 1;
        self.ids.insert(
            id,
            First {
                relay,
                hour: h.hour,
                alone: true,
            },
        );
    }

    /// A copy of a sampled id from `relay`: when another relay made it new, that relay is no longer alone on it.
    fn also(&mut self, relay: RelayId, id: &EventId) {
        let Some(f) = self.ids.get_mut(id) else {
            return;
        };
        if !f.alone || f.relay == relay {
            return;
        }
        f.alone = false;
        let (of, hour) = (f.relay, f.hour);
        if let Some(n) = self
            .hours
            .iter_mut()
            .find(|h| h.hour == hour)
            .and_then(|h| h.alone.get_mut(&of))
        {
            *n = n.saturating_sub(1);
        }
    }
}

/// The running actors of the role, by relay. The history runner adds and removes them at each read of the registry
/// (docs/spec/collect.md#relays); the steering reads them. No guard lives across an await.
pub(super) type Actors = Arc<RwLock<BTreeMap<RelayId, Handle>>>;

/// The actors to read; a panic aborts a release build, so only a test sees the lock poisoned.
pub(super) fn read_actors(actors: &Actors) -> RwLockReadGuard<'_, BTreeMap<RelayId, Handle>> {
    actors.read().unwrap_or_else(PoisonError::into_inner)
}

/// What collect asks of its actors and of the history pool, kept so that each order goes out once, at its change.
pub(super) struct Steer {
    /// The credit of the history pool of the actors.
    pub(super) credit: Credit,
    /// The credit that the governor sets: a register outside the pool, so that a cold hold sets the pool to 0 while
    /// the governor's value stays (docs/spec/flow.md#cold-quota, item 1).
    pub(super) wanted: Credit,
    /// The governor's `neg`, for the history runner, which it also wakes (`Steer::credit`).
    pub(super) neg: watch::Sender<Neg>,
    pub(super) actors: Actors,
    pub(super) shares: Shares,
    /// The relays whose reads wait for their cold rows, and those whose live subscription is closed.
    held: HashSet<RelayId>,
    closed: HashSet<RelayId>,
    live: Live,
    /// History gives its memory up (docs/spec/flow.md#history-memory).
    memory: bool,
}

impl Steer {
    pub(super) fn new(
        credit: Credit,
        wanted: Credit,
        neg: watch::Sender<Neg>,
        actors: Actors,
        shares: Shares,
    ) -> Steer {
        Steer {
            credit,
            wanted,
            neg,
            actors,
            shares,
            held: HashSet::new(),
            closed: HashSet::new(),
            live: Live::Reading,
            memory: false,
        }
    }

    /// The history pool takes the governor's credit, or 0 while the cold total or the memory of history holds; then the
    /// runner gets `neg`, when a tick gives one. The runner is woken once both are set, and only when it may start what
    /// it could not before: the credit rises from 0, or `neg` goes to `may_start` (docs/spec/flow.md#history-start).
    pub(super) fn credit(&self, cold: &ColdBytes, neg: Option<Neg>) {
        let before = self.credit.get();
        let credit = self.credit.set(if cold.hold || self.memory {
            0
        } else {
            self.wanted.get()
        });
        self.neg.send_if_modified(|now| {
            let held = *now == Neg::Hold;
            *now = neg.unwrap_or(*now);
            (before == 0 && credit > 0) || (held && *now == Neg::MayStart)
        });
    }

    /// Each relay at `COLD_PER_RELAY` cold bytes or more stops its reads; below, it reads again.
    pub(super) fn cold(&mut self, cold: &ColdBytes) {
        for (relay, actor) in read_actors(&self.actors).iter() {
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

    /// The live state of the governor at `now_ms`: `closed` closes every live subscription, `no_other_closed` those of
    /// the relays above `SEEN_ON_NO_OTHER_HIGH`, `reading` none. A subscription that the state no longer closes opens
    /// again, and its actor asks the gap as `req` (docs/spec/collect.md#live, rule 4).
    pub(super) fn live(&mut self, live: Live, now_ms: i64) {
        let closed: HashSet<RelayId> = match live {
            Live::Reading => HashSet::new(),
            Live::Closed => read_actors(&self.actors).keys().copied().collect(),
            Live::NoOtherClosed => self.shares.above(SEEN_ON_NO_OTHER_HIGH, now_ms),
        };
        let actors = read_actors(&self.actors);
        for (relay, actor) in actors.iter() {
            let close = closed.contains(relay);
            if close != self.closed.contains(relay) {
                actor.live(if close { LiveSub::Close } else { LiveSub::Open });
            }
        }
        self.closed = closed
            .into_iter()
            .filter(|r| actors.contains_key(r))
            .collect();
        drop(actors);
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

/// What the writer gives the governor: its cold bytes, the acknowledgements of its chain, and the time at which the
/// chain took the epoch in flight (`Writer::chain_running`), from which the governor reads a stalled chain.
pub(super) struct ChainOut {
    pub(super) cold: watch::Receiver<ColdBytes>,
    pub(super) acks: watch::Receiver<Option<Ack>>,
    pub(super) running: watch::Receiver<Option<SystemTime>>,
}

/// What the tick reads for the stage summary beside the rows: the tally that the other parts of collect feed, the
/// pools of the actors, the counters of their sockets and the dedupe map; and the gauges that it sets from the summary.
pub(super) struct Summary {
    pub(super) tally: Tally,
    pub(super) pool: Pool,
    pub(super) net: NetMetrics,
    pub(super) map: SharedMap,
    /// The memory of history, which the stage and the runner fill.
    pub(super) account: Account,
    pub(super) gauges: BigbrotrMetrics,
}

/// The bytes that the sockets of the actors received, into the monthly transfer of the governor
/// (docs/spec/flow.md#transfer): at each tick, what the counters of net (`bb_net_received_bytes_total`) gained since
/// the tick before. `live` takes the bytes of method `live`, `history` those of `req` and `neg`: history, audit, the
/// body fetch, the probe, and the frames of a live recovery, which net counts as `req` on the live socket. So a
/// recovery counts toward the quota of the day, as a request that asks the past does.
pub(super) struct Transfer {
    received: Received,
    /// The counts of net at the tick before, live and history: the counters live as long as the process, so a run
    /// after a pause starts from their value then, and what came after the last tick of the run before is not counted,
    /// as after a restart.
    counted: (u64, u64),
}

impl Transfer {
    /// The `Received` of the governor, from the counts of `net` now.
    pub(super) fn new(received: Received, net: &NetMetrics) -> Transfer {
        Transfer {
            received,
            counted: Transfer::of(net),
        }
    }

    /// The live and history bytes of `net` so far.
    fn of(net: &NetMetrics) -> (u64, u64) {
        let bytes = |m: Method| net.received(m).get();
        (
            bytes(Method::Live),
            bytes(Method::Req).saturating_add(bytes(Method::Neg)),
        )
    }

    /// Adds to the governor's count what `net` received since the last call.
    fn count(&mut self, net: &NetMetrics) {
        let (live, history) = Transfer::of(net);
        self.received.live(live.saturating_sub(self.counted.0));
        self.received
            .history(history.saturating_sub(self.counted.1));
        self.counted = (live, history);
    }
}

/// The governor loop of collect, the steering of the actors by its state and by the cold bytes, and the relay status
/// rows and the stage summary at the same tick.
pub(super) struct Flow {
    pub(super) governor: Governor,
    pub(super) steer: Steer,
    pub(super) cold: watch::Receiver<ColdBytes>,
    /// The acknowledgements of the chain: each gives the governor its chain time, and the tally its W and its slowest
    /// locator.
    pub(super) acks: watch::Receiver<Option<Ack>>,
    /// The time at which the chain took the epoch in flight.
    pub(super) running: watch::Receiver<Option<SystemTime>>,
    pub(super) chain_times: mpsc::Sender<Duration>,
    pub(super) rows: Rows,
    /// The relays that the admission stage saw refused (`Report::Refused`).
    pub(super) refused: mpsc::UnboundedReceiver<RelayId>,
    pub(super) schema: Schema,
    pub(super) summary: Summary,
    /// The bytes of the sockets, given to the governor before its tick.
    pub(super) transfer: Transfer,
    /// `bb_store_dedupe_entries`, set at each tick from `map_entries`.
    pub(super) dedupe_entries: Gauge,
    /// The ids of the dedupe map at the last tick that found the map free; `None` before the first.
    pub(super) map_entries: Option<u64>,
    /// The `collect` part of the governor row: the governor writes the last value at its tick.
    pub(super) collect: watch::Sender<serde_json::Value>,
    /// Says when history gives its memory up (docs/spec/flow.md#history-memory).
    pub(super) memory: Guard,
}

/// The name of the role on the connection of its schema lock: `migrate` names the holders (docs/spec/deploy.md#upgrade).
pub(super) const ROLE: &str = "collect";
/// The longest wait to take the schema lock again on a new connection. A take that waits has a `migrate` in front of
/// it, which holds the lock in exclusive mode and applies: the role ends with no last epoch beside it.
const RETAKE: Duration = Duration::from_secs(2);

/// What a read at a tick asks of the role, once.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Asked {
    /// The clean stop without an exit, then the release of the schema lock; the writer closes with the run, and the
    /// collect lock with it (docs/spec/collect.md#start-stop-crash, "An upgrade"; #prune-pause, step 2).
    Pause(Pause),
    /// The hold was lost with its connection and cannot be proven again: the role ends at once with no clean stop
    /// (exit 1), whose last epoch would be written with no hold. The text says why, with the error of the store when
    /// one ended the take.
    Lost(Cow<'static, str>),
}

/// Why the role pauses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pause {
    /// A live announcement, read on a connection that holds the schema lock.
    Migration,
    /// A session holds `prune_pause`: a prune that removes bodies waits until the writer of collect has stopped
    /// (docs/spec/collect.md#prune-pause).
    Prune,
}

/// The schema lock in shared mode while the role writes, and what a tick asks of the role
/// (docs/spec/deploy.md#upgrade, "Two versions never write at the same time").
pub(super) struct Schema {
    lock: SchemaLock,
    ask: Option<oneshot::Sender<Asked>>,
    /// Why the hold cannot be proven again. It is final: the role ends, so no later read takes the lock again.
    lost: Option<Cow<'static, str>>,
}

impl Schema {
    pub(super) fn new(lock: SchemaLock, ask: oneshot::Sender<Asked>) -> Schema {
        Schema {
            lock,
            ask: Some(ask),
            lost: None,
        }
    }

    /// Releases the lock: once the last epoch of the role is acknowledged, so `migrate` never applies beside it.
    pub(super) async fn release(self) -> Result<(), Error> {
        self.lock.release().await
    }

    /// Reads the announcement on the connection of the lock, then `prune_pause` on `store`, at a governor tick and at
    /// the end of that connection (`ended`). A live announcement or a held `prune_pause` asks for the pause, and a hold
    /// that cannot be proven asks the role to end. A read of `prune_pause` that fails asks nothing: the next tick reads
    /// it again, and the prune waits for the writer of collect meanwhile.
    async fn read(&mut self, store: &Store) {
        let asked = match self.held(store).await {
            Ok(true) => Asked::Pause(Pause::Migration),
            Ok(false) => match prune::pause_held(store).await {
                Ok(true) => Asked::Pause(Pause::Prune),
                Ok(false) => return,
                Err(e) => {
                    tracing::warn!(error = %e, "prune_pause is not read; read again at the next tick");
                    return;
                }
            },
            Err(why) => Asked::Lost(why),
        };
        if let Some(ask) = self.ask.take() {
            match asked {
                Asked::Pause(Pause::Migration) => tracing::warn!(
                    "collect pauses for a migration: it stops reading, writes its last epoch and releases the schema \
                     lock"
                ),
                Asked::Pause(Pause::Prune) => tracing::warn!(
                    "collect pauses for a prune: it stops reading, writes every cold row and its last epoch, and \
                     closes its writer"
                ),
                Asked::Lost(_) => {}
            }
            let _ = ask.send(asked);
        }
    }

    /// Settles when the connection of the lock has ended while the hold could still be proven; never after a hold that
    /// cannot be, since the role ends then. So the flow takes the lock again at once (`read`), and the span with no
    /// hold is the time to see the end of the socket and the take, not up to one tick (#1898).
    async fn ended(&self) {
        if self.lost.is_some() {
            std::future::pending::<()>().await;
        }
        self.lock.lost().await;
    }

    /// Settles only when the hold is lost and cannot be proven again: each end of the connection takes the lock again
    /// (`held`). The clean stop and the pause wait on it until their last epoch is acknowledged, so a hold that ends
    /// while they close the sessions and write that epoch ends the role with no clean stop (#1898).
    pub(super) async fn kept(&mut self, store: &Store) -> Cow<'static, str> {
        loop {
            if let Some(why) = &self.lost {
                return why.clone();
            }
            self.lock.lost().await;
            if let Err(why) = self.held(store).await {
                return why;
            }
        }
    }

    /// Proves the hold with one read of the announcement on the connection of the lock. A read that fails may have
    /// lost the lock with its connection: the lock is taken again on a new one (`retake`). `Ok`: the hold, and whether
    /// a migration is announced; `Err`: why the hold cannot be proven, the same at every later call.
    async fn held(&mut self, store: &Store) -> Result<bool, Cow<'static, str>> {
        if let Some(why) = &self.lost {
            return Err(why.clone());
        }
        let e = match self.lock.announced().await {
            Ok(announced) => return Ok(announced.is_some()),
            Err(e) => e,
        };
        tracing::warn!(error = %e, "the schema lock is not read; it is taken again on a new connection");
        let held = self.retake(store).await;
        if let Err(why) = &held {
            self.lost = Some(why.clone());
        }
        held
    }

    /// The lock taken again within `RETAKE` on a new connection that keeps it also through an announcement
    /// (`SchemaLock::read`), so a pause asked now has its hold. Under it the ledgers must be those of the start: a
    /// `migrate` that applied while no hold was there leaves a schema that this binary may not know. `Ok`: the hold,
    /// and whether a migration is announced; `Err`: why the hold cannot be proven, with the error of a take or a read
    /// that failed (a refused login, too many connections).
    async fn retake(&mut self, store: &Store) -> Result<bool, Cow<'static, str>> {
        let lock = match tokio::time::timeout(RETAKE, SchemaLock::read(store, ROLE)).await {
            Ok(Ok(lock)) => lock,
            Ok(Err(e)) => return Err(format!("the schema lock cannot be taken again: {e}").into()),
            Err(_) => {
                return Err(
                    "no hold within 2 s: another session holds the schema lock in exclusive mode (a migrate applies), or \
                     PostgreSQL does not answer"
                        .into(),
                );
            }
        };
        match migrations::migrate(store, Mode::Check).await {
            Ok(pending) if pending.is_empty() => {}
            // The new lock goes with its connection when `lock` drops.
            Ok(_) => return Err("the schema changed while the lock was lost".into()),
            Err(e) => {
                return Err(format!(
                    "the schema changed, or cannot be read, while the lock was lost: {e}"
                )
                .into());
            }
        }
        self.lock = lock;
        match self.lock.announced().await {
            Ok(announced) => Ok(announced.is_some()),
            Err(e) => Err(format!("the schema lock is lost again: {e}").into()),
        }
    }
}

impl Flow {
    /// Runs until `clock` ends, then gives back the rows for the last write of the stop and the schema lock, which the
    /// role releases after its last epoch; or why its hold cannot be proven, and then the role writes no last epoch.
    /// The hold is proven once more at that end: a signal stops the role between two ticks, or during the tick that
    /// found the hold lost. The end of the connection of the lock acts at once, never at the tick: the lock is taken
    /// again on a new connection (`Schema::ended`). The cold bytes act at once too: the quota protects memory
    /// (docs/spec/flow.md#cold-quota); so does a refusal, whose host pause goes into the rows at once
    /// (docs/spec/collect.md#backoff, rule 1). The store opens its PostgreSQL
    /// connection again after it ended, so a tick whose row was not written is followed by one that writes it.
    pub(super) async fn run(
        mut self,
        store: Store,
        mut clock: impl Clock,
    ) -> (Rows, Result<Schema, Cow<'static, str>>) {
        let mut cold_open = true;
        let mut acks_open = true;
        let mut refused_open = true;
        let mut look = tokio::time::interval(memory::EVERY);
        look.set_missed_tick_behavior(MissedTickBehavior::Delay);
        self.on_cold();
        loop {
            tokio::select! {
                _ = look.tick() => self.on_memory(),
                at = clock.tick() => {
                    let Some(at) = at else {
                        let held = self.schema.held(&store).await;
                        return (self.rows, held.map(|_| self.schema));
                    };
                    self.tick(&store, at).await;
                }
                () = self.schema.ended() => {
                    self.schema.read(&store).await;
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
                            self.summary.tally.ack(now_ms(), a.w_ms, a.locators_ms);
                        }
                    }
                    Err(_) => acks_open = false,
                },
                relay = self.refused.recv(), if refused_open => match relay {
                    Some(relay) => {
                        // The refusals that came meanwhile go with it: a host refused many times is written once.
                        let mut relays = BTreeSet::from([relay]);
                        while let Ok(r) = self.refused.try_recv() {
                            relays.insert(r);
                        }
                        let hosts = self.rows.refused(relays).await;
                        self.summary.tally.refused(now_ms(), hosts);
                    }
                    None => refused_open = false,
                },
            }
        }
    }

    fn on_cold(&mut self) {
        let cold = self.cold.borrow_and_update().clone();
        self.steer.cold(&cold);
        self.steer.credit(&cold, None);
    }

    /// The hold of the memory of history (docs/spec/flow.md#history-memory). The governor reads no memory, so its own
    /// line stays `calm` meanwhile: this one names the memory.
    fn on_memory(&mut self) {
        let Some(reason) = self.memory.judge() else {
            return;
        };
        self.steer.memory = self.memory.held();
        self.steer.credit(&self.cold.borrow(), None);
        tracing::info!(credit = self.steer.credit.get(), %reason, "governor");
    }

    /// One tick at `at`: the relay status rows, the stage summary of the same instant, then the governor row with it
    /// and the read of the schema lock. An end of its connection between two ticks is read at once (`Schema::ended`).
    async fn tick(&mut self, store: &Store, at: SystemTime) {
        let seen = self.rows.tick(at).await;
        let reading = self.reading(seen);
        // The one set point of the gauge (docs/spec/flow.md#metrics): the part and the gauge come from the same read.
        if let Some(n) = reading.map_entries {
            self.dedupe_entries
                .set(i64::try_from(n).unwrap_or(i64::MAX));
        }
        let part = self.summary.tally.collect(unix_ms(at), &reading);
        let gauges = &self.summary.gauges;
        gauges
            .live_lag_seconds
            .set(self.summary.tally.live_lag_s(unix_ms(at)));
        gauges
            .relays_without_live
            .set(part.relays.beyond_live_budget.into());
        gauges.dedupe_hit_ratio.set(part.ingest.dedupe_hit_ratio);
        match serde_json::to_value(&part) {
            Ok(v) => {
                self.collect.send_replace(v);
            }
            Err(e) => tracing::warn!(error = %e, "the stage summary is not written"),
        }
        self.transfer.count(&self.summary.net);
        let neg = match self.governor.tick(store, at).await {
            Ok(state) => {
                self.steer.live(state.live, unix_ms(at));
                state.neg
            }
            Err(e) => {
                tracing::warn!(error = %e, "governor row not written; the next tick writes it");
                // A tick that gives no state is no proof that `wanted` is under its bound.
                Neg::Hold
            }
        };
        self.steer.credit(&self.cold.borrow(), Some(neg));
        self.schema.read(store).await;
    }

    /// What the stage summary reads at the tick beside the tally: `seen` of the rows, and the pools, the cold bytes,
    /// the chain, the sockets, the memory and the ids of the dedupe map now.
    fn reading(&mut self, seen: Seen) -> Reading {
        // The read never waits for the map, as the actors' fingerprint lookup: a blocking read would hold the tick for
        // as long as a window load holds the write lock. A tick that finds the map being written keeps the count of
        // the tick before (docs/spec/flow.md#status).
        if let Ok(map) = self.summary.map.try_read() {
            self.map_entries = Some(u64::try_from(map.len()).unwrap_or(u64::MAX));
        }
        let cold = self.cold.borrow();
        let net = &self.summary.net;
        let (received_live, received_other) = Transfer::of(net);
        Reading {
            seen,
            live_bytes: self.summary.pool.in_use(PoolKind::Live),
            history_bytes: self.summary.pool.in_use(PoolKind::History),
            cold_bytes: cold.total,
            pinned_ms: cold.pinned.values().min().copied(),
            chain_ms: self.running.borrow().map(unix_ms),
            received_live,
            received_other,
            read_pause_s: net.read_pause_seconds.get(),
            memory: stages::memory(self.summary.tally.share()),
            map_entries: self.map_entries,
        }
    }
}

/// The channel of the chain times, sized as the governor takes them.
pub(super) fn chain_times() -> (mpsc::Sender<Duration>, mpsc::Receiver<Duration>) {
    mpsc::channel(CHAIN_TIMES)
}

#[cfg(test)]
mod tests;
