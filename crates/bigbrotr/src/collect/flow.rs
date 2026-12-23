//! The flow control of collect (docs/spec/flow.md#permits, docs/spec/flow.md#governor,
//! docs/spec/flow.md#cold-quota): the byte pools that `Derived` sizes, the governor loop on a store of its own, and the
//! steering of the actors by what it decides and by the cold bytes of the writer. The relay status rows (`rows`) are
//! written at the tick of the governor, and the schema lock and the lock `prune_pause` are read at that tick, the schema
//! lock also once it was taken again after the end of its connection (`Schema`). Three rules meet here:
//!
//! - the history pool gives a permit only up to the governor's credit, and to none while the cold total holds; the
//!   governor's value stays meanwhile, so history does not climb from 0 again after the hold;
//! - a relay at its part of the cold total (`ChainOut::cold_per_relay`) is not read until its cold rows go out;
//! - the live state of the governor closes the live subscriptions: every one at `closed`, the relays above the
//!   seen-on-no-other value at `no_other_closed`; each opens again, with its gap asked as `req`, when the state allows
//!   it.
//!
//! At each tick the relay status rows go first, then the stage summary of the same instant (`stages`), then the
//! governor row that carries it: the summary counts the socket states that those rows hold.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Display;
use std::hash::{BuildHasher, RandomState};
use std::ops::Deref;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard};
use std::time::{Duration, SystemTime};

use bigbrotr_core::metrics::PermitMetrics;
use bigbrotr_core::permit::{Credit, Pool, PoolKind};
use bigbrotr_core::{EventId, Method, RelayId};
use bigbrotr_net::actor::status::{Socket, Status};
use bigbrotr_net::actor::{Handle, LiveSub};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_net::verify::Verify;
use bigbrotr_store::governor::{self, Clock, Governor, Live, Neg};
use bigbrotr_store::lookup::SEEN_ON_NO_OTHER_HIGH;
use bigbrotr_store::migrations::{self, SchemaLock};
use bigbrotr_store::ops::prune;
use bigbrotr_store::transfer::Received;
use bigbrotr_store::writer::{Ack, ColdBytes};
use bigbrotr_store::{Error, Store};
use prometheus_client::metrics::gauge::Gauge;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, MissedTickBehavior, timeout_at};

use super::admit::SharedMap;
use super::memory::{self, Account, Guard};
use super::rows::{Rows, Seen};
use super::stages::{self, Reading, Tally};
use crate::config::{self, Derived};
use crate::date::{now_ms, unix_ms};
use crate::metrics::CollectMetrics;
use crate::render::form::ratio;
use crate::status::stages::NoOther;

/// The spans over which `Shares` counts: 24 h in hours for the seen-on-no-other share, and 7 days in parts of 6 h for
/// the order of the live budget (docs/spec/collect.md#relays, rule 2).
const DAY: Span = Span {
    bucket_ms: 3_600_000,
    buckets: 24,
};
const WEEK: Span = Span {
    bucket_ms: 6 * 3_600_000,
    buckets: 28,
};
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

/// The sample of a share: 1 id in `every`, and no share while fewer than `floor` sampled ids are in its span
/// (docs/spec/flow.md#seen-on-no-other).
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

/// The sample of the 7 days: at 3 M new events a day it holds about 41,000 ids.
const WEEK_SAMPLE: Sample = Sample {
    every: 512,
    floor: 1_000,
};

/// `buckets` buckets of `bucket_ms` milliseconds.
#[derive(Clone, Copy, Debug)]
struct Span {
    bucket_ms: i64,
    buckets: i64,
}

impl Span {
    fn ms(self) -> i64 {
        self.bucket_ms * self.buckets
    }
}

/// The share of each relay in the bodies that no other relay gave: over 24 h the seen-on-no-other share
/// (docs/spec/flow.md#seen-on-no-other), of the sampled bodies that a live copy made new, the share whose first copy
/// came on the relay's live subscription and of which no other relay gave a copy since; over 7 days the order of the
/// live budget (`week`), of the bodies of that week that any copy made new. The admission stage tells it every copy;
/// the flow and the history runner read. Clones share the counts.
#[derive(Clone)]
pub(super) struct Shares {
    day: Arc<Mutex<Sampled>>,
    week: Arc<Mutex<Sampled>>,
}

impl Default for Shares {
    fn default() -> Shares {
        Shares::new(SAMPLE, WEEK_SAMPLE)
    }
}

struct Sampled {
    sample: Sample,
    span: Span,
    /// Since when the sample counts, Unix ms: the first copy or the first tick.
    since_ms: Option<i64>,
    /// The key of the process: a relay cannot choose ids that fall in the sample.
    key: RandomState,
    /// Each sampled id made new in the span: the relay of its first copy, its bucket, and whether that relay is still
    /// alone on it.
    ids: HashMap<EventId, First>,
    /// The buckets of the span, oldest first.
    buckets: VecDeque<Bucket>,
}

#[derive(Clone, Copy)]
struct First {
    relay: RelayId,
    bucket: i64,
    alone: bool,
}

/// One bucket: its number since 1970, the sampled ids made new in it, and those still alone, by relay.
struct Bucket {
    bucket: i64,
    new: u64,
    alone: HashMap<RelayId, u64>,
}

impl Shares {
    pub(super) fn new(day: Sample, week: Sample) -> Shares {
        let sampled = |sample, span| {
            Arc::new(Mutex::new(Sampled {
                sample,
                span,
                since_ms: None,
                key: RandomState::new(),
                ids: HashMap::new(),
                buckets: VecDeque::new(),
            }))
        };
        Shares {
            day: sampled(day, DAY),
            week: sampled(week, WEEK),
        }
    }

    /// A copy of `id` from `relay` at `now_ms`, by `method`; `new`: the `created_at` of the body that it made new.
    /// Every copy that reaches admission comes here, whatever its method and its verdict. A body older than the week is
    /// not in the share of the week: a relay whose history is read first would get the first copy of every old event.
    pub(super) fn copy(
        &self,
        relay: RelayId,
        id: &EventId,
        method: Method,
        new: Option<u64>,
        now_ms: i64,
    ) {
        let of_week = new.is_some_and(|created_at| {
            let created_ms = i64::try_from(created_at).unwrap_or(0).saturating_mul(1_000);
            created_ms > now_ms - WEEK.ms()
        });
        lock(&self.day).copy(relay, id, new.is_some() && method == Method::Live, now_ms);
        lock(&self.week).copy(relay, id, of_week, now_ms);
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
        let mut s = lock(&self.day);
        NoOther {
            since_ms: *s.since_ms.get_or_insert(now_ms),
            enough,
        }
    }

    /// The share of each relay alone on a body in the 24 h before `now_ms`; a relay that is not in the map has 0.
    /// `None` while the sample is under its floor: no relay has a share.
    pub(super) fn of(&self, now_ms: i64) -> Option<HashMap<RelayId, f64>> {
        lock(&self.day).shares(now_ms)
    }

    /// The same for the 7 days before `now_ms`, of the bodies of those days by any method: a relay with no live socket
    /// has a share too.
    pub(super) fn week(&self, now_ms: i64) -> Option<HashMap<RelayId, f64>> {
        lock(&self.week).shares(now_ms)
    }
}

fn lock(sampled: &Mutex<Sampled>) -> MutexGuard<'_, Sampled> {
    sampled.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Sampled {
    /// A copy of `id` from `relay` at `now_ms`; `first`: it made new a body that the share counts.
    fn copy(&mut self, relay: RelayId, id: &EventId, first: bool, now_ms: i64) {
        self.since_ms.get_or_insert(now_ms);
        if !self
            .key
            .hash_one(id)
            .is_multiple_of(self.sample.every.max(1))
        {
            return;
        }
        if first {
            self.first(relay, *id, now_ms.div_euclid(self.span.bucket_ms));
        } else {
            self.also(relay, id);
        }
    }

    fn shares(&self, now_ms: i64) -> Option<HashMap<RelayId, f64>> {
        let before = now_ms.div_euclid(self.span.bucket_ms) - self.span.buckets;
        let mut alone: HashMap<RelayId, u64> = HashMap::new();
        let mut new = 0;
        for b in self.buckets.iter().filter(|b| b.bucket > before) {
            new += b.new;
            for (relay, n) in &b.alone {
                *alone.entry(*relay).or_default() += n;
            }
        }
        (new >= self.sample.floor).then(|| {
            alone
                .into_iter()
                .map(|(relay, n)| (relay, ratio(n, new)))
                .collect()
        })
    }

    /// A sampled id that a copy of `relay` made new in `bucket`.
    fn first(&mut self, relay: RelayId, id: EventId, bucket: i64) {
        if self.buckets.back().is_none_or(|b| b.bucket < bucket) {
            self.buckets.push_back(Bucket {
                bucket,
                new: 0,
                alone: HashMap::new(),
            });
            // The buckets that left the span leave with their ids: the sample holds one span.
            let before = bucket - self.span.buckets;
            if self.buckets.front().is_some_and(|b| b.bucket <= before) {
                self.buckets.retain(|b| b.bucket > before);
                self.ids.retain(|_, f| f.bucket > before);
            }
        }
        let Some(b) = self.buckets.back_mut() else {
            return;
        };
        // A body that the dedupe map made new twice (its id left the map) keeps its first relay.
        if self.ids.contains_key(&id) {
            return;
        }
        b.new += 1;
        *b.alone.entry(relay).or_default() += 1;
        self.ids.insert(
            id,
            First {
                relay,
                bucket: b.bucket,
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
        let (of, bucket) = (f.relay, f.bucket);
        if let Some(n) = self
            .buckets
            .iter_mut()
            .find(|b| b.bucket == bucket)
            .and_then(|b| b.alone.get_mut(&of))
        {
            *n = n.saturating_sub(1);
        }
    }
}

/// A running actor, with what the steering asked of it: each order goes out once, at its change, and a relay that got
/// a new actor has none of the orders of the one before.
pub(super) struct Acting {
    handle: Handle,
    /// With no live part the relay is in socket state `revisit` (docs/spec/collect.md#relays, rule 3).
    live: bool,
    held: AtomicBool,
    closed: AtomicBool,
}

impl Acting {
    fn new(handle: Handle, live: bool) -> Acting {
        Acting {
            handle,
            live,
            held: AtomicBool::new(false),
            closed: AtomicBool::new(false),
        }
    }

    /// An actor with a live part (`actor::spawn`).
    pub(super) fn with_live(handle: Handle) -> Acting {
        Acting::new(handle, true)
    }

    /// An actor with only its history part (`actor::spawn_probe`).
    pub(super) fn without_live(handle: Handle) -> Acting {
        Acting::new(handle, false)
    }

    pub(super) fn has_live(&self) -> bool {
        self.live
    }

    pub(super) fn status(&self) -> Status {
        placed(self.live, self.handle.status())
    }

    pub(super) async fn join(self) -> Status {
        placed(self.live, self.handle.join().await)
    }
}

/// The status `s` of an actor. One with no live part never leaves the first state of `net`: its relay is in `revisit`.
fn placed(live: bool, mut s: Status) -> Status {
    if !live {
        s.socket = Socket::Revisit;
    }
    s
}

impl Deref for Acting {
    type Target = Handle;

    fn deref(&self) -> &Handle {
        &self.handle
    }
}

/// The running actors of the role, by relay. The history runner adds and removes them at each read of the registry
/// (docs/spec/collect.md#relays); the steering reads them. No guard lives across an await.
pub(super) type Actors = Arc<RwLock<BTreeMap<RelayId, Acting>>>;

/// The actors to read; a panic aborts a release build, so only a test sees the lock poisoned.
pub(super) fn read_actors(actors: &Actors) -> RwLockReadGuard<'_, BTreeMap<RelayId, Acting>> {
    actors.read().unwrap_or_else(PoisonError::into_inner)
}

/// What collect asks of its actors and of the history pool.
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
    /// The cold bytes at which one relay stops its reads (`config::Collect::cold_per_relay`).
    cold_per_relay: u64,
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
        cold_per_relay: u64,
    ) -> Steer {
        Steer {
            credit,
            wanted,
            neg,
            actors,
            shares,
            cold_per_relay,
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

    /// Each relay at `cold_per_relay` cold bytes or more stops its reads; below, it reads again.
    pub(super) fn cold(&self, cold: &ColdBytes) {
        for (relay, actor) in read_actors(&self.actors).iter() {
            let over = cold
                .relays
                .get(relay)
                .is_some_and(|&b| b >= self.cold_per_relay);
            if over != actor.held.swap(over, Ordering::Relaxed) {
                actor.hold_reads(over);
            }
        }
    }

    /// The live state of the governor at `now_ms`: `closed` closes every live subscription, `no_other_closed` those of
    /// the relays above `SEEN_ON_NO_OTHER_HIGH`, `reading` none. A subscription that the state no longer closes opens
    /// again, and its actor asks the gap as `req` (docs/spec/collect.md#live, rule 4).
    pub(super) fn live(&mut self, live: Live, now_ms: i64) {
        let no_other = match live {
            Live::Reading | Live::Closed => HashSet::new(),
            Live::NoOtherClosed => self.shares.above(SEEN_ON_NO_OTHER_HIGH, now_ms),
        };
        let mut closed = 0;
        for (relay, actor) in read_actors(&self.actors).iter() {
            let close = live == Live::Closed || no_other.contains(relay);
            if close != actor.closed.swap(close, Ordering::Relaxed) {
                actor.live(if close { LiveSub::Close } else { LiveSub::Open });
            }
            closed += usize::from(close);
        }
        if live != self.live {
            tracing::info!(
                live = live.as_str(),
                closed,
                "live subscriptions follow the governor"
            );
            self.live = live;
        }
    }
}

/// What the writer gives the governor: its cold bytes with the part of them that one relay may hold, the
/// acknowledgements of its chain, and the time at which the chain took the epoch in flight (`Writer::chain_running`),
/// from which the governor reads a stalled chain.
pub(super) struct ChainOut {
    pub(super) cold: watch::Receiver<ColdBytes>,
    pub(super) acks: watch::Receiver<Option<Ack>>,
    pub(super) running: watch::Receiver<Option<SystemTime>>,
    /// The most of these cold bytes that one relay may hold and still be read.
    pub(super) cold_per_relay: u64,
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
    pub(super) gauges: CollectMetrics,
    /// The pool that checks the copies of the actors.
    pub(super) verify: Verify,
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
/// The longest time without the schema lock after its connection ended: a restart of PostgreSQL, also one whose stop
/// Compose ends by a kill (measured, docs/spec/collect.md#postgres-restart). Below the 30 s of `stop_grace_period`.
const AWAY: Duration = Duration::from_secs(20);
/// The longest wait of one try, for an answer of PostgreSQL and then for the lock. A connect sent to a container that
/// just ended has no answer, also when the server is back. A take that waits for the lock has a `migrate` in front of
/// it, which holds it in exclusive mode and applies: the role ends with no last epoch beside it.
const RETAKE: Duration = Duration::from_secs(2);
/// The wait between two tries.
const BETWEEN: Duration = Duration::from_millis(100);

/// What the flow asks of the role, once: a read of the locks, or the end of a take.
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
    hold: Hold,
    ask: Option<oneshot::Sender<Asked>>,
    /// `AWAY`; a test sets its own.
    away: Duration,
}

/// A take of the lost lock on its way (`take`). `Err`: why there is no hold.
type Taking = Pin<Box<dyn Future<Output = Result<SchemaLock, Cow<'static, str>>> + Send>>;

/// The hold of the schema lock.
enum Hold {
    Held(SchemaLock),
    /// Lost with its connection, and taken again.
    Taking(Taking),
    /// Why it cannot be proven again. It is final: the role ends, so no later read takes the lock again.
    Lost(Cow<'static, str>),
}

impl Schema {
    pub(super) fn new(lock: SchemaLock, ask: oneshot::Sender<Asked>) -> Schema {
        Schema {
            hold: Hold::Held(lock),
            ask: Some(ask),
            away: AWAY,
        }
    }

    /// Releases the lock: once the last epoch of the role is acknowledged, so `migrate` never applies beside it.
    pub(super) async fn release(self) -> Result<(), Error> {
        match self.hold {
            Hold::Held(lock) => lock.release().await,
            Hold::Taking(_) | Hold::Lost(_) => Ok(()),
        }
    }

    /// Reads the announcement on the connection of the lock, then `prune_pause` on `store`, at a governor tick and at
    /// the end of a take between two ticks. A live announcement or a held `prune_pause` asks for the pause. A read of
    /// `prune_pause` that fails asks nothing, nor does a tick with no hold: the next tick reads again, and the prune
    /// waits for the writer of collect meanwhile.
    async fn read(&mut self, store: &Arc<Store>) {
        let Hold::Held(lock) = &mut self.hold else {
            return;
        };
        let why = match lock.announced().await {
            Ok(Some(_)) => Pause::Migration,
            Ok(None) => {
                let mut held = false;
                let read = async {
                    match prune::pause_held(store).await {
                        Ok(h) => held = h,
                        Err(e) => {
                            tracing::warn!(error = %e, "prune_pause is not read; read again at the next tick");
                        }
                    }
                };
                self.beside(store, read).await;
                if !held {
                    return;
                }
                Pause::Prune
            }
            Err(e) => return self.lose(store, &e),
        };
        if let Some(ask) = self.ask.take() {
            match why {
                Pause::Migration => tracing::warn!(
                    "collect pauses for a migration: it stops reading, writes its last epoch and releases the schema \
                     lock"
                ),
                Pause::Prune => tracing::warn!(
                    "collect pauses for a prune: it stops reading, writes every cold row and its last epoch, and \
                     closes its writer"
                ),
            }
            let _ = ask.send(Asked::Pause(why));
        }
    }

    /// Settles once a hold that ended with its connection is there again or cannot be, and then the role is asked to
    /// end; never while a hold lasts, nor after one that cannot be proven. So the span with no hold is the time to see
    /// the end of the socket, the time without PostgreSQL and the take, not up to one tick. A caller that drops it
    /// loses nothing: the next call goes on with the same take.
    async fn again(&mut self, store: &Arc<Store>) {
        if let Hold::Held(lock) = &mut self.hold {
            lock.lost().await;
            self.lose(store, &"its connection ended");
        }
        let Hold::Taking(take) = &mut self.hold else {
            return std::future::pending().await;
        };
        self.hold = match take.await {
            Ok(lock) => {
                tracing::info!("the schema lock is held again, on a new connection");
                Hold::Held(lock)
            }
            Err(why) => {
                if let Some(ask) = self.ask.take() {
                    let _ = ask.send(Asked::Lost(why.clone()));
                }
                Hold::Lost(why)
            }
        };
    }

    /// Runs `work`, which can wait for PostgreSQL longer than the lock may be away, and takes a lock that is lost
    /// meanwhile again beside it. A hold that cannot be proven drops `work`: the role ends.
    async fn beside(&mut self, store: &Arc<Store>, work: impl Future<Output = ()>) {
        let mut work = std::pin::pin!(work);
        while !matches!(self.hold, Hold::Lost(_)) {
            tokio::select! {
                () = &mut work => return,
                () = self.again(store) => {}
            }
        }
    }

    /// From here on the lock is taken again, for `away` at most.
    fn lose(&mut self, store: &Arc<Store>, error: &dyn Display) {
        tracing::warn!(%error, "the schema lock is lost; it is taken again on a new connection");
        self.hold = Hold::Taking(Box::pin(take(Arc::clone(store), self.away)));
    }

    /// Settles only when the hold is lost and cannot be proven again: each end of the connection takes the lock again
    /// (`again`). The clean stop and the pause wait on it until their last epoch is acknowledged, so a hold that ends
    /// while they close the sessions and write that epoch ends the role with no clean stop.
    pub(super) async fn kept(&mut self, store: &Arc<Store>) -> Cow<'static, str> {
        loop {
            if let Hold::Lost(why) = &self.hold {
                return why.clone();
            }
            self.again(store).await;
        }
    }

    /// Proves the hold with one read on the connection of the lock, after the take of one that was lost. `Err`: why it
    /// cannot be proven.
    async fn held(&mut self, store: &Arc<Store>) -> Result<(), Cow<'static, str>> {
        loop {
            match &mut self.hold {
                Hold::Held(lock) => match lock.announced().await {
                    Ok(_) => return Ok(()),
                    Err(e) => self.lose(store, &e),
                },
                Hold::Taking(_) => self.again(store).await,
                Hold::Lost(why) => return Err(why.clone()),
            }
        }
    }
}

/// The schema lock taken again on a new connection that keeps it also through an announcement (`SchemaLock::read`), so a
/// pause asked then has its hold. A PostgreSQL that gives no session is asked again until `away` has passed: a server
/// that restarts refuses connections, or answers that it starts. Under the lock the ledgers must be those of the start:
/// a `migrate` that applied while no hold was there leaves a schema that this binary may not know. `Err`: why there is
/// no hold, with the last error of PostgreSQL.
async fn take(store: Arc<Store>, away: Duration) -> Result<SchemaLock, Cow<'static, str>> {
    let end = Instant::now() + away;
    let mut said = String::new();
    let lock = loop {
        let limit = || end.min(Instant::now() + RETAKE);
        // A read that takes no lock comes first: once PostgreSQL answers, a take with no answer waits for the lock.
        let e = match timeout_at(limit(), migrations::announcement(&store)).await {
            Ok(Ok(_)) => match timeout_at(limit(), SchemaLock::read(&store, ROLE)).await {
                Ok(Ok(lock)) => break lock,
                Ok(Err(e)) => e,
                Err(_) => {
                    return Err(
                        "no hold within 2 s: another session holds the schema lock in exclusive mode (a migrate \
                         applies), or PostgreSQL does not answer"
                            .into(),
                    );
                }
            },
            Ok(Err(e)) => e,
            Err(_) => Error::Timeout {
                at: "connect".to_owned(),
                after_s: RETAKE.as_secs(),
            },
        };
        if no_right(&e) {
            return Err(format!("the schema lock cannot be taken again: {e}").into());
        }
        let (now, text) = (Instant::now(), e.to_string());
        if now + BETWEEN >= end {
            // The end cut this try short: it had no time for an answer, so the one before it is the reason.
            let last = if now >= end && !said.is_empty() {
                said
            } else {
                text
            };
            return Err(format!("no hold within {} s: {last}", away.as_secs()).into());
        }
        if text != said {
            tracing::warn!(error = %text, "no hold of the schema lock yet; tried again");
            said = text;
        }
        tokio::time::sleep(BETWEEN).await;
    };
    match timeout_at(end, lock.pending(&store)).await {
        Ok(Ok(pending)) if pending.is_empty() => Ok(lock),
        // The lock goes with its connection.
        Ok(Ok(_)) => Err("the schema changed while the lock was lost".into()),
        Ok(Err(e)) => Err(format!(
            "the schema changed, or cannot be read, while the lock was lost: {e}"
        )
        .into()),
        Err(_) => Err(format!(
            "the ledgers of the migrations are not read within {} s after the lock was lost",
            away.as_secs()
        )
        .into()),
    }
}

/// PostgreSQL answered that this login may not connect, which no later try changes: a refused login (SQLSTATE class
/// 28), no right on the database (42501), no such database (3D000).
fn no_right(e: &Error) -> bool {
    let Error::Postgres { source, .. } = e else {
        return false;
    };
    source.as_db_error().is_some_and(|d| {
        let code = d.code().code();
        code.starts_with("28") || code == "42501" || code == "3D000"
    })
}

impl Flow {
    /// Runs until `clock` ends, then gives back the rows for the last write of the stop and the schema lock, which the
    /// role releases after its last epoch; or why its hold cannot be proven, and then the role writes no last epoch.
    /// The hold is proven once more at that end: a signal stops the role between two ticks, or while the lock is taken
    /// again. The end of the connection of the lock acts at once, also beside a tick that waits for PostgreSQL: the lock
    /// is taken again on a new connection (`Schema::again`), and the loop goes on meanwhile. The cold bytes act at once
    /// too: the quota protects memory (docs/spec/flow.md#cold-quota); so does a refusal, whose host pause goes into the
    /// rows at once (docs/spec/collect.md#backoff, rule 1). The store opens its PostgreSQL connection again after it
    /// ended, so a tick whose row was not written is followed by one that writes it.
    pub(super) async fn run(
        mut self,
        store: Store,
        mut schema: Schema,
        mut clock: impl Clock,
    ) -> (Rows, Result<Schema, Cow<'static, str>>) {
        let store = Arc::new(store);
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
                        let held = schema.held(&store).await;
                        return (self.rows, held.map(|()| schema));
                    };
                    schema.beside(&store, self.tick(&store, at)).await;
                    schema.read(&store).await;
                }
                () = schema.again(&store) => schema.read(&store).await,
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
                            self.summary.tally.ack(now_ms(), &a);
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
                        let refused = async {
                            let hosts = self.rows.refused(relays).await;
                            self.summary.tally.refused(now_ms(), hosts);
                        };
                        schema.beside(&store, refused).await;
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

    /// Whether an import can write bodies that the map does not see goes to the map before this tick writes its row: an
    /// import waits for two such rows (docs/spec/collect.md#proven-ranges, "An import beside collect"). Only a yes waits
    /// for the lock of the map; a no that finds it held is told by a later tick.
    async fn importing(&self, store: &Store) {
        let map = &self.summary.map;
        if import_can_write(store).await {
            super::admit::write_map(map).importing(true);
        } else if let Ok(mut map) = map.try_write() {
            map.importing(false);
        }
    }

    /// One tick at `at`: the read of the imports, the relay status rows, the stage summary of the same instant, then the
    /// governor row with it.
    async fn tick(&mut self, store: &Store, at: SystemTime) {
        self.importing(store).await;
        let seen = self.rows.tick(at).await;
        let reading = self.reading(seen);
        // The one set point of the gauge (docs/spec/flow.md#metrics): the part and the gauge come from the same read.
        if let Some(n) = reading.map_entries {
            self.dedupe_entries
                .set(i64::try_from(n).unwrap_or(i64::MAX));
        }
        let part = self.summary.tally.collect(unix_ms(at), &reading);
        if let Some(sessions) = self.summary.tally.sessions(unix_ms(at), false) {
            sessions.log();
        }
        let gauges = &self.summary.gauges;
        gauges
            .live_lag_seconds
            .set(self.summary.tally.live_lag_s(unix_ms(at)));
        gauges
            .relays_without_live
            .set(part.relays.beyond_live_budget.into());
        gauges.dedupe_hit_ratio.set(part.ingest.dedupe_hit_share);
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
    }

    /// What the stage summary reads at the tick beside the tally: `seen` of the rows, and the pools, the cold bytes,
    /// the chain, the sockets, the memory, the ids of the dedupe map and the verify pool now.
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
            memory_hold: self.steer.memory,
            map_entries: self.map_entries,
            verify: Some(stages::Worked::of(&self.summary.verify)),
        }
    }
}

/// Whether an import can write a body now; yes too when the read fails.
pub(super) async fn import_can_write(store: &Store) -> bool {
    store.import_can_write().await.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "the imports are not read: no range of the dedupe map is proven until they are");
        true
    })
}

/// The channel of the chain times, sized as the governor takes them.
pub(super) fn chain_times() -> (mpsc::Sender<Duration>, mpsc::Receiver<Duration>) {
    mpsc::channel(CHAIN_TIMES)
}

#[cfg(test)]
mod tests;
