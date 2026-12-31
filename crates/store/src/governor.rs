//! The governor (docs/spec/flow.md#governor): every 10 s it reads the engine, applies the credit law and the give-up
//! order (docs/spec/flow.md#give-up-order), sets the history credit and upserts the `governor` row. So history uses
//! only what live leaves idle. Bulk work (import, rebuilds,
//! compaction) asks `go_ahead` before each block: the row while collect holds its lock, else one tick of its own.
//!
//! `decide` and `step` are pure; `Governor::tick` and `go_ahead` are the only parts that read the engines.

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::permit::{Credit, Pool};
use bigbrotr_core::{clock, unix_ms};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, MutexGuard, mpsc, watch};

use crate::disk::{self, DiskFreeMin, Guards, PartitionSize, TableSize, Volume};
use crate::metrics::{LaneLabel, StoreMetrics, TableLabel};
use crate::pg::Again;
pub use crate::pg::rows::governor::{Bulk, Guard as Disk, Live};
use crate::pg::rows::{governor as row, refetch, role_status};
use crate::transfer::{MonthCount, Received};
use crate::writer::Lane;
use crate::{Error, Store, calendar, ch_error};

/// The tick of the loop. The thresholds below are constants: start values until the v0.2 load test, changed only by
/// a release that passes it again, so every installation behaves the same way.
pub const TICK: Duration = Duration::from_secs(10);
/// Above it history and bulk work stop at once.
const PARTS_STOP: u64 = 600;
const PARTS_HOT: u64 = 300;
const PARTS_CALM: u64 = 150;
/// Only from `PARTS_CALM` parts: a merge holds its place while it waits for the disk (docs/spec/flow.md#one-sync), so a full
/// pool says that merges fall behind only when parts pile up too.
const MERGE_HOT: f64 = 0.9;
const CHAIN_HOT: f64 = 0.5;
const CHAIN_CALM: f64 = 0.25;
/// The target of the live lag, seconds (docs/spec/flow.md#alerts, `LiveLagHigh`).
pub const LIVE_LAG_S: f64 = 5.0;
/// Past so many times the target the jobs give way to live, until it is back at the target (start value,
/// docs/spec/flow.md#jobs-wait): a step that takes 15 s holds live back for less, and a wait after each one kept live
/// late for longer in all.
const GIVE_WAY_PAST: f64 = 3.0;
/// The longest wait of the jobs for live at a stretch, and the part of it for which they then go on whatever live does
/// (start values, docs/spec/flow.md#jobs-wait): so the jobs have a third of the time at least.
const GIVE_WAY: Duration = Duration::from_mins(10);
const GO_ON: u32 = 2;
/// Short beside the 10 s between two rows, so a job that waits starts soon after the row that lets it go.
const POLL: Duration = Duration::from_secs(1);
/// The key of the part `store` of the row while the jobs give way to live: the word that `bulk` has without the wait.
const GIVES_WAY: &str = "gives_way";
/// The key of the part `store` of the row while the quota gives history nothing more this day (`MonthCount::stops`,
/// docs/spec/flow.md#transfer).
pub(crate) const QUOTA_USED: &str = "quota_used";
/// The key of the part `store` of the row while the credit is below its cap: the `Cut` that lowered it last.
const CREDIT_CUT: &str = "credit_cut";
/// A `governor` row older than this is no go-ahead: collect stopped or cannot write it.
pub(crate) const ROW_FRESH: Duration = Duration::from_secs(30);
/// L reads the median of the chain times of this many epochs of the bulk lane, the last ones: 1 min. Fewer have no
/// median: a slow chain alone, or two or three of them, is no signal.
const CHAIN_RECENT: usize = 6;

/// The engine signals of one tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Signals {
    /// P: the most active parts in one partition of the database.
    pub parts: u64,
    /// M: the use of the merge pool, 0 to 1.
    pub merge_pool: f64,
    /// L: the longer of the median chain time of the last 6 epochs of the bulk lane and half the age of its chain in
    /// flight at the tick, as a part of the length of its epoch; 0 when no epoch ended since the last tick and no chain
    /// is in flight. The live lane is no part of it: a slow disk alone must not stop history for good.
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
}

/// The ids of history that wait for their body in the memory of collect (docs/spec/flow.md#history-memory).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InMemory {
    pub ids: u64,
    /// The most that this memory holds now, those ids among them.
    pub most: u64,
}

/// Collect says it at each tick.
type Wanted = Box<dyn Fn() -> InMemory + Send + Sync>;

/// What the governor sets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    /// The history credit, bytes, between 0 and the cap.
    pub credit: u64,
    pub live: Live,
    pub bulk: Bulk,
    pub disk: Disk,
}

impl State {
    /// After every start: credit 0, every live subscription read, bulk work waits for a calm tick.
    pub const START: State = State {
        credit: 0,
        live: Live::Reading,
        bulk: Bulk::Pause,
        disk: Disk::None,
    };

    fn with_credit(self, credit: u64) -> State {
        State { credit, ..self }
    }

    fn with_bulk(self, bulk: Bulk) -> State {
        State { bulk, ..self }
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

/// What lowered the history credit last, until it is at its cap again (docs/spec/flow.md#credit-cut).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cut {
    /// The credit of a governor that starts is 0.
    Start,
    /// A disk guard.
    Disk,
    /// History used what has come of its quota.
    Transfer,
    /// A hot signal of the engine, or an engine that could not be read.
    Database,
}

/// The branch of the rule that decided a tick: the reason of a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    CollectionGuard,
    HistoryGuard,
    PartsStop,
    Halve,
    CreditUp,
    DeadBand,
}

/// The hot conditions that hold, each as the words of a reason. Empty: the tick is not hot.
fn hot(s: &Signals) -> Vec<String> {
    let mut why = Vec::new();
    if s.parts > PARTS_HOT {
        why.push(format!("parts {} > {PARTS_HOT}", s.parts));
    }
    if s.merge_pool > MERGE_HOT && s.parts >= PARTS_CALM {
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
    s.parts < PARTS_CALM && s.chain_ratio < CHAIN_CALM
}

/// The rule of docs/spec/flow.md#governor, in its order of evaluation, and the branch it took.
fn rule(s: &Signals, now: &State, max: u64, g: &Guards) -> (State, Rule) {
    let disk = g.disk(s.disk_free, now.disk);
    if disk == Disk::Collection {
        let next = State {
            credit: 0,
            live: Live::Closed,
            bulk: Bulk::Stop,
            disk,
        };
        return (next, Rule::CollectionGuard);
    }
    // `stop` holds only while the collection guard holds; after it bulk work waits for a calm tick like a pause.
    let bulk = match now.bulk {
        Bulk::Stop => Bulk::Pause,
        b => b,
    };
    let now = State {
        live: Live::Reading,
        disk,
        bulk,
        ..*now
    };
    if disk == Disk::History {
        // The statistics of a day are small, and history that is not counted now is counted late for good: they go on
        // where all other bulk work stops, on the same calm engine.
        let bulk = if !hot(s).is_empty() {
            Bulk::Pause
        } else if calm(s) || now.bulk == Bulk::MayStart {
            Bulk::Days
        } else {
            now.bulk
        };
        return (now.with_credit(0).with_bulk(bulk), Rule::HistoryGuard);
    }
    if s.parts > PARTS_STOP {
        return (now.with_credit(0).with_bulk(Bulk::Pause), Rule::PartsStop);
    }
    if !hot(s).is_empty() {
        return (now.halved(max), Rule::Halve);
    }
    if calm(s) {
        let credit = now.credit.saturating_add(max / 20).min(max);
        return (
            now.with_credit(credit).with_bulk(Bulk::MayStart),
            Rule::CreditUp,
        );
    }
    (now, Rule::DeadBand)
}

/// The next state from the signals of one tick, the state now and the history cap `max` (docs/spec/flow.md#governor).
pub fn decide(s: &Signals, now: &State, max: u64, g: &Guards) -> State {
    rule(s, now, max, g).0
}

const TRAFFIC_USED: &str =
    "history used what transfer_per_month has given it so far, credit 0 until its next part";

/// Whether the jobs give way to live (docs/spec/flow.md#jobs-wait). `decide` has no part in it: a live that is late
/// for good must not stop the jobs for good, so their wait has a bound that a pause for the engine has not.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GiveWay {
    /// The time that the jobs waited and have not had back: a wait adds to it, and any other time takes `GO_ON` times
    /// itself off. A short moment of a live in time therefore starts no new wait of the full length. At most `GIVE_WAY`: a
    /// clock of the host that jumps ahead in a wait gives the jobs no hours beside a late live.
    waited: Duration,
    /// The bound was reached: the jobs go until `waited` is 0.
    over: bool,
    waits: bool,
    at: Option<SystemTime>,
}

impl GiveWay {
    /// Whether the jobs wait from the tick at `at` to the next one, with a live that is `lag_s` seconds behind; `None`:
    /// nobody knows.
    pub fn tick(&mut self, at: SystemTime, lag_s: Option<f64>) -> bool {
        let bound = if self.waits { 1.0 } else { GIVE_WAY_PAST };
        let late = lag_s.is_some_and(|s| s > bound * LIVE_LAG_S);
        let last = self.at.replace(at);
        let since = last
            .and_then(|last| at.duration_since(last).ok())
            .unwrap_or_default();
        self.waited = match self.waits {
            true => (self.waited + since).min(GIVE_WAY),
            false => self.waited.saturating_sub(since * GO_ON),
        };
        self.over = match self.over {
            true => !self.waited.is_zero(),
            false => self.waited >= GIVE_WAY,
        };
        self.waits = late && !self.over;
        self.waits
    }
}

/// The outcome of one tick.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub state: State,
    /// The reason of the change; `None` when the state did not change.
    pub reason: Option<String>,
    /// What the rule says of these signals, also when the state did not change; empty: nothing.
    pub why: String,
    /// What holds the credit down at this tick; `None` when the rule let it rise or left it as it was.
    pub cut: Option<Cut>,
}

/// `decide`, then the rule of the monthly transfer: `used`, history used what has come of the quota of the day, sets the
/// credit to 0 (docs/spec/flow.md#transfer).
pub fn step(s: &Signals, now: &State, max: u64, g: &Guards, used: bool) -> Step {
    let (mut next, rule) = rule(s, now, max, g);
    let cut = used && next.credit > 0;
    if cut {
        next.credit = 0;
    }
    let mut why = Vec::new();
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
        Rule::HistoryGuard if next.bulk == Bulk::Days && now.bulk != Bulk::Days => {
            why.push("only the daily statistics may start".to_owned());
        }
        Rule::HistoryGuard if next.bulk != now.bulk && !hot(s).is_empty() => {
            why.push(format!("no job may start: {}", hot(s).join(", ")));
        }
        Rule::CollectionGuard | Rule::HistoryGuard | Rule::DeadBand => {}
        Rule::Halve | Rule::CreditUp if cut => {}
        Rule::PartsStop => why.push(format!("parts {} > {PARTS_STOP}", s.parts)),
        Rule::Halve if next.credit == 0 => {
            why.push(format!("halve below 1% of max: {}", hot(s).join(", ")))
        }
        Rule::Halve => why.push(format!("halve: {}", hot(s).join(", "))),
        Rule::CreditUp => why.push(format!("+5% (calm: {})", signals())),
    }
    if cut {
        why.push(TRAFFIC_USED.to_owned());
    }
    let why = why.join("; ");
    Step {
        state: next,
        reason: (next != *now).then(|| why.clone()),
        why,
        cut: match rule {
            Rule::CollectionGuard | Rule::HistoryGuard => Some(Cut::Disk),
            _ if used => Some(Cut::Transfer),
            Rule::PartsStop | Rule::Halve => Some(Cut::Database),
            Rule::CreditUp | Rule::DeadBand => None,
        },
    }
}

/// Whether the line of `next` is at `info`: a decision differs from that of the last such line, or the credit is 10
/// points of `max` away from it. Each step of the credit in between is `debug` (docs/spec/code.md#logs).
fn decides(said: Option<&State>, next: &State, max: u64) -> bool {
    let Some(said) = said else {
        return true;
    };
    let moved = u128::from(said.credit.abs_diff(next.credit)) * 10;
    (said.live, said.bulk, said.disk) != (next.live, next.bulk, next.disk)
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
        Some(clock::now())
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
    /// The engine refusal of `events`, in bytes; 0: off.
    refusal: u64,
    /// The rows of `refetch`.
    refetch: u64,
}

/// The longest wait for ClickHouse in one tick (start value). The row of the tick is the heartbeat of collect, so an
/// engine that takes the read and never answers holds it no longer: half a tick, where the read takes some ms.
const READ_MAX: Duration = Duration::from_secs(5);

async fn read(store: &Store) -> Result<Reading, Error> {
    let at = "read the governor signals";
    let engine = tokio::time::timeout(READ_MAX, read_engine(store, at)).await;
    let (partitions, (merge_tasks, merge_size, uptime, delayed, rejected), volume, refusal) =
        engine.unwrap_or_else(|_| Err(ch_error(at)(clickhouse::error::Error::TimedOut)))?;
    let refetch = store.postgres_run(Again::Always, refetch::count).await?;
    Ok(Reading {
        partitions,
        merge_tasks,
        merge_size,
        uptime,
        delayed,
        rejected,
        volume,
        refusal,
        refetch: u64::try_from(refetch).unwrap_or(0),
    })
}

/// What `read` takes from ClickHouse: the partitions, (the merge tasks, the size of their pool, the uptime, the delayed
/// and the rejected inserts), the volume and the engine refusal.
async fn read_engine(
    store: &Store,
    at: &str,
) -> Result<(Vec<PartitionSize>, (i64, i64, u64, u64, u64), Volume, u64), Error> {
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
    let volume = disk::volume(store).await?;
    let refusal = disk::refusal(store, "events", volume.total).await?;
    Ok((partitions, counters, volume, refusal))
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
    // Boxed: every caller of the go-ahead would hold the row in its own future.
    Box::pin(asked(store, disk_free_min, go_ahead_at)).await
}

/// The go-ahead of a job that gives no way to a late live, because it is short and an answer waits for it
/// (docs/spec/flow.md#jobs-wait).
pub async fn go_ahead_beside_live(store: &Store, disk_free_min: DiskFreeMin) -> Bulk {
    let of = |row: Option<&row::Governor>, now| {
        let word = row.and_then(|row| row.stages["store"][GIVES_WAY].as_str());
        match (go_ahead_at(row, now), word.and_then(Bulk::of_word)) {
            (Bulk::Pause, Some(word)) if row.is_some_and(|row| fresh(row, now)) => word,
            (told, _) => told,
        }
    };
    asked(store, disk_free_min, of).await
}

async fn asked(
    store: &Store,
    disk_free_min: DiskFreeMin,
    of: impl Fn(Option<&row::Governor>, SystemTime) -> Bulk,
) -> Bulk {
    let decided = match store.collect_locked().await {
        Ok(true) => told_row(store)
            .await
            .map(|row| of(row.as_ref(), clock::now())),
        Ok(false) => tick_alone(store, disk_free_min, clock::now())
            .await
            .map(|state| state.bulk),
        Err(e) => Err(e),
    };
    decided.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "governor: no go-ahead");
        Bulk::Pause
    })
}

/// Whether the jobs give way to live now. The go-ahead of a job that asks for one says so already; this is for the one
/// that asks for none between its steps, and for `status`. With no collect, and with a row that cannot be read or is
/// old, there is no live to wait for.
pub async fn gives_way(store: &Store) -> bool {
    let read = async {
        if !store.collect_locked().await? {
            return Ok(false);
        }
        let row = store.postgres_run(Again::Always, row::read).await?;
        Ok(row.is_some_and(|row| {
            fresh(&row, clock::now()) && row.stages["store"][GIVES_WAY].is_string()
        }))
    };
    read.await.unwrap_or_else(|e: Error| {
        tracing::warn!(error = %e, "governor: the wait for live was not read");
        false
    })
}

/// Waits until the jobs give no way to live.
pub async fn after_live(store: &Store) {
    while gives_way(store).await {
        tokio::time::sleep(POLL).await;
    }
}

/// The go-ahead of the last tick, with no tick here: of collect, or of the job that asks for its own go-ahead now. The
/// tick of a prune tells nothing: the engine refusal can be above the value that the others go by.
pub(crate) async fn told(store: &Store) -> Result<Bulk, Error> {
    let row = told_row(store).await?;
    Ok(go_ahead_at(row.as_ref(), clock::now()))
}

async fn told_row(store: &Store) -> Result<Option<row::Governor>, Error> {
    let row = store.postgres_run(Again::Always, row::read).await?;
    Ok(row.filter(|row| row.stages["store"]["of_refusal"] != true))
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
/// with no other one of its process. `days`: the job is the one of the daily statistics, which `Bulk::Days` lets go on
/// past the history guard. The error is what the governor said: ask again later. The turn comes first, so the go-ahead
/// is as new as the step, and a wait for the go-ahead holds no turn.
pub async fn may_start<'t>(
    store: &Store,
    disk_free_min: DiskFreeMin,
    turns: Option<&'t Turns>,
    days: bool,
) -> Result<Option<Turn<'t>>, Bulk> {
    let turn = match turns {
        Some(turns) => Some(turns.take().await),
        None => None,
    };
    match go_ahead(store, disk_free_min).await {
        Bulk::MayStart => Ok(turn),
        Bulk::Days if days => Ok(turn),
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

/// The bytes of the month at `at`, as the last tick of collect counted them.
pub async fn month(store: &Store, at: SystemTime) -> Result<MonthCount, Error> {
    let row = store.postgres_run(Again::Always, row::read).await?;
    let stages = row.map(|r| r.stages).unwrap_or_default();
    Ok(MonthCount::kept(stages.get("transfer"), at).at(at))
}

// docs/spec/config.md#resources.
/// What the configuration sets for the governor. The history cap is that of its credit (`Credit::cap`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub disk_free_min: DiskFreeMin,
    /// `transfer_per_month`, bytes; 0 is no limit.
    pub transfer_per_month: u64,
}

/// The chain times that a writer publishes (`Writer::chain_times`). A value and not a queue: a tick that comes late
/// reads what one in time would have read, and a time needs nobody to pass it on.
#[derive(Clone, Debug, Default)]
pub struct ChainTimes {
    /// Those of the last `CHAIN_RECENT` acknowledged epochs, oldest first.
    last: VecDeque<Duration>,
    /// The acknowledged epochs of this writer: a tick that finds more than the one before knows that a chain ended.
    ended: u64,
}

impl ChainTimes {
    /// An epoch was acknowledged after a chain of `time`.
    pub fn push(&mut self, time: Duration) {
        if self.last.len() == CHAIN_RECENT {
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
    /// The governor of the tick of a job (`alone`): at a `disk_free_min` of 0 its row keeps the value it has (`tick`).
    job: bool,
    /// What waits in the memory of collect; nothing in the tick of a job.
    wanted: Wanted,
    /// The sockets count the bytes they receive; the governor takes them at each tick.
    received: Received,
    /// The count of the month; `None` until the first tick reads it from the row.
    month: Option<MonthCount>,
    /// The chain times of the writer of the bulk lane: L.
    chain_times: watch::Receiver<ChainTimes>,
    /// The writer publishes the time at which the chain took the epoch in flight, and `None` at its acknowledgement.
    chain_running: watch::Receiver<Option<SystemTime>>,
    /// `ChainTimes::ended` at the last tick.
    chains_ended: u64,
    metrics: StoreMetrics,
    state: State,
    /// The wait of the jobs for live, beside `state`: the rule of the engine goes on where it was.
    give_way: GiveWay,
    reason: String,
    /// The state of the last line at `info`; that of the row in the tick of a job, which starts with no state.
    said: Option<State>,
    /// Since when the credit is 0; `None` while it is not, and for a governor with no history pool.
    zero_since: Option<SystemTime>,
    /// `None` while the credit is at its cap.
    cut: Option<Cut>,
    /// The last signals and sizes read; a tick that cannot read the engines writes these. `None` before the first
    /// read: no row is written then, as the row would give an unread disk and no refetch as facts.
    last: Option<(Signals, Sizes, u64)>,
    // docs/spec/flow.md#status.
    /// The `collect` part of the row: the summary that collect builds at its own tick.
    collect: watch::Receiver<serde_json::Value>,
    /// The engine counters at the last read; `None` before the first.
    counters: Option<Counters>,
}

impl Governor {
    /// `chain_times` and `chain_running`: those of the writer of the bulk lane. A governor that no writer feeds (the
    /// tick of a job while collect is stopped) gets the two chain receivers of senders it dropped: no chain is in
    /// flight, so L is 0. `collect` gives the `collect` part of the row; a governor that no collect feeds gets the
    /// receiver of a dropped sender of `null`, and its row keeps the part as it was.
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
        collect: watch::Receiver<serde_json::Value>,
        metrics: StoreMetrics,
    ) -> Governor {
        credit.set(State::START.credit);
        Governor {
            credit,
            limits,
            job: false,
            wanted: Box::new(InMemory::default),
            received,
            month: None,
            chain_times,
            chain_running,
            chains_ended: 0,
            metrics,
            state: State::START,
            give_way: GiveWay::default(),
            reason: "start".to_owned(),
            said: None,
            zero_since: None,
            cut: Some(Cut::Start),
            last: None,
            collect,
            counters: None,
        }
    }

    /// The governor of the tick of a job while no session holds the collect lock (`go_ahead`): no writer feeds it, so
    /// L is 0; no collect feeds it, so its row keeps the `collect` part; and with no history pool its cap and credit
    /// are 0. Its tick starts from `State::START`, as the first tick of collect's governor.
    fn alone(disk_free_min: DiskFreeMin) -> Governor {
        let limits = Limits {
            disk_free_min,
            transfer_per_month: 0,
        };
        let governor = Governor::new(
            Pool::new(0, 0, 0).credit(),
            limits,
            Received::default(),
            watch::channel(ChainTimes::default()).1,
            watch::channel(None).1,
            watch::channel(serde_json::Value::Null).1,
            StoreMetrics::default(),
        );
        Governor {
            job: true,
            ..governor
        }
    }

    /// The governor of collect, which says with `wanted` what waits in its memory at each tick.
    pub fn with_wanted(self, wanted: impl Fn() -> InMemory + Send + Sync + 'static) -> Governor {
        Governor {
            wanted: Box::new(wanted),
            ..self
        }
    }

    /// One tick at `at`: read, decide, set the credit, write the row and the metrics. An engine that
    /// cannot be read halves the credit: no signal is no proof of calm. Before the first read no row is written: an old
    /// or absent row is no go-ahead. The count of the month comes from the row at the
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
        let (mut kept_free_min, mut kept_most) = (None, None);
        let month = match self.month {
            Some(m) => m,
            None => {
                let row = store.postgres_run(Again::Always, row::read).await?;
                if self.job {
                    kept_free_min = row.as_ref().and_then(|r| r.disk_free_min());
                    self.said = row.as_ref().map(|r| State {
                        credit: u64::try_from(r.credit).unwrap_or(0),
                        live: r.live,
                        bulk: r.bulk,
                        disk: r.guard,
                    });
                }
                let stages = row.map(|r| r.stages).unwrap_or_default();
                if self.job {
                    // What the memory of the last collect held: a job has none.
                    kept_most = stages["store"]["wanted_max"].as_u64();
                }
                MonthCount::kept(stages.get("transfer"), at)
            }
        };
        let (live, history) = self.received.take();
        let mut month = month.at(at).add(live, history);
        // A read that fails leaves the bytes of the census to the next tick.
        if let Ok(Some(census)) = store
            .postgres_run(Again::Always, role_status::census_transfer)
            .await
        {
            month = month.with_census(MonthCount::kept(Some(&census), at));
        }
        self.month = Some(month);
        let used = month.waits(cap, at);
        // The cap gets smaller while collect finds relays.
        let max = self.credit.cap();
        self.state.credit = self.state.credit.min(max);
        // The chain in flight first: the writer publishes the time of a chain before it ends the flight, so a chain
        // that ends between the two reads is in one of them.
        let running = *self.chain_running.borrow();
        let chain = {
            let ChainTimes { last, ended } = &*self.chain_times.borrow();
            let since = std::mem::replace(&mut self.chains_ended, *ended) != *ended;
            chain_ratio(last, since, running, at)
        };
        // The first read of the counters is only the base of the next difference.
        let based = self.counters.is_some();
        let (next, reason, cut, read) = match read(store).await {
            Ok(r) => {
                let s = self.signals(&r, chain);
                let mut sizes = Sizes::of(self.limits.disk_free_min, r.volume, &r.partitions, at);
                let guards = self.guards(r.volume, sizes.disk_free_min_bytes);
                if sizes.disk_free_min_bytes == 0 {
                    sizes.disk_free_min_bytes = kept_free_min.unwrap_or(0);
                }
                sizes.refusal_off = (r.refusal..sizes.disk_free_min_bytes).contains(&r.volume.free);
                let step = step(&s, &self.state, max, &guards, used);
                // The state of a start lets nothing start, so a first tick that finds a limit passed changes nothing: its
                // row names that limit all the same.
                let first = Some(step.why).filter(|why| self.last.is_none() && !why.is_empty());
                let reason = step.reason.or(first);
                (step.state, reason, step.cut, Some((s, sizes, r.refetch)))
            }
            Err(e) => {
                self.metrics.engines.looked(Err::<(), _>(e.line()));
                tracing::warn!(error = %e, "governor: the engines cannot be read");
                let mut next = self.state.halved(max);
                if used {
                    next.credit = 0;
                }
                let reason =
                    (next != self.state).then(|| format!("halve: engine read failed: {e}"));
                let cut = if used { Cut::Transfer } else { Cut::Database };
                (next, reason, Some(cut), None)
            }
        };
        if let Some(reason) = reason {
            macro_rules! line {
                ($level:ident) => {
                    tracing::$level!(
                        credit = next.credit,
                        live = next.live.as_str(),
                        bulk = next.bulk.as_str(),
                        disk = next.disk.as_str(),
                        %reason,
                        "governor"
                    )
                };
            }
            if decides(self.said.as_ref(), &next, max) {
                line!(info);
                self.said = Some(next);
            } else {
                line!(debug);
            }
            self.reason = reason;
        }
        let live_lag_s = self.live_lag_s();
        let gave_way = self.give_way.waits;
        let gives_way = self.give_way.tick(at, live_lag_s);
        if gives_way != gave_way {
            let live_lag_s = live_lag_s.unwrap_or_default();
            match gives_way {
                true => tracing::info!(live_lag_s, "the jobs wait for live"),
                false => tracing::info!(live_lag_s, "the jobs go on"),
            }
        }
        self.credit.set(next.credit);
        self.cut = cut.or(self.cut).filter(|_| next.credit < max);
        self.zero_since = (max > 0 && next.credit == 0).then(|| self.zero_since.unwrap_or(at));
        self.state = next;
        let known = read.is_some();
        // The delayed and rejected inserts of this tick: none known when the counters were not read now or had no base.
        let tick_counts = read
            .as_ref()
            .filter(|_| based)
            .map(|(s, ..)| (s.delayed_inserts, s.rejected_inserts));
        if known {
            self.last = read;
        }
        self.metrics
            .governor_credit_ratio
            .set(ratio(next.credit, max));
        let Some((s, sizes, refetch)) = &self.last else {
            return Ok(next);
        };
        let Counters {
            delayed, rejected, ..
        } = self.counters.unwrap_or_default();
        let mut stages = serde_json::json!({
            "transfer": month,
            "store": sizes,
        });
        // The ids that wait in both places: `status` judges them against what the memory holds now
        // (docs/spec/flow.md#status).
        let waits = (self.wanted)();
        let wanted = refetch.saturating_add(waits.ids);
        let most = kept_most.unwrap_or(refetch.saturating_add(waits.most));
        stages["store"]["wanted_max"] = most.into();
        self.metrics.wanted_ids.set(int(wanted));
        if gives_way {
            stages["store"][GIVES_WAY] = next.bulk.as_str().into();
        }
        if month.stops(cap, at) {
            stages["store"][QUOTA_USED] = true.into();
        }
        if let Some((delayed_tick, rejected_tick)) = tick_counts {
            stages["store"]["delayed_inserts"] = delayed_tick.into();
            stages["store"]["rejected_inserts"] = rejected_tick.into();
        }
        if let Some(since) = self.zero_since {
            stages["store"]["credit_zero_since_ms"] = unix_ms(since).into();
        }
        if let Some(cut) = self.cut {
            stages["store"][CREDIT_CUT] = serde_json::json!(cut);
        }
        // The longer limit of the epoch transactions of the two lanes, which the writers set on the metrics that
        // collect gives them too: the row carries it for `CommitSlow` (docs/spec/flow.md#commit-limit). 0: no writer,
        // or no transaction yet.
        let limits = Lane::ALL.map(|lane| {
            let limit = &self.metrics.epoch_commit_limit_seconds;
            limit.get(&LaneLabel::of(lane)).map_or(0.0, |g| g.get())
        });
        let commit_limit = Duration::try_from_secs_f64(limits[0].max(limits[1]))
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
            live: next.live,
            // `stop` is stronger: past the collection guard live is closed, and no job goes on.
            bulk: match next.bulk {
                Bulk::MayStart | Bulk::Days if gives_way => Bulk::Pause,
                bulk => bulk,
            },
            guard: next.disk,
            p: known.then(|| real(float(s.parts))),
            m: known.then(|| real(s.merge_pool)),
            l: known.then(|| real(s.chain_ratio)),
            delayed: int(delayed),
            rejected: int(rejected),
            disk_free: int(s.disk_free),
            wanted: int(wanted),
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

    /// The live lag that collect told last, seconds; `None` with no collect, and before its first part.
    fn live_lag_s(&self) -> Option<f64> {
        self.collect.borrow()["lag"]["live_p95_s"].as_f64()
    }

    /// The thresholds of this tick on `volume`; sets the disk metrics.
    fn guards(&self, volume: Volume, disk_free_min: u64) -> Guards {
        let g = disk::thresholds(disk_free_min);
        self.metrics.disk_free_ratio.set(volume.free_ratio());
        self.metrics.disk_free_min_bytes.set(int(g.refuse));
        g
    }

    /// The signals of a reading; updates the counter memory and the engine metrics.
    fn signals(&mut self, r: &Reading, chain_ratio: f64) -> Signals {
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
        let s = Signals {
            parts,
            merge_pool: ratio(merges, size),
            chain_ratio,
            delayed_inserts: delayed,
            rejected_inserts: rejected,
            disk_free: r.volume.free,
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
        s
    }
}

/// L at the tick `at` (docs/spec/flow.md#governor): the longer of the median (the nearest rank) of the last
/// `CHAIN_RECENT` epochs of the bulk lane, with the times `chains`, and half the age of its chain that took its epoch
/// at `running`, / the length of its epoch. So L is above 0.5 with 4 slow chains of 6, or with one that is older than
/// its epoch, never with one slow chain that ended. A chain stuck in a disk stall writes no part and delays no insert,
/// so only its age shows it. With no chain in flight and none `ended` since the last tick nothing waits on the disk (a
/// paused or closed writer keeps its old times), and L is 0. A wall clock set back gives an age of 0.
fn chain_ratio(
    chains: &VecDeque<Duration>,
    ended: bool,
    running: Option<SystemTime>,
    at: SystemTime,
) -> f64 {
    if !ended && running.is_none() {
        return 0.0;
    }
    let median = if chains.len() == CHAIN_RECENT {
        nearest_rank(chains, 50)
    } else {
        Duration::ZERO
    };
    let age = running
        .and_then(|taken| at.duration_since(taken).ok())
        .unwrap_or_default();
    median.max(age / 2).as_secs_f64() / Lane::Bulk.epoch().as_secs_f64()
}

/// The nearest-rank `percent` percentile of `times`: the smallest time with at least `percent`% of the times at or
/// below it; 0 with no time. L and the limit of the epoch transaction (`writer::commit_limit`) use it.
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
    /// The tick is of a prune, by the engine refusal; no key in another row.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    of_refusal: bool,
    /// The free space is under `disk_free_min` and the engine refuses nothing: a removal took the refusal off
    /// (`disk::take_refusal_off`), or `disk_free_min` is new and waits for the room; no key else.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    refusal_off: bool,
    /// The partition that `"auto"` follows; no key when it follows none.
    #[serde(skip_serializing_if = "Option::is_none")]
    largest_partition: Option<Largest>,
    /// The partition with the most active parts, whose count is P; no key with no partition.
    #[serde(skip_serializing_if = "Option::is_none")]
    most_parts: Option<MostParts>,
    months: Months,
    /// `disk::tables`: the name, the rows and the bytes of each table of `tables_bytes`, the largest first.
    tables: Vec<TableSize>,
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
/// The whole `created_at` months of `events` and `presence_changes` before the current one, which `prune --before` drops at
/// once under every guard.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
struct Months {
    count: usize,
    events_bytes: u64,
    copies_bytes: u64,
    /// The first `MONTHS_NAMED` of them, the oldest first.
    oldest: Vec<MonthSize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct MonthSize {
    /// `YYYY-MM`, or `before 2020` for the one partition of every earlier month.
    month: String,
    events_bytes: u64,
    copies_bytes: u64,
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
                "presence_changes" => &mut sizes.entry(month).or_default().1,
                _ => continue,
            };
            *size = size.saturating_add(p.bytes);
        }
        Months {
            count: sizes.len(),
            events_bytes: sizes.values().map(|s| s.0).sum(),
            copies_bytes: sizes.values().map(|s| s.1).sum(),
            oldest: sizes
                .iter()
                .take(MONTHS_NAMED)
                .map(|(month, (events, copies))| MonthSize {
                    month: calendar::partition_name(*month),
                    events_bytes: *events,
                    copies_bytes: *copies,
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
            of_refusal: matches!(min, DiskFreeMin::Refusal(_)),
            refusal_off: false,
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
            tables: disk::tables(partitions),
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
    use super::{Bulk, Disk, Live, State, decides};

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
        let mut other = [base; 2];
        other[0].live = Live::Closed;
        other[1].disk = Disk::History;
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
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use super::{ChainTimes, Counters, DiskFreeMin, PartitionSize, Sizes, Volume, chain_ratio};

    // Property: the `store` part of a reading holds the bytes of every table, the volume, `disk_free_min` with the
    // partition that `"auto"` follows (the largest one of a record table, also when the 10 GB floor is above it), the
    // partition with the most parts, and the whole months before the current one of `events` and `presence_changes`: their
    // count and sizes, and the oldest three by name. A size, a percent and a record with no partition name no largest
    // partition; the partition from 2040, the current month and the months of other tables are no month to drop. Each
    // table has its rows and its bytes, the largest first, and a table of a step of a run has none.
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
            rows: gb * 10,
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
            part("presence_changes", "202702", 1, 7, true),
            part("presence_changes", "202705", 9, 40, true),
            part("wanted_log", "202701", 1, 3, true),
            part("author_kind", "tuple()", 2, 200, false),
            part("tags", "202705", 5, 500, false),
            part("author_kind_next", "202705", 1, 900, false),
        ];
        let small = [part("events", "202705", 2, 5, true)];
        let none =
            serde_json::json!({ "count": 0, "events_bytes": 0, "copies_bytes": 0, "oldest": [] });
        let month = |month: &str, events: u64, copies: u64| serde_json::json!({ "month": month, "events_bytes": events * GB, "copies_bytes": copies * GB });
        let largest = |bytes: u64| serde_json::json!({ "table": "events", "partition": "202705", "bytes": bytes * GB });
        let most = |table: &str| serde_json::json!({ "table": table, "partition": "202705" });
        let table = |name: &str, gb: u64| serde_json::json!([name, gb * 10, gb * GB]);
        let one = [table("events", 5)];
        let cases = [
            (
                DiskFreeMin::Auto,
                &full[..],
                serde_json::json!({ "tables_bytes": 1_023 * GB, "volume_bytes": 1_000 * GB,
                    "disk_free_min_bytes": 180 * GB, "largest_partition": largest(150), "most_parts": most("presence_changes"),
                    "months": { "count": 4, "events_bytes": 121 * GB, "copies_bytes": 7 * GB,
                                "oldest": [month("before 2020", 1, 0), month("2027-01", 10, 0), month("2027-02", 20, 7)] },
                    "tables": [table("tags", 500), table("events", 273), table("author_kind", 200),
                               table("presence_changes", 47), table("wanted_log", 3)] }),
            ),
            (
                DiskFreeMin::Auto,
                &small[..],
                serde_json::json!({ "tables_bytes": 5 * GB, "volume_bytes": 1_000 * GB,
                    "disk_free_min_bytes": 10 * GB, "largest_partition": largest(5), "most_parts": most("events"),
                    "months": none, "tables": one }),
            ),
            (
                DiskFreeMin::Auto,
                &[],
                serde_json::json!({ "tables_bytes": 0, "volume_bytes": 1_000 * GB, "disk_free_min_bytes": 10 * GB,
                    "months": none, "tables": [] }),
            ),
            (
                DiskFreeMin::Bytes(200 * GB),
                &small[..],
                serde_json::json!({ "tables_bytes": 5 * GB, "volume_bytes": 1_000 * GB,
                    "disk_free_min_bytes": 200 * GB, "most_parts": most("events"), "months": none,
                    "tables": one }),
            ),
            (
                DiskFreeMin::Percent(15),
                &small[..],
                serde_json::json!({ "tables_bytes": 5 * GB, "volume_bytes": 1_000 * GB,
                    "disk_free_min_bytes": 150 * GB, "most_parts": most("events"), "months": none,
                    "tables": one }),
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
    // the 10 s epoch of the bulk lane: one slow chain, or three of 6, are not hot, four are; a chain is hot once it is
    // older than its epoch, and still calm at a third of it; fewer than 6 times have no median; older times than the
    // last 6 do not count; 0 with no chain in flight and none ended (a paused writer, or no writer at all), whatever
    // the old times are. Source of truth: the L row and the hot (0.5) and calm (0.25) thresholds of
    // docs/spec/flow.md#governor, by hand per case.
    #[test]
    fn chain_ratio_cases() {
        let at = UNIX_EPOCH + Duration::from_secs(1_000);
        let ago = |ms| Some(at - Duration::from_millis(ms));
        // The chain times in ms, one ended in the tick, the chain in flight taken this long ago, L.
        type Case<'a> = (&'a [u64], bool, Option<SystemTime>, f64);
        let cases: [Case<'_>; 13] = [
            (&[], false, None, 0.0),
            (&[9_000; 6], false, None, 0.0),
            (&[9_000], true, None, 0.0),
            (&[9_000; 5], true, None, 0.0),
            (&[1_000; 6], true, None, 0.1),
            (&[1_000, 1_000, 1_000, 1_000, 1_000, 9_000], true, None, 0.1),
            (&[1_000, 9_000, 1_000, 9_000, 1_000, 9_000], true, None, 0.1),
            (&[1_000, 9_000, 9_000, 9_000, 1_000, 9_000], true, None, 0.9),
            (
                &[9_000, 9_000, 9_000, 100, 200, 1_500, 1_600, 1_700, 1_800],
                true,
                None,
                0.15,
            ),
            (&[], false, ago(3_300), 0.165),
            (&[1_000; 6], true, ago(10_000), 0.5),
            (&[1_000; 6], false, ago(10_200), 0.51),
            (&[1_000; 6], true, Some(at + Duration::from_secs(1)), 0.1),
        ];
        for (chains, ended, running, want) in cases {
            let mut times = ChainTimes::default();
            for ms in chains {
                times.push(Duration::from_millis(*ms));
            }
            let got = chain_ratio(&times.last, ended, running, at);
            assert!(
                (got - want).abs() < 1e-9,
                "{chains:?} {ended} {running:?}: {got}, want {want}"
            );
        }
    }
}
