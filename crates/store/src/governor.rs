//! The governor (docs/spec/flow.md#governor): every 10 s it reads the engine, applies the credit law, the epoch rule
//! and the give-up order (docs/spec/flow.md#give-up-order), sets the history credit, sends the epoch length to the
//! writer and upserts the `governor` row. So history uses only what live leaves idle. Bulk work (import, rebuilds,
//! compaction) asks `go_ahead` before each block: the row while collect holds its lock, else one tick of its own.
//!
//! `decide` and `step` are pure; `Governor::tick` and `go_ahead` are the only parts that read the engines.

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::permit::{Credit, Pool};
use bigbrotr_core::unix_ms;
use serde::Serialize;
use tokio::sync::{Mutex, MutexGuard, mpsc, watch};

use crate::disk::{self, DiskFreeMin, Guards, PartitionSize, Volume};
use crate::metrics::{StoreMetrics, TableLabel};
use crate::pg::Again;
pub use crate::pg::rows::governor::{Bulk, Guard as Disk, Live};
use crate::pg::rows::{governor as row, marked_day, wanted};
use crate::transfer::{MonthCount, Received};
use crate::{Error, Store, calendar, ch_error};

/// The tick of the loop. The thresholds below are constants: start values until the v0.2 load test, changed only by
/// a release that passes it again, so every installation behaves the same way.
pub const TICK: Duration = Duration::from_secs(10);
/// The epoch length of the writer when nothing presses (docs/spec/flow.md#epoch).
pub use crate::chain::EPOCH_MIN;
/// The longest epoch the doubling gives.
pub const EPOCH_MAX: Duration = Duration::from_secs(10);
/// Above it history and bulk work stop at once.
const PARTS_STOP: u64 = 600;
const PARTS_HOT: u64 = 300;
const PARTS_CALM: u64 = 150;
const MERGE_HOT: f64 = 0.9;
const MERGE_CALM: f64 = 0.7;
const CHAIN_HOT: f64 = 0.5;
const CHAIN_CALM: f64 = 0.25;
/// The highest bound on the rows of `wanted`, about 10 min of body fetch (docs/spec/flow.md, the limits table row 11):
/// above the bound no new NIP-77 session starts (`Neg::Hold`). collect takes a lower one from a small PostgreSQL share
/// (`Governor::with_wanted_max`).
pub const WANTED_MAX: u64 = 5_000_000;
/// A `governor` row older than this is no go-ahead: collect stopped or cannot write it.
pub(crate) const ROW_FRESH: Duration = Duration::from_secs(30);
/// The chain floor reads the chain times of this many acknowledged epochs: 1 min at the 2 s epoch.
const CHAIN_WINDOW: usize = 30;
/// Below this many chain times there is no floor: their p95 would be their slowest, and one slow chain at a start (a
/// cold cache) would hold a long epoch until 20 more came.
const CHAIN_MIN: usize = 20;
/// L reads the median of the chain times of this many epochs, the last ones: 12 s at the 2 s epoch, 1 min at the 10 s
/// one. Fewer have no median: a slow chain alone, or two or three of them, is no signal.
const CHAIN_RECENT: usize = 6;
/// The epoch is at least this many times the p95 chain time: a chain at 1/5 of its epoch has L 0.2, under the calm 0.25.
const CHAIN_FLOOR_FACTOR: u32 = 5;

/// The engine signals of one tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Signals {
    /// P: the most active parts in one partition of the database.
    pub parts: u64,
    /// M: the use of the merge pool, 0 to 1.
    pub merge_pool: f64,
    /// L: the longer of the median chain time of the last 6 epochs and half the age of the chain in flight at the tick,
    /// as a part of the epoch length; 0 when no epoch ended since the last tick and no chain is in flight.
    pub chain_ratio: f64,
    /// `DelayedInserts` since the last tick.
    pub delayed_inserts: u64,
    /// The inserts that ClickHouse refused since the last tick: `RejectedInserts` (too many parts) and the local
    /// `NOT_ENOUGH_SPACE` errors (free disk). No rule of the credit reads it: ClickHouse refuses for parts only past
    /// the delay, which is hot, and for free disk only below the guards of docs/spec/flow.md#disk. The row carries it
    /// for `InsertRejected` (docs/spec/flow.md#status).
    pub rejected_inserts: u64,
    /// The lowest free space of the disks of the storage policies, bytes.
    pub disk_free: u64,
    /// The rows of `wanted`.
    pub wanted: u64,
    /// The shortest epoch that the measured chain allows (`chain_floor`): 5 × the p95 chain time of the last 30
    /// acknowledged epochs, between `EPOCH_MIN` and `EPOCH_MAX`; `EPOCH_MIN` before the 20th.
    pub chain_floor: Duration,
}

/// Whether new NIP-77 sessions may start (docs/spec/flow.md#governor): `Hold` while `wanted` is above its bound. The
/// bound holds only the work that adds `wanted` rows: the body fetch that lowers them takes the credit as before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Neg {
    MayStart,
    Hold,
}

impl Neg {
    pub fn as_str(self) -> &'static str {
        match self {
            Neg::MayStart => "may_start",
            Neg::Hold => "hold",
        }
    }
}

/// What the governor sets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    /// The history credit, bytes, between 0 and the cap.
    pub credit: u64,
    pub epoch: Duration,
    pub live: Live,
    pub bulk: Bulk,
    pub disk: Disk,
    pub neg: Neg,
}

impl State {
    /// After every start: credit 0, the normal epoch, every live subscription read, bulk work waits for a calm tick,
    /// new NIP-77 sessions wait for the first read of `wanted`.
    pub const START: State = State {
        credit: 0,
        epoch: EPOCH_MIN,
        live: Live::Reading,
        bulk: Bulk::Pause,
        disk: Disk::None,
        neg: Neg::Hold,
    };

    fn with_credit(self, credit: u64) -> State {
        State { credit, ..self }
    }

    fn with_bulk(self, bulk: Bulk) -> State {
        State { bulk, ..self }
    }

    fn with_epoch(self, epoch: Duration) -> State {
        State { epoch, ..self }
    }

    /// The credit halves; below 1% of `max` it is 0 and bulk work pauses.
    fn halved(self, max: u64) -> State {
        let c = self.credit / 2;
        if c < max / 100 {
            self.with_credit(0).with_bulk(Bulk::Pause)
        } else {
            self.with_credit(c)
        }
    }
}

/// The branch of the rule that decided a tick: the reason of a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    CollectionGuard,
    HistoryGuard,
    PartsStop,
    Halve,
    EpochBack,
    CreditUp,
    DeadBand,
}

/// The hot conditions that hold, each as the words of a reason. Empty: the tick is not hot.
fn hot(s: &Signals) -> Vec<String> {
    let mut why = Vec::new();
    if s.parts > PARTS_HOT {
        why.push(format!("parts {} > {PARTS_HOT}", s.parts));
    }
    if s.merge_pool > MERGE_HOT {
        why.push(format!("merges {:.2} > {MERGE_HOT}", s.merge_pool));
    }
    if s.chain_ratio > CHAIN_HOT {
        why.push(format!("chain {:.2} > {CHAIN_HOT}", s.chain_ratio));
    }
    if s.delayed_inserts > 0 {
        why.push(format!("delayed inserts {} > 0", s.delayed_inserts));
    }
    why
}

fn calm(s: &Signals) -> bool {
    s.parts < PARTS_CALM && s.merge_pool < MERGE_CALM && s.chain_ratio < CHAIN_CALM
}

/// The rule of docs/spec/flow.md#governor, in its order of evaluation, and the branch it took. The epoch is never
/// below the chain floor, in every branch: a chain that takes a fixed time on a slow disk takes a smaller part of a
/// longer epoch.
fn rule(s: &Signals, now: &State, max: u64, wanted_max: u64, g: &Guards) -> (State, Rule) {
    // `wanted` holds new NIP-77 work and never the credit: the body fetch that lowers `wanted` takes history credit,
    // so a credit of 0 for a high `wanted` would stop history for good.
    let neg = if s.wanted > wanted_max {
        Neg::Hold
    } else {
        Neg::MayStart
    };
    let now = &State {
        neg,
        ..now.with_epoch(now.epoch.max(s.chain_floor))
    };
    let disk = g.disk(s.disk_free, now.disk);
    if disk == Disk::Collection {
        let next = State {
            credit: 0,
            live: Live::Closed,
            bulk: Bulk::Stop,
            disk,
            ..*now
        };
        return (next, Rule::CollectionGuard);
    }
    // Past the history guard the relays above the seen-on-no-other value close first.
    let live = if disk == Disk::History {
        Live::NoOtherClosed
    } else {
        Live::Reading
    };
    // `stop` holds only while the collection guard holds; after it bulk work waits for a calm tick like a pause.
    let bulk = match now.bulk {
        Bulk::Stop => Bulk::Pause,
        b => b,
    };
    let now = State {
        live,
        disk,
        bulk,
        ..*now
    };
    if disk == Disk::History {
        return (
            now.with_credit(0).with_bulk(Bulk::Pause),
            Rule::HistoryGuard,
        );
    }
    if s.parts > PARTS_STOP {
        return (now.with_credit(0).with_bulk(Bulk::Pause), Rule::PartsStop);
    }
    if !hot(s).is_empty() {
        return (now.halved(max), Rule::Halve);
    }
    if calm(s) {
        // Live latency is given back before history, down to the chain floor.
        if now.epoch > s.chain_floor {
            return (
                now.with_epoch((now.epoch / 2).max(s.chain_floor)),
                Rule::EpochBack,
            );
        }
        let credit = now.credit.saturating_add(max / 20).min(max);
        return (
            now.with_credit(credit).with_bulk(Bulk::MayStart),
            Rule::CreditUp,
        );
    }
    (now, Rule::DeadBand)
}

/// The next state from the signals of one tick, the state now, the history cap `max` and the bound on `wanted`
/// (docs/spec/flow.md#governor).
pub fn decide(s: &Signals, now: &State, max: u64, wanted_max: u64, g: &Guards) -> State {
    rule(s, now, max, wanted_max, g).0
}

const DAY_SPENT: &str = "day quota of transfer_per_month used, credit 0 until 00:00 UTC";

/// One tick with the memory of the caller.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub state: State,
    /// This tick ended with credit 0 and P > 300.
    pub pressed: bool,
    /// The reason of the change; `None` when the state did not change.
    pub reason: Option<String>,
}

/// `decide`, then the two rules of its caller. The monthly transfer: `day_spent`, history used the day's quota, sets the
/// credit to 0 (docs/spec/flow.md#transfer). The epoch: when the credit is 0 and P > 300 for two ticks in a row, the
/// epoch doubles, up to 10 s. `pressed`: the last tick ended with credit 0 and P > 300.
pub fn step(
    s: &Signals,
    now: &State,
    pressed: bool,
    max: u64,
    wanted_max: u64,
    g: &Guards,
    day_spent: bool,
) -> Step {
    let (mut next, rule) = rule(s, now, max, wanted_max, g);
    let cut = day_spent && next.credit > 0;
    if cut {
        next.credit = 0;
    }
    let pressed_now = next.credit == 0 && s.parts > PARTS_HOT;
    let doubled = pressed && pressed_now && next.epoch < EPOCH_MAX;
    if doubled {
        next.epoch = (next.epoch * 2).min(EPOCH_MAX);
    }
    let mut why = Vec::new();
    if now.epoch < s.chain_floor {
        why.push(format!(
            "epoch {:.1} s up to the chain floor {:.1} s (5 x chain p95)",
            now.epoch.as_secs_f64(),
            s.chain_floor.as_secs_f64()
        ));
    }
    if next.disk != now.disk {
        why.push(match next.disk {
            Disk::Collection => format!(
                "disk free {} B < {} B, collection guard",
                s.disk_free, g.collection
            ),
            Disk::History if now.disk == Disk::Collection => format!(
                "disk free {} B, above the collection guard, history guard",
                s.disk_free
            ),
            Disk::History => format!(
                "disk free {} B < {} B, history guard",
                s.disk_free, g.history
            ),
            Disk::None => format!("disk free {} B, above the guards", s.disk_free),
        });
    }
    let signals = || {
        format!(
            "parts {}, merges {:.2}, chain {:.2}",
            s.parts, s.merge_pool, s.chain_ratio
        )
    };
    match rule {
        Rule::CollectionGuard | Rule::HistoryGuard | Rule::DeadBand => {}
        Rule::Halve | Rule::CreditUp if cut => {}
        Rule::PartsStop => why.push(format!("parts {} > {PARTS_STOP}", s.parts)),
        Rule::Halve if next.credit == 0 => {
            why.push(format!("halve below 1% of max: {}", hot(s).join(", ")))
        }
        Rule::Halve => why.push(format!("halve: {}", hot(s).join(", "))),
        Rule::EpochBack => why.push(format!("calm: {}", signals())),
        Rule::CreditUp => why.push(format!("+5% (calm: {})", signals())),
    }
    if next.neg != now.neg {
        why.push(match next.neg {
            Neg::Hold => format!("wanted {} > {wanted_max}: no new NIP-77 session", s.wanted),
            Neg::MayStart => format!(
                "wanted {} <= {wanted_max}: NIP-77 sessions may start",
                s.wanted
            ),
        });
    }
    if cut {
        why.push(DAY_SPENT.to_owned());
    }
    if doubled {
        why.push(format!(
            "credit 0 and parts {} > {PARTS_HOT} for 2 ticks",
            s.parts
        ));
    }
    Step {
        state: next,
        pressed: pressed_now,
        reason: (next != *now).then(|| why.join("; ")),
    }
}

/// Whether the line of `next` is at `info`: a decision differs from that of the last such line, or the credit is 10
/// points of `max` away from it. Each step of the credit and of the epoch in between is `debug`
/// (docs/spec/code.md#logs).
fn decides(said: Option<&State>, next: &State, max: u64) -> bool {
    let Some(said) = said else {
        return true;
    };
    let moved = u128::from(said.credit.abs_diff(next.credit)) * 10;
    (said.live, said.bulk, said.disk, said.neg) != (next.live, next.bulk, next.disk, next.neg)
        || (moved > 0 && moved >= u128::from(max))
}

/// The source of the ticks. `None` ends `run`.
pub trait Clock {
    fn tick(&mut self) -> impl Future<Output = Option<SystemTime>> + Send;
}

/// The clock of a running collect: a tick every 10 s, at the wall time.
pub struct Every(tokio::time::Interval);

impl Every {
    pub fn new() -> Every {
        let mut interval = tokio::time::interval(TICK);
        // A late tick does not cause a burst of ticks after it.
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        Every(interval)
    }
}

impl Default for Every {
    fn default() -> Every {
        Every::new()
    }
}

impl Clock for Every {
    async fn tick(&mut self) -> Option<SystemTime> {
        self.0.tick().await;
        Some(SystemTime::now())
    }
}

/// An injected clock: each time sent is one tick; a closed channel ends the loop.
impl Clock for mpsc::Receiver<SystemTime> {
    async fn tick(&mut self) -> Option<SystemTime> {
        self.recv().await
    }
}

/// What one tick reads from both engines.
struct Reading {
    /// The active partitions of the database: P per table, the sizes of `"auto"` and the bytes of the record.
    partitions: Vec<PartitionSize>,
    merge_tasks: i64,
    merge_size: i64,
    /// The server uptime, seconds, and the engine counters since the server start.
    uptime: u64,
    delayed: u64,
    rejected: u64,
    volume: Volume,
    wanted: i64,
    /// The insert days marked for a locator rebuild.
    marked: usize,
}

/// The longest wait for ClickHouse in one tick (start value). The row of the tick is the heartbeat of collect, so an
/// engine that takes the read and never answers holds it no longer: half a tick, where the read takes some ms.
const READ_MAX: Duration = Duration::from_secs(5);

/// `recount`: `wanted` is counted by its rows, not by the counts beside it (the first read of collect's governor).
async fn read(store: &Store, recount: bool) -> Result<Reading, Error> {
    let at = "read the governor signals";
    let engine = tokio::time::timeout(READ_MAX, read_engine(store, at)).await;
    let (partitions, (merge_tasks, merge_size, uptime, delayed, rejected), volume) =
        engine.unwrap_or_else(|_| Err(ch_error(at)(clickhouse::error::Error::TimedOut)))?;
    let wanted = store
        .postgres_run(Again::Always, |pg| async move {
            if recount {
                wanted::recount(pg).await?;
            } else {
                wanted::fold(pg).await?;
            }
            wanted::count(pg).await
        })
        .await?;
    let marked = store
        .postgres_run(Again::Always, marked_day::list)
        .await?
        .len();
    Ok(Reading {
        partitions,
        merge_tasks,
        merge_size,
        uptime,
        delayed,
        rejected,
        volume,
        wanted,
        marked,
    })
}

/// What `read` takes from ClickHouse: the partitions, (the merge tasks, the size of their pool, the uptime, the delayed
/// and the rejected inserts), and the volume.
async fn read_engine(
    store: &Store,
    at: &str,
) -> Result<(Vec<PartitionSize>, (i64, i64, u64, u64, u64), Volume), Error> {
    let partitions = disk::partitions(store).await?;
    // One row of aggregates: a metric, an event or an error that has no row yet counts 0. A refusal for free disk
    // (code 243) leaves `RejectedInserts` as it was; `system.errors` counts it once per refused insert, and `remote = 0`
    // keeps the errors that this server raised (docs/spec/flow.md#governor, #1936).
    let counters = store
        .clickhouse()
        .query(
            "SELECT task, size, toUInt64(uptime()), delayed, parts + disk FROM \
             (SELECT sumIf(value, metric = 'BackgroundMergesAndMutationsPoolTask') AS task, \
                     sumIf(value, metric = 'BackgroundMergesAndMutationsPoolSize') AS size FROM system.metrics) AS m \
             CROSS JOIN (SELECT sumIf(value, event = 'DelayedInserts') AS delayed, \
                     sumIf(value, event = 'RejectedInserts') AS parts FROM system.events) AS e \
             CROSS JOIN (SELECT sumIf(value, name = 'NOT_ENOUGH_SPACE' AND remote = 0) AS disk \
                     FROM system.errors) AS r",
        )
        .fetch_one()
        .await
        .map_err(ch_error(at))?;
    Ok((partitions, counters, disk::volume(store).await?))
}

// The lint guards against a silent cut. A ratio or a REAL column needs a float; the loss in the last bits of a
// byte count does not change a rule.
#[allow(clippy::as_conversions)]
fn float(x: u64) -> f64 {
    x as f64
}

#[allow(clippy::as_conversions)]
fn real(x: f64) -> f32 {
    x as f32
}

fn ratio(a: u64, b: u64) -> f64 {
    if b == 0 { 0.0 } else { float(a) / float(b) }
}

fn int(x: u64) -> i64 {
    i64::try_from(x).unwrap_or(i64::MAX)
}

/// The loop of collect: ticks `governor` on `clock` until the clock ends. An engine error is logged and the loop goes
/// on; collect gives the governor a `Store` of its own, so its row never waits behind an epoch transaction.
pub async fn run(store: &Store, governor: &mut Governor, mut clock: impl Clock) {
    while let Some(at) = clock.tick().await {
        if let Err(e) = governor.tick(store, at).await {
            tracing::warn!(error = %e, "governor row not written");
        }
    }
}

/// The go-ahead of bulk work now. maintain, the jobs and the import call it before each block
/// (docs/spec/flow.md#give-up-order, step 3). While a session holds the collect lock it is `bulk` of the `governor` row
/// of collect (`go_ahead_at`). With no session on it no live collection is there to protect, so it is `bulk` of one
/// tick of a governor that no writer and no collect feed (docs/spec/flow.md#governor), under the disk guards of
/// `disk_free_min` and the parts limit; the tick writes the row with no `collect` key. A collect that takes the lock
/// after the read of the lock can have its first row replaced by the one of the tick: the next block then reads the
/// job's own row, until the next tick of collect (10 s). A lock, a row or engines that cannot be read, and a row that
/// cannot be written, are no go-ahead: `pause`.
pub async fn go_ahead(store: &Store, disk_free_min: DiskFreeMin) -> Bulk {
    let decided = match store.collect_locked().await {
        Ok(true) => store
            .postgres_run(Again::Always, row::read)
            .await
            .map(|r| go_ahead_at(r.as_ref(), SystemTime::now())),
        Ok(false) => tick_alone(store, disk_free_min, SystemTime::now())
            .await
            .map(|state| state.bulk),
        Err(e) => Err(e),
    };
    decided.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "governor: no go-ahead");
        Bulk::Pause
    })
}

/// Whether a disk guard holds now: then no go-ahead comes until space is free. A job that needs no space, or that frees
/// some, does not wait for it (docs/spec/flow.md#disk).
pub async fn disk_guarded(store: &Store, disk_free_min: DiskFreeMin) -> Result<bool, Error> {
    let volume = disk::volume(store).await?;
    let partitions = disk::partitions(store).await?;
    let guards = disk::thresholds(disk_free_min.value(volume, &partitions));
    // With a guard as the last state, so that it ends where it ends for the governor.
    Ok(guards.disk(volume.free, Disk::History) != Disk::None)
}

/// The turns of two jobs of one process (docs/spec/code.md#maintain-jobs): a long job takes one for each of its steps,
/// so a job that waits for a turn goes between two of them. The first that asks goes first.
#[derive(Debug, Default)]
pub struct Turns(Mutex<()>);

/// A turn, until its drop.
pub type Turn<'t> = MutexGuard<'t, ()>;

impl Turns {
    pub async fn take(&self) -> Turn<'_> {
        self.0.lock().await
    }
}

/// The turn of one step of a bulk job that has the go-ahead; `None` with no `turns`, for a job that shares the engine
/// with no other one of its process. The error is what the governor said: ask again later. The turn comes first, so the
/// go-ahead is as new as the step, and a wait for the go-ahead holds no turn.
pub async fn may_start<'t>(
    store: &Store,
    disk_free_min: DiskFreeMin,
    turns: Option<&'t Turns>,
) -> Result<Option<Turn<'t>>, Bulk> {
    let turn = match turns {
        Some(turns) => Some(turns.take().await),
        None => None,
    };
    match go_ahead(store, disk_free_min).await {
        Bulk::MayStart => Ok(turn),
        bulk => Err(bulk),
    }
}

/// One tick at `at` of a governor that no writer and no collect feed: that of a job, and that of maintain where the
/// file runs no collect, so that `status` and the disk rules have a row to read (docs/spec/flow.md#governor).
pub async fn tick_alone(
    store: &Store,
    disk_free_min: DiskFreeMin,
    at: SystemTime,
) -> Result<State, Error> {
    // Boxed: the future of a tick is large, and every caller of the go-ahead would hold it in its own.
    Box::pin(Governor::alone(disk_free_min).tick(store, at)).await
}

/// The go-ahead that `row` gives at `now` on the host clock, the clock collect writes `at` with: its `bulk`, but
/// `pause` for an absent row and for a row more than 30 s older or ahead of `now`. The clock is a parameter so that a
/// test decides the 30 s edge on a time it holds, not on how long its host takes.
pub fn go_ahead_at(row: Option<&row::Governor>, now: SystemTime) -> Bulk {
    match row {
        Some(r) if fresh(r, now) => r.bulk,
        _ => Bulk::Pause,
    }
}

/// `row` is at most 30 s older or ahead of `now`: it is of a governor that ticks.
pub(crate) fn fresh(row: &row::Governor, now: SystemTime) -> bool {
    let age = now
        .duration_since(row.at)
        .unwrap_or_else(|ahead| ahead.duration());
    age <= ROW_FRESH
}

// docs/spec/config.md#resources.
/// What the configuration sets for the governor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The history cap, bytes.
    pub max: u64,
    pub disk_free_min: DiskFreeMin,
    /// `transfer_per_month`, bytes; 0 is no limit.
    pub transfer_per_month: u64,
}

/// The chain times that a writer publishes (`Writer::chain_times`). A value and not a queue: a tick that comes late
/// reads what one in time would have read, and a time needs nobody to pass it on.
#[derive(Clone, Debug, Default)]
pub struct ChainTimes {
    /// Those of the last `CHAIN_WINDOW` acknowledged epochs, oldest first.
    last: VecDeque<Duration>,
    /// The acknowledged epochs of this writer: a tick that finds more than the one before knows that a chain ended.
    ended: u64,
}

impl ChainTimes {
    /// An epoch was acknowledged after a chain of `time`.
    pub fn push(&mut self, time: Duration) {
        if self.last.len() == CHAIN_WINDOW {
            self.last.pop_front();
        }
        self.last.push_back(time);
        self.ended += 1;
    }
}

/// The state of the governor between ticks: its handles and the memory of the rule.
pub struct Governor {
    credit: Credit,
    limits: Limits,
    /// The governor of the tick of a job (`alone`): at a `disk_free_min` of 0 its row keeps the value it has (`tick`),
    /// and it takes the counts of `wanted` as they are.
    job: bool,
    /// The bound on `wanted`: `WANTED_MAX`, or that of `with_wanted_max`; in the tick of a job that of the row.
    wanted_max: u64,
    /// The sockets count the bytes they receive; the governor takes them at each tick.
    received: Received,
    /// The count of the month; `None` until the first tick reads it from the row.
    month: Option<MonthCount>,
    /// The chain times of the writer: L and the chain floor.
    chain_times: watch::Receiver<ChainTimes>,
    /// The writer publishes the time at which the chain took the epoch in flight, and `None` at its acknowledgement.
    chain_running: watch::Receiver<Option<SystemTime>>,
    /// `ChainTimes::ended` at the last tick.
    chains_ended: u64,
    /// The epoch length the writer uses.
    epoch_tx: watch::Sender<Duration>,
    metrics: StoreMetrics,
    state: State,
    pressed: bool,
    reason: String,
    /// The state of the last line at `info`; that of the row in the tick of a job, which starts with no state.
    said: Option<State>,
    /// Since when the credit is 0; `None` while it is not, and for a governor with no history pool.
    zero_since: Option<SystemTime>,
    /// The last signals and sizes read; a tick that cannot read the engines writes these. `None` before the first
    /// read: no row is written then, as the row would give an unread disk and `wanted` as facts.
    last: Option<(Signals, Sizes)>,
    // docs/spec/flow.md#status.
    /// The `collect` part of the row: the summary that collect builds at its own tick.
    collect: watch::Receiver<serde_json::Value>,
    /// The engine counters at the last read; `None` before the first.
    counters: Option<Counters>,
}

impl Governor {
    /// A governor that no writer feeds (the tick of a job while collect is stopped) gets the two chain receivers of
    /// senders it dropped: no chain is in flight, so L is 0. `collect` gives the `collect` part of the row; a governor
    /// that no collect feeds gets the receiver of a dropped sender of `null`, and its row keeps the part as it was.
    #[allow(
        clippy::too_many_arguments,
        reason = "one handle per input of the governor, each from another owner"
    )]
    pub fn new(
        credit: Credit,
        limits: Limits,
        received: Received,
        chain_times: watch::Receiver<ChainTimes>,
        chain_running: watch::Receiver<Option<SystemTime>>,
        epoch_tx: watch::Sender<Duration>,
        collect: watch::Receiver<serde_json::Value>,
        metrics: StoreMetrics,
    ) -> Governor {
        credit.set(State::START.credit);
        epoch_tx.send_replace(State::START.epoch);
        Governor {
            credit,
            limits,
            job: false,
            wanted_max: WANTED_MAX,
            received,
            month: None,
            chain_times,
            chain_running,
            chains_ended: 0,
            epoch_tx,
            metrics,
            state: State::START,
            pressed: false,
            reason: "start".to_owned(),
            said: None,
            zero_since: None,
            last: None,
            collect,
            counters: None,
        }
    }

    /// The governor of the tick of a job while no session holds the collect lock (`go_ahead`): no writer feeds it, so
    /// L is 0; no collect feeds it, so its row keeps the `collect` part; and with no history pool its cap and credit
    /// are 0. Its tick starts from `State::START`, as the first tick of collect's governor, but takes the counts of
    /// `wanted` as they are: each block of the job has such a tick, and a count of the rows reads the whole table.
    fn alone(disk_free_min: DiskFreeMin) -> Governor {
        let limits = Limits {
            max: 0,
            disk_free_min,
            transfer_per_month: 0,
        };
        let governor = Governor::new(
            Pool::new(0, 0, 0).credit(),
            limits,
            Received::default(),
            watch::channel(ChainTimes::default()).1,
            watch::channel(None).1,
            watch::channel(EPOCH_MIN).0,
            watch::channel(serde_json::Value::Null).1,
            StoreMetrics::default(),
        );
        Governor {
            job: true,
            ..governor
        }
    }

    /// The governor whose bound on `wanted` is `rows`: collect gives the one of its PostgreSQL share
    /// (docs/spec/flow.md#wanted-share).
    pub fn with_wanted_max(self, rows: u64) -> Governor {
        Governor {
            wanted_max: rows,
            ..self
        }
    }

    /// One tick at `at`: read, decide, set the credit and the epoch, write the row and the metrics. An engine that
    /// cannot be read halves the credit and holds new NIP-77 sessions: no signal is no proof of calm. Before the first
    /// read no row is written: an old or absent row is no go-ahead. The count of the month comes from the row at the
    /// first tick, so a restart keeps the bytes used; until that read succeeds no tick decides. The error is the one of
    /// a row read or upsert.
    ///
    /// The row gives the `disk_free_min` of the tick, the one source of the thresholds for `status` and the alerts. A
    /// prune takes it from the engine refusal, which reads 0 while no maintain has written it: that 0 is no threshold
    /// to show, so the tick of a job at 0 leaves the value of the row as it was.
    ///
    /// The tick is also the look of collect at its engines, which `/readyz` gives.
    pub async fn tick(&mut self, store: &Store, at: SystemTime) -> Result<State, Error> {
        let ticked = self.tick_of(store, at).await;
        if let Err(e) = &ticked {
            self.metrics.engines.looked(Err::<(), _>(e.line()));
        }
        ticked
    }

    async fn tick_of(&mut self, store: &Store, at: SystemTime) -> Result<State, Error> {
        let cap = self.limits.transfer_per_month;
        let mut kept_free_min = None;
        let month = match self.month {
            Some(m) => m,
            None => {
                let row = store.postgres_run(Again::Always, row::read).await?;
                if self.job {
                    self.said = row.as_ref().map(|r| State {
                        credit: u64::try_from(r.credit).unwrap_or(0),
                        live: r.live,
                        bulk: r.bulk,
                        disk: r.guard,
                        ..State::START
                    });
                }
                let stages = row.map(|r| r.stages).unwrap_or_default();
                if self.job {
                    kept_free_min = stages["store"]["disk_free_min_bytes"].as_u64();
                    // The bound of the last collect: a job knows no PostgreSQL share.
                    if let Some(rows) = stages["store"]["wanted_max"].as_u64() {
                        self.wanted_max = rows;
                    }
                }
                serde_json::from_value(stages["transfer"].clone())
                    .unwrap_or_else(|_| MonthCount::start(at))
            }
        };
        let (live, history) = self.received.take();
        let month = month.at(at).add(live, history);
        self.month = Some(month);
        let spent = month.spent(cap);
        let max = self.limits.max;
        // The chain in flight first: the writer publishes the time of a chain before it ends the flight, so a chain
        // that ends between the two reads is in one of them.
        let running = *self.chain_running.borrow();
        let (floor, chain) = {
            let ChainTimes { last, ended } = &*self.chain_times.borrow();
            let since = std::mem::replace(&mut self.chains_ended, *ended) != *ended;
            (
                chain_floor(last),
                chain_ratio(last, since, running, at, self.state.epoch),
            )
        };
        // The first read of the counters is only the base of the next difference.
        let based = self.counters.is_some();
        // The first read of collect's governor counts the rows of `wanted`: a restore leaves other counts beside them
        // (`wanted::recount`).
        let recount = !self.job && !based;
        let (next, pressed, reason, read) = match read(store, recount).await {
            Ok(r) => {
                let s = self.signals(&r, chain, floor);
                let mut sizes = Sizes::of(self.limits.disk_free_min, r.volume, &r.partitions, at);
                let guards = self.guards(r.volume, sizes.disk_free_min_bytes);
                if sizes.disk_free_min_bytes == 0 {
                    sizes.disk_free_min_bytes = kept_free_min.unwrap_or(0);
                }
                let step = step(
                    &s,
                    &self.state,
                    self.pressed,
                    max,
                    self.wanted_max,
                    &guards,
                    spent,
                );
                (step.state, step.pressed, step.reason, Some((s, sizes)))
            }
            Err(e) => {
                self.metrics.engines.looked(Err::<(), _>(e.line()));
                tracing::warn!(error = %e, "governor: the engines cannot be read");
                // No read is no proof that `wanted` is under its bound either.
                let mut next = State {
                    neg: Neg::Hold,
                    ..self.state.halved(max)
                };
                if spent {
                    next.credit = 0;
                }
                let reason =
                    (next != self.state).then(|| format!("halve: engine read failed: {e}"));
                (next, self.pressed, reason, None)
            }
        };
        if let Some(reason) = reason {
            macro_rules! line {
                ($level:ident) => {
                    tracing::$level!(
                        credit = next.credit,
                        epoch_ms = next.epoch.as_millis(),
                        live = next.live.as_str(),
                        bulk = next.bulk.as_str(),
                        disk = next.disk.as_str(),
                        neg = next.neg.as_str(),
                        %reason,
                        "governor"
                    )
                };
            }
            // The row has no `neg`, and a job starts no NIP-77 session.
            let said = self.said.map(|s| match self.job {
                true => State { neg: next.neg, ..s },
                false => s,
            });
            if decides(said.as_ref(), &next, max) {
                line!(info);
                self.said = Some(next);
            } else {
                line!(debug);
            }
            self.reason = reason;
        }
        self.credit.set(next.credit);
        self.zero_since = (max > 0 && next.credit == 0).then(|| self.zero_since.unwrap_or(at));
        if next.epoch != self.state.epoch {
            self.epoch_tx.send_replace(next.epoch);
        }
        self.state = next;
        self.pressed = pressed;
        let known = read.is_some();
        // The delayed and rejected inserts of this tick: none known when the counters were not read now or had no base.
        let tick_counts = read
            .as_ref()
            .filter(|_| based)
            .map(|(s, _)| (s.delayed_inserts, s.rejected_inserts));
        if known {
            self.last = read;
        }
        self.metrics
            .governor_credit_ratio
            .set(ratio(next.credit, max));
        self.metrics.epoch_seconds.set(next.epoch.as_secs_f64());
        let Some((s, sizes)) = &self.last else {
            return Ok(next);
        };
        let Counters {
            delayed, rejected, ..
        } = self.counters.unwrap_or_default();
        let mut stages = serde_json::json!({
            "transfer": month,
            "store": sizes,
        });
        // `status` judges `wanted` against the bound of this tick (docs/spec/flow.md#status).
        stages["store"]["wanted_max"] = self.wanted_max.into();
        if let Some((delayed_tick, rejected_tick)) = tick_counts {
            stages["store"]["delayed_inserts"] = delayed_tick.into();
            stages["store"]["rejected_inserts"] = rejected_tick.into();
        }
        if let Some(since) = self.zero_since {
            stages["store"]["credit_zero_since_ms"] = unix_ms(since).into();
        }
        // The limit of the epoch transaction, which the writer sets on the metrics that collect gives both: the row
        // carries it for `CommitSlow` (docs/spec/flow.md#commit-limit). 0: no writer, or no transaction yet.
        let commit_limit =
            Duration::try_from_secs_f64(self.metrics.epoch_commit_limit_seconds.get())
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        if commit_limit > 0 {
            stages["store"]["commit_limit_ms"] = commit_limit.into();
        }
        if let Some(part) = self.collect_part() {
            stages["collect"] = part;
        }
        let g = row::Governor {
            at,
            credit: int(next.credit),
            cap: int(max),
            epoch_ms: i32::try_from(next.epoch.as_millis()).unwrap_or(i32::MAX),
            live: next.live,
            bulk: next.bulk,
            guard: next.disk,
            p: known.then(|| real(float(s.parts))),
            m: known.then(|| real(s.merge_pool)),
            l: known.then(|| real(s.chain_ratio)),
            delayed: int(delayed),
            rejected: int(rejected),
            disk_free: int(s.disk_free),
            wanted: int(s.wanted),
            reason: self.reason.clone(),
            stages,
        };
        // The upsert writes the same row again: it runs again after an end of its connection.
        store
            .postgres_run(Again::Always, |pg| row::upsert(pg, &g))
            .await?;
        if known {
            self.metrics.engines.looked(Ok(()));
        }
        Ok(next)
    }

    /// The last value of collect, also after its sender dropped; `None` for `null` (no value yet): no key, so the
    /// upsert keeps the part of the row (a JSON `null` would replace it).
    fn collect_part(&self) -> Option<serde_json::Value> {
        let part = self.collect.borrow().clone();
        (!part.is_null()).then_some(part)
    }

    /// The thresholds of this tick on `volume`; sets the disk metrics.
    fn guards(&self, volume: Volume, disk_free_min: u64) -> Guards {
        let g = disk::thresholds(disk_free_min);
        self.metrics.disk_free_ratio.set(volume.free_ratio());
        self.metrics.disk_free_min_bytes.set(int(g.refuse));
        g
    }

    /// The signals of a reading; updates the counter memory and the engine metrics.
    fn signals(&mut self, r: &Reading, chain_ratio: f64, chain_floor: Duration) -> Signals {
        let now = Counters {
            uptime: r.uptime,
            delayed: r.delayed,
            rejected: r.rejected,
        };
        // The first read is the base.
        let (delayed, rejected) = self.counters.map_or((0, 0), |last| now.since(&last));
        self.counters = Some(now);
        let mut per_table = BTreeMap::<&str, u64>::new();
        for p in &r.partitions {
            let n = per_table.entry(&p.table).or_default();
            *n = (*n).max(p.parts);
        }
        let parts = per_table.values().copied().max().unwrap_or(0);
        let merges = u64::try_from(r.merge_tasks).unwrap_or(0);
        let size = u64::try_from(r.merge_size).unwrap_or(0);
        let wanted = u64::try_from(r.wanted).unwrap_or(0);
        let s = Signals {
            parts,
            merge_pool: ratio(merges, size),
            chain_ratio,
            delayed_inserts: delayed,
            rejected_inserts: rejected,
            disk_free: r.volume.free,
            wanted,
            chain_floor,
        };
        let m = &self.metrics;
        m.parts_max.clear();
        for (table, n) in per_table {
            m.parts_max
                .get_or_create(&TableLabel {
                    table: table.to_owned(),
                })
                .set(int(n));
        }
        m.merge_pool_ratio.set(s.merge_pool);
        m.inserts_delayed_total.inc_by(delayed);
        m.inserts_rejected_total.inc_by(rejected);
        m.wanted_rows.set(r.wanted);
        m.days_marked
            .set(i64::try_from(r.marked).unwrap_or(i64::MAX));
        s
    }
}

/// L at the tick `at` (docs/spec/flow.md#governor): the longer of the median (the nearest rank) of the last
/// `CHAIN_RECENT` of `chains` and half the age of the chain that took its epoch at `running`, / the epoch length. So L
/// is above 0.5 with 4 slow chains of 6, or with one that is older than its epoch, never with one slow chain that
/// ended. A chain stuck in a disk stall writes no part and delays no insert, so only its age shows it. With no chain in
/// flight and none `ended` since the last tick nothing waits on the disk (a paused or closed writer keeps its old
/// times), and L is 0. A wall clock set back gives an age of 0.
fn chain_ratio(
    chains: &VecDeque<Duration>,
    ended: bool,
    running: Option<SystemTime>,
    at: SystemTime,
    epoch: Duration,
) -> f64 {
    if !ended && running.is_none() {
        return 0.0;
    }
    let recent: VecDeque<Duration> = chains.iter().rev().take(CHAIN_RECENT).copied().collect();
    let median = if recent.len() == CHAIN_RECENT {
        nearest_rank(&recent, 50)
    } else {
        Duration::ZERO
    };
    let age = running
        .and_then(|taken| at.duration_since(taken).ok())
        .unwrap_or_default();
    median.max(age / 2).as_secs_f64() / epoch.as_secs_f64()
}

/// The chain floor of the chain times `chains` (docs/spec/flow.md#chain-floor): 5 × their p95 (the nearest rank),
/// between `EPOCH_MIN` and `EPOCH_MAX`; `EPOCH_MIN` with fewer than `CHAIN_MIN` times. Why the p95 and not the median
/// of L: the floor must hold for nearly every chain, or L passes 0.25 again at the next slow one.
fn chain_floor(chains: &VecDeque<Duration>) -> Duration {
    if chains.len() < CHAIN_MIN {
        return EPOCH_MIN;
    }
    (nearest_rank(chains, 95) * CHAIN_FLOOR_FACTOR).clamp(EPOCH_MIN, EPOCH_MAX)
}

/// The nearest-rank `percent` percentile of `times`: the smallest time with at least `percent`% of the times at or
/// below it; 0 with no time. The chain floor, L and the limit of the epoch transaction (`writer::commit_limit`) use it.
pub(crate) fn nearest_rank(times: &VecDeque<Duration>, percent: usize) -> Duration {
    let mut sorted: Vec<Duration> = times.iter().copied().collect();
    sorted.sort_unstable();
    (sorted.len() * percent)
        .div_ceil(100)
        .checked_sub(1)
        .and_then(|i| sorted.get(i))
        .copied()
        .unwrap_or_default()
}

/// The sizes of the `store` part of the row, under its keys (docs/spec/flow.md#status).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct Sizes {
    /// `disk::table_bytes`: the active parts of the record and of what is derived from it.
    tables_bytes: u64,
    /// The disk of the storage policies with the lowest free space.
    volume_bytes: u64,
    /// `disk_free_min` of the tick: every threshold of docs/spec/flow.md#disk is a multiple of it.
    disk_free_min_bytes: u64,
    /// The partition that `"auto"` follows; no key when it follows none.
    #[serde(skip_serializing_if = "Option::is_none")]
    largest_partition: Option<Largest>,
    /// The partition with the most active parts, whose count is P; no key with no partition.
    #[serde(skip_serializing_if = "Option::is_none")]
    most_parts: Option<MostParts>,
    months: Months,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct Largest {
    table: String,
    partition: String,
    bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct MostParts {
    table: String,
    partition: String,
}

// docs/spec/flow.md#disk, "Freeing space under the guards".
/// The whole `created_at` months of `events` and `sightings` before the current one, which `prune --before` drops at
/// once under every guard.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
struct Months {
    count: usize,
    events_bytes: u64,
    sightings_bytes: u64,
    /// The first `MONTHS_NAMED` of them, the oldest first.
    oldest: Vec<MonthSize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct MonthSize {
    /// `YYYY-MM`, or `before 2020` for the one partition of every earlier month.
    month: String,
    events_bytes: u64,
    sightings_bytes: u64,
}

/// The months that the row names one by one: a list prints its count and its first three items
/// (docs/spec/cli.md#first-screen).
const MONTHS_NAMED: usize = 3;

impl Months {
    fn of(partitions: &[PartitionSize], at: SystemTime) -> Months {
        let now = calendar::partition(at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()));
        let mut sizes = BTreeMap::<u32, (u64, u64)>::new();
        for p in partitions.iter().filter(|p| p.record) {
            let Some(month) = p.partition.parse().ok().filter(|m| *m < now) else {
                continue;
            };
            // From 2040: no month of the past, though its value is 1.
            if month == calendar::FROM_2040 {
                continue;
            }
            let size = match p.table.as_str() {
                "events" => &mut sizes.entry(month).or_default().0,
                "sightings" => &mut sizes.entry(month).or_default().1,
                _ => continue,
            };
            *size = size.saturating_add(p.bytes);
        }
        Months {
            count: sizes.len(),
            events_bytes: sizes.values().map(|s| s.0).sum(),
            sightings_bytes: sizes.values().map(|s| s.1).sum(),
            oldest: sizes
                .iter()
                .take(MONTHS_NAMED)
                .map(|(month, (events, sightings))| MonthSize {
                    month: calendar::partition_name(*month),
                    events_bytes: *events,
                    sightings_bytes: *sightings,
                })
                .collect(),
        }
    }
}

impl Sizes {
    /// The sizes of one reading at `at`, so `"auto"` follows a partition that grows.
    fn of(min: DiskFreeMin, volume: Volume, partitions: &[PartitionSize], at: SystemTime) -> Sizes {
        Sizes {
            tables_bytes: disk::table_bytes(partitions),
            volume_bytes: volume.total,
            disk_free_min_bytes: min.value(volume, partitions),
            largest_partition: min.follows(partitions).map(|p| Largest {
                table: p.table.clone(),
                partition: p.partition.clone(),
                bytes: p.bytes,
            }),
            most_parts: partitions
                .iter()
                .max_by_key(|p| p.parts)
                .map(|p| MostParts {
                    table: p.table.clone(),
                    partition: p.partition.clone(),
                }),
            months: Months::of(partitions, at),
        }
    }
}

/// The engine counters of delayed and of refused inserts (`DelayedInserts`; `RejectedInserts` with the local
/// `NOT_ENOUGH_SPACE` errors), counted since the server start, and the server uptime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counters {
    uptime: u64,
    delayed: u64,
    rejected: u64,
}

impl Counters {
    /// The delayed and rejected inserts since the read `last`. A server restart starts the counters and the uptime
    /// again from 0: after it every count is new. A restart is missed only when the new server has run longer than
    /// the old one had and has counted as much.
    fn since(&self, last: &Counters) -> (u64, u64) {
        let restarted = self.uptime < last.uptime
            || self.delayed < last.delayed
            || self.rejected < last.rejected;
        if restarted {
            (self.delayed, self.rejected)
        } else {
            (
                self.delayed.saturating_sub(last.delayed),
                self.rejected.saturating_sub(last.rejected),
            )
        }
    }
}

#[cfg(test)]
mod logs {
    use super::{Bulk, Disk, Live, Neg, State, decides};

    // Property: of 60 ticks whose credit wobbles by less than 10 points, and of which one changes `bulk`, two lines are
    // at `info`: the first and that of the change. Each other decision gives one too, and the credit at 10 points and
    // not at one byte less; with no history pool the credit never does. Source of truth: docs/spec/code.md#logs.
    #[test]
    fn governor_line_on_change() {
        const MAX: u64 = 1_000;
        let base = State {
            credit: 500,
            live: Live::Reading,
            bulk: Bulk::MayStart,
            disk: Disk::None,
            neg: Neg::MayStart,
            ..State::START
        };
        let mut said = None;
        let mut lines = Vec::new();
        for tick in 0..60_u64 {
            let next = State {
                credit: 500 + tick % 3 * 49,
                bulk: [Bulk::MayStart, Bulk::Pause][usize::from(tick >= 30)],
                ..base
            };
            if decides(said.as_ref(), &next, MAX) {
                lines.push(tick);
                said = Some(next);
            }
        }
        assert_eq!(lines, [0, 30]);

        let news = |next: State, max| decides(Some(&base), &next, max);
        assert!(!news(base, MAX));
        let mut other = [base; 3];
        other[0].live = Live::Closed;
        other[1].disk = Disk::History;
        other[2].neg = Neg::Hold;
        for next in other {
            assert!(news(next, MAX), "{next:?}");
        }
        for (credit, is) in [(400, true), (401, false), (599, false), (600, true)] {
            assert_eq!(news(base.with_credit(credit), MAX), is, "{credit}");
        }
        assert!(!news(base, 0));
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use super::{Counters, DiskFreeMin, PartitionSize, Sizes, Volume, chain_floor, chain_ratio};

    // Property: the `store` part of a reading holds the bytes of every table, the volume, `disk_free_min` with the
    // partition that `"auto"` follows (the largest one of a record table, also when the 10 GB floor is above it), the
    // partition with the most parts, and the whole months before the current one of `events` and `sightings`: their
    // count and sizes, and the oldest three by name. A size, a percent and a record with no partition name no largest
    // partition; the partition from 2040, the current month and the months of other tables are no month to drop.
    // Source of truth: the first column of the table of docs/spec/flow.md#disk (150 GB gives 180 GB), its 10 GB floor,
    // the keys of docs/spec/flow.md#status; the sums and 15% of 1 TB by hand.
    #[test]
    fn sizes_of_a_reading() {
        const GB: u64 = 1_000_000_000;
        // 2027-05-12.
        let at = UNIX_EPOCH + Duration::from_millis(1_810_112_043_000);
        let volume = Volume {
            free: 400 * GB,
            total: 1_000 * GB,
        };
        let part = |table: &str, partition: &str, parts, gb: u64, record| PartitionSize {
            table: table.to_owned(),
            partition: partition.to_owned(),
            parts,
            bytes: gb * GB,
            record,
        };
        let full = [
            part("events", "0", 1, 1, true),
            part("events", "1", 1, 2, true),
            part("events", "202701", 1, 10, true),
            part("events", "202702", 1, 20, true),
            part("events", "202704", 1, 90, true),
            part("events", "202705", 4, 150, true),
            part("sightings", "202702", 1, 7, true),
            part("sightings", "202705", 9, 40, true),
            part("wanted_log", "202701", 1, 3, true),
            part("sessions", "tuple()", 2, 200, false),
            part("tags", "202705", 5, 500, false),
        ];
        let small = [part("events", "202705", 2, 5, true)];
        let none = serde_json::json!({ "count": 0, "events_bytes": 0, "sightings_bytes": 0, "oldest": [] });
        let month = |month: &str, events: u64, sightings: u64| serde_json::json!({ "month": month, "events_bytes": events * GB, "sightings_bytes": sightings * GB });
        let largest = |bytes: u64| serde_json::json!({ "table": "events", "partition": "202705", "bytes": bytes * GB });
        let most = |table: &str| serde_json::json!({ "table": table, "partition": "202705" });
        let cases = [
            (
                DiskFreeMin::Auto,
                &full[..],
                serde_json::json!({ "tables_bytes": 1_023 * GB, "volume_bytes": 1_000 * GB,
                    "disk_free_min_bytes": 180 * GB, "largest_partition": largest(150), "most_parts": most("sightings"),
                    "months": { "count": 4, "events_bytes": 121 * GB, "sightings_bytes": 7 * GB,
                                "oldest": [month("before 2020", 1, 0), month("2027-01", 10, 0), month("2027-02", 20, 7)] } }),
            ),
            (
                DiskFreeMin::Auto,
                &small[..],
                serde_json::json!({ "tables_bytes": 5 * GB, "volume_bytes": 1_000 * GB,
                    "disk_free_min_bytes": 10 * GB, "largest_partition": largest(5), "most_parts": most("events"),
                    "months": none }),
            ),
            (
                DiskFreeMin::Auto,
                &[],
                serde_json::json!({ "tables_bytes": 0, "volume_bytes": 1_000 * GB, "disk_free_min_bytes": 10 * GB,
                    "months": none }),
            ),
            (
                DiskFreeMin::Bytes(200 * GB),
                &small[..],
                serde_json::json!({ "tables_bytes": 5 * GB, "volume_bytes": 1_000 * GB,
                    "disk_free_min_bytes": 200 * GB, "most_parts": most("events"), "months": none }),
            ),
            (
                DiskFreeMin::Percent(15),
                &small[..],
                serde_json::json!({ "tables_bytes": 5 * GB, "volume_bytes": 1_000 * GB,
                    "disk_free_min_bytes": 150 * GB, "most_parts": most("events"), "months": none }),
            ),
        ];
        for (min, parts, want) in cases {
            let got = serde_json::to_value(Sizes::of(min, volume, parts, at)).unwrap();
            assert_eq!(got, want, "{min:?}");
        }
    }

    // Property: the counts of a tick are the growth since the last read; after a server restart (a lower uptime, or
    // a counter below its last value) every count since the restart.
    // Source of truth: docs/spec/flow.md#governor (the governor uses the difference of the last value); ClickHouse
    // counts `system.events` and `uptime()` from 0 at each server start. The case of PR #1103's review: last 7,
    // restart, 9 delayed inserts, read 9: 9, not 2.
    #[test]
    fn counter_since() {
        let c = |uptime, delayed, rejected| Counters {
            uptime,
            delayed,
            rejected,
        };
        let cases = [
            (c(100, 7, 1), c(110, 7, 1), (0, 0)),
            (c(100, 7, 1), c(110, 12, 3), (5, 2)),
            (c(100, 7, 1), c(5, 9, 0), (9, 0)),
            (c(100, 7, 1), c(5, 0, 0), (0, 0)),
            (c(100, 7, 1), c(200, 3, 1), (3, 1)),
            (c(100, 0, 0), c(110, 3, 0), (3, 0)),
        ];
        for (last, now, want) in cases {
            assert_eq!(now.since(&last), want, "{now:?} after {last:?}");
        }
    }

    // Property: L is the longer of the median of the last 6 chain times and half the age of the chain in flight, over
    // the epoch length: one slow chain, or three of 6, are not hot, four are; a chain is hot once it is older than its
    // epoch, and still calm at a third of it; fewer than 6 times have no median; older times than the last 6 do not
    // count; 0 with no chain in flight and none ended (a paused writer, or no writer at all), whatever the old times
    // are. Source of truth: the L row and the hot (0.5) and calm (0.25) thresholds of docs/spec/flow.md#governor, by
    // hand per case.
    #[test]
    fn chain_ratio_cases() {
        let at = UNIX_EPOCH + Duration::from_secs(1_000);
        let ago = |ms| Some(at - Duration::from_millis(ms));
        // The chain times in ms, one ended in the tick, the chain in flight taken this long ago, epoch s, L.
        type Case<'a> = (&'a [u64], bool, Option<SystemTime>, u64, f64);
        let cases: [Case<'_>; 15] = [
            (&[], false, None, 2, 0.0),
            (&[], false, None, 10, 0.0),
            (&[9_000; 6], false, None, 2, 0.0),
            (&[9_000], true, None, 2, 0.0),
            (&[9_000; 5], true, None, 2, 0.0),
            (&[200; 6], true, None, 2, 0.1),
            (&[200, 200, 200, 200, 200, 9_000], true, None, 2, 0.1),
            (&[200, 9_000, 200, 9_000, 200, 9_000], true, None, 2, 0.1),
            (&[200, 9_000, 9_000, 9_000, 200, 9_000], true, None, 2, 4.5),
            (
                &[9_000, 9_000, 9_000, 100, 200, 300, 400, 500, 600],
                true,
                None,
                2,
                0.15,
            ),
            (&[1_500; 6], false, ago(100), 10, 0.15),
            (&[], false, ago(3_300), 10, 0.165),
            (&[200; 6], true, ago(10_000), 10, 0.5),
            (&[200; 6], false, ago(10_200), 10, 0.51),
            (&[200; 6], true, Some(at + Duration::from_secs(1)), 2, 0.1),
        ];
        for (chains, ended, running, epoch, want) in cases {
            let times = chains.iter().map(|m| Duration::from_millis(*m)).collect();
            let got = chain_ratio(&times, ended, running, at, Duration::from_secs(epoch));
            assert!(
                (got - want).abs() < 1e-9,
                "{chains:?} {ended} {running:?} {epoch} s: {got}, want {want}"
            );
        }
    }

    // Property: the chain floor is 5 x the nearest-rank p95 of the chain times, within 2 s and 10 s; 2 s with fewer
    // than 20 times, however slow; from 20 times on, the slowest one alone is above the p95 and does not move it, two
    // of 30 are not.
    // Source of truth: the nearest-rank definition (the smallest value with at least 95% of the values at or below
    // it: for 20 values the 19th, for 30 the 29th) and the bounds of docs/spec/flow.md#chain-floor, by hand per case.
    #[test]
    fn chain_floor_cases() {
        let ms = |v: &[u64]| -> VecDeque<Duration> {
            v.iter().map(|m| Duration::from_millis(*m)).collect()
        };
        let times = |parts: &[(usize, u64)]| -> Vec<u64> {
            parts
                .iter()
                .flat_map(|&(n, ms)| std::iter::repeat_n(ms, n))
                .collect()
        };
        // (chain times, floor in ms)
        let cases: [(Vec<u64>, u64); 10] = [
            (vec![], 2_000),
            (vec![9_000], 2_000),
            (times(&[(19, 900)]), 2_000),
            (times(&[(20, 399)]), 2_000),
            (times(&[(20, 401)]), 2_005),
            (times(&[(19, 500), (1, 9_000)]), 2_500),
            (times(&[(29, 500), (1, 9_000)]), 2_500),
            (times(&[(28, 500), (2, 9_000)]), 10_000),
            (times(&[(10, 100), (10, 600), (10, 700)]), 3_500),
            (times(&[(30, 2_500)]), 10_000),
        ];
        for (times, want) in cases {
            assert_eq!(
                chain_floor(&ms(&times)),
                Duration::from_millis(want),
                "{times:?}"
            );
        }
    }
}
