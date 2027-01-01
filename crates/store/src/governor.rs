//! The governor: every 10 s it looks at the engines and says one value of history, that it goes or what it waits for, and
//! one of the jobs. Then it writes the `governor` row. How fast history goes is not its matter: a byte of history holds a
//! permit until it is stored, so a slow writer slows history by itself.
//!
//! `decide` is pure; `Governor::tick` and `go_ahead` are the only parts that read the engines.

use std::collections::BTreeMap;
use std::future::Future;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::clock;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, MutexGuard, mpsc, watch};

use crate::disk::{self, DiskFreeMin, Guards, PartitionSize, TableSize, Volume};
use crate::metrics::{LaneLabel, StoreMetrics, TableLabel};
use crate::pg::Again;
pub use crate::pg::rows::governor::{Bulk, Guard as Disk, History, Live};
use crate::pg::rows::{governor as row, refetch, role_status};
use crate::transfer::{MonthCount, Received};
use crate::writer::Lane;
use crate::{Error, Store, calendar, ch_error};

/// The tick of the loop.
pub const TICK: Duration = Duration::from_secs(10);
/// The active parts of one partition above which history waits. Above 1,000 ClickHouse makes each insert into it wait, of
/// live too; up to there a write takes as long as with 10 (measured). Live adds at most 30 a minute, so the 400 between are
/// 13 minutes in which nothing merges. The merge pool, the time of a write and the delayed inserts are no signs: a busy disk
/// fills them while the merges keep up.
pub const PARTS_MOST: u64 = 600;
/// Down to so many parts history that waits goes on, and a job may start. In normal work there are 10 to 21, and merges that
/// run take 600 down to it in 2 s (measured): above it they do not run.
pub const PARTS_CALM: u64 = 300;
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
/// A `governor` row older than this is no go-ahead: collect stopped or cannot write it.
pub(crate) const ROW_FRESH: Duration = Duration::from_secs(30);

/// What one tick reads of ClickHouse to decide.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    /// The most active parts in one partition of the database.
    pub parts: u64,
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

/// What the governor says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    pub history: History,
    pub bulk: Bulk,
    pub disk: Disk,
}

impl State {
    /// After every start: nobody has looked yet, which is no proof of room.
    pub const START: State = State {
        history: History::Engine,
        bulk: Bulk::Pause,
        disk: Disk::None,
    };

    pub fn live(self) -> Live {
        match self.disk {
            Disk::Collection => Live::Closed,
            Disk::None | Disk::History => Live::Reading,
        }
    }
}

/// The state after a tick that saw `seen` in the state `now`; `None`: ClickHouse did not answer. `quota_used`: history used
/// what has come of its traffic of the day.
pub fn decide(seen: Option<(Look, Guards)>, now: State, quota_used: bool) -> State {
    let Some((look, guards)) = seen else {
        return State {
            history: History::Engine,
            bulk: match now.disk {
                Disk::Collection => Bulk::Stop,
                Disk::None | Disk::History => Bulk::Pause,
            },
            disk: now.disk,
        };
    };
    let disk = guards.disk(look.disk_free, now.disk);
    let is_calm = look.parts <= PARTS_CALM;
    let has_room = is_calm || now.history == History::Goes && look.parts <= PARTS_MOST;
    State {
        history: match disk {
            Disk::Collection | Disk::History => History::Disk,
            Disk::None if !has_room => History::Parts,
            Disk::None if quota_used => History::Traffic,
            Disk::None => History::Goes,
        },
        bulk: match disk {
            Disk::Collection => Bulk::Stop,
            _ if !is_calm => Bulk::Pause,
            // The statistics of a day are small, and history that is not counted now is counted late for good: they go on
            // where all other bulk work stops.
            Disk::History => Bulk::Days,
            Disk::None => Bulk::MayStart,
        },
        disk,
    }
}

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
    /// The active partitions of the database, for the parts, the sizes of `"auto"` and the bytes of the record.
    partitions: Vec<PartitionSize>,
    refused: Refused,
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
    let at = "read the state of the engines";
    let engine = tokio::time::timeout(READ_MAX, read_engine(store, at)).await;
    let (partitions, refused, volume, refusal) =
        engine.unwrap_or_else(|_| Err(ch_error(at)(clickhouse::error::Error::TimedOut)))?;
    let refetch = store.postgres_run(Again::Always, refetch::count).await?;
    Ok(Reading {
        partitions,
        refused,
        volume,
        refusal,
        refetch: u64::try_from(refetch).unwrap_or(0),
    })
}

/// What `read` takes from ClickHouse: the partitions, the refused inserts, the volume and the engine refusal.
async fn read_engine(
    store: &Store,
    at: &str,
) -> Result<(Vec<PartitionSize>, Refused, Volume, u64), Error> {
    let partitions = disk::partitions(store).await?;
    // One row of aggregates: an event or an error that has no row yet counts 0. A refusal for free disk (code 243) leaves
    // `RejectedInserts` as it was; `system.errors` counts it once per refused insert, and `remote = 0` keeps the errors
    // that this server raised.
    let (uptime, inserts) = store
        .clickhouse()
        .query(
            "SELECT toUInt64(uptime()), parts + disk FROM \
             (SELECT sumIf(value, event = 'RejectedInserts') AS parts FROM system.events) AS e \
             CROSS JOIN (SELECT sumIf(value, name = 'NOT_ENOUGH_SPACE' AND remote = 0) AS disk \
                     FROM system.errors) AS r",
        )
        .fetch_one()
        .await
        .map_err(ch_error(at))?;
    let volume = disk::volume(store).await?;
    let refusal = disk::refusal(store, "events", volume.total).await?;
    Ok((partitions, Refused { uptime, inserts }, volume, refusal))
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
/// `disk_free_min` and `PARTS_CALM`; the tick writes the row with no `collect` key. A collect that takes the lock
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

/// What the configuration sets for the governor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub disk_free_min: DiskFreeMin,
    /// `transfer_per_month`, bytes; 0 is no limit.
    pub transfer_per_month: u64,
}

/// The governor between two ticks.
pub struct Governor {
    limits: Limits,
    /// The governor of the tick of a job (`alone`).
    job: bool,
    /// What waits in the memory of collect; nothing in the tick of a job.
    wanted: Wanted,
    /// The sockets count the bytes they receive; the governor takes them at each tick.
    received: Received,
    /// The count of the month; `None` until the first tick reads it from the row.
    month: Option<MonthCount>,
    metrics: StoreMetrics,
    state: State,
    /// Since when `state.history` is what it is; `None` before the first tick.
    history_since: Option<SystemTime>,
    /// The wait of the jobs for live, beside `state`: the go-ahead of the engine stays as it is.
    give_way: GiveWay,
    /// What the last tick read that could; a tick that cannot read the engines writes it again. `None` before the first:
    /// no row is written then, as the row would give an unread disk and no refetch as facts.
    last: Option<(Look, Sizes, u64)>,
    /// The `collect` part of the row: the summary that collect builds at its own tick.
    collect: watch::Receiver<serde_json::Value>,
    /// The refused inserts at the last read; `None` before the first.
    refused: Option<Refused>,
}

impl Governor {
    /// `collect` gives the `collect` part of the row; a governor that no collect feeds gets the receiver of a dropped
    /// sender of `null`, and its row keeps the part as it was.
    pub fn new(
        limits: Limits,
        received: Received,
        collect: watch::Receiver<serde_json::Value>,
        metrics: StoreMetrics,
    ) -> Governor {
        Governor {
            limits,
            job: false,
            wanted: Box::new(InMemory::default),
            received,
            month: None,
            metrics,
            state: State::START,
            history_since: None,
            give_way: GiveWay::default(),
            last: None,
            collect,
            refused: None,
        }
    }

    /// The governor of the tick of a job while no session holds the collect lock (`go_ahead`): its row keeps the part of
    /// collect.
    fn alone(disk_free_min: DiskFreeMin) -> Governor {
        let limits = Limits {
            disk_free_min,
            transfer_per_month: 0,
        };
        let part = watch::channel(serde_json::Value::Null).1;
        Governor {
            job: true,
            ..Governor::new(limits, Received::default(), part, StoreMetrics::default())
        }
    }

    /// What the last tick said, also one whose row was not written; `State::START` before the first.
    pub fn state(&self) -> State {
        self.state
    }

    /// The governor of collect, which says with `wanted` what waits in its memory at each tick.
    pub fn with_wanted(self, wanted: impl Fn() -> InMemory + Send + Sync + 'static) -> Governor {
        Governor {
            wanted: Box::new(wanted),
            ..self
        }
    }

    /// One tick at `at`: read, decide, write the row and the metrics. Before the first read of the engines that succeeds no
    /// row is written: an old or absent row is no go-ahead. The count of the month comes from the row at the first tick, so
    /// a restart keeps the bytes used; until that read succeeds no tick decides. The error is the one of a row read or
    /// upsert.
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
                if let Some(row) = row.as_ref().filter(|_| self.job) {
                    // The governor of a job lives for one tick: it goes on from the row.
                    kept_free_min = row.disk_free_min();
                    self.state = State {
                        history: row.history,
                        bulk: row.bulk,
                        disk: row.guard,
                    };
                    self.history_since = Some(row.history_since);
                    // What the memory of the last collect held: a job has none.
                    kept_most = row.stages["store"]["wanted_max"].as_u64();
                }
                let stages = row.map(|r| r.stages).unwrap_or_default();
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
        let seen = match read(store).await {
            Ok(r) => {
                let look = self.look(&r);
                let mut sizes = Sizes::of(self.limits.disk_free_min, r.volume, &r.partitions, at);
                let guards = self.guards(r.volume, sizes.disk_free_min_bytes);
                if sizes.disk_free_min_bytes == 0 {
                    sizes.disk_free_min_bytes = kept_free_min.unwrap_or(0);
                }
                sizes.refusal_off = (r.refusal..sizes.disk_free_min_bytes).contains(&r.volume.free);
                self.last = Some((look, sizes, r.refetch));
                Some((look, guards))
            }
            Err(e) => {
                self.metrics.engines.looked(Err::<(), _>(e.line()));
                tracing::warn!(error = %e, "governor: the engines cannot be read");
                None
            }
        };
        let next = decide(seen, self.state, month.waits(cap, at));
        if next != self.state {
            tracing::info!(
                history = next.history.as_str(),
                bulk = next.bulk.as_str(),
                disk = next.disk.as_str(),
                parts = seen.map(|(look, _)| look.parts),
                disk_free = seen.map(|(look, _)| look.disk_free),
                "governor"
            );
        }
        let since = self
            .history_since
            .filter(|_| next.history == self.state.history);
        let since = *self.history_since.insert(since.unwrap_or(at));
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
        self.state = next;
        self.metrics
            .history_goes
            .set(i64::from(next.history == History::Goes));
        let Some((look, sizes, refetch)) = &self.last else {
            return Ok(next);
        };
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
            history: next.history,
            history_since: since,
            live: next.live(),
            // `stop` is stronger: past the collection guard live is closed, and no job goes on.
            bulk: match next.bulk {
                Bulk::MayStart | Bulk::Days if gives_way => Bulk::Pause,
                bulk => bulk,
            },
            guard: next.disk,
            parts: seen.map(|_| int(look.parts)),
            rejected: int(self.refused.unwrap_or_default().inserts),
            disk_free: int(look.disk_free),
            wanted: int(wanted),
            stages,
        };
        // The upsert writes the same row again: it runs again after an end of its connection.
        store
            .postgres_run(Again::Always, |pg| row::upsert(pg, &g))
            .await?;
        if seen.is_some() {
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

    /// What a reading says of the engine; sets its metrics.
    fn look(&mut self, r: &Reading) -> Look {
        let mut per_table = BTreeMap::<&str, u64>::new();
        for p in &r.partitions {
            let n = per_table.entry(&p.table).or_default();
            *n = (*n).max(p.parts);
        }
        let parts = per_table.values().copied().max().unwrap_or(0);
        let m = &self.metrics;
        m.parts_max.clear();
        for (table, n) in per_table {
            m.parts_max
                .get_or_create(&TableLabel {
                    table: table.to_owned(),
                })
                .set(int(n));
        }
        // The first read is the base.
        let last = self.refused.replace(r.refused).unwrap_or(r.refused);
        m.inserts_rejected_total.inc_by(r.refused.since(last));
        Look {
            parts,
            disk_free: r.volume.free,
        }
    }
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
    largest_partition: Option<PartitionBytes>,
    /// The partition with the most active parts, whose count is P; no key with no partition.
    #[serde(skip_serializing_if = "Option::is_none")]
    most_parts: Option<PartitionName>,
    months: Months,
    /// `disk::tables`: the name, the rows and the bytes of each table of `tables_bytes`, the largest first.
    tables: Vec<TableSize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PartitionBytes {
    pub table: String,
    /// The name of the partition.
    pub partition: String,
    /// The size of the partition on the disk, in bytes.
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PartitionName {
    pub table: String,
    /// The name of the partition.
    pub partition: String,
}

// docs/spec/flow.md#disk, "Freeing space under the guards".
/// The whole `created_at` months of `events` and `copy_changes` before the current one, which `prune --before` drops at
/// once under every guard.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Months {
    pub count: u64,
    pub events_bytes: u64,
    pub copies_bytes: u64,
    /// The first `MONTHS_NAMED` of them, the oldest first.
    pub oldest: Vec<MonthBytes>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MonthBytes {
    /// `YYYY-MM`, or `before 2020`.
    pub month: String,
    /// The bytes of its events.
    pub events_bytes: u64,
    /// The bytes of its copies.
    pub copies_bytes: u64,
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
                "copy_changes" => &mut sizes.entry(month).or_default().1,
                _ => continue,
            };
            *size = size.saturating_add(p.bytes);
        }
        Months {
            count: u64::try_from(sizes.len()).unwrap_or(u64::MAX),
            events_bytes: sizes.values().map(|s| s.0).sum(),
            copies_bytes: sizes.values().map(|s| s.1).sum(),
            oldest: sizes
                .iter()
                .take(MONTHS_NAMED)
                .map(|(month, (events, copies))| MonthBytes {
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
            largest_partition: min.follows(partitions).map(|p| PartitionBytes {
                table: p.table.clone(),
                partition: p.partition.clone(),
                bytes: p.bytes,
            }),
            most_parts: partitions
                .iter()
                .max_by_key(|p| p.parts)
                .map(|p| PartitionName {
                    table: p.table.clone(),
                    partition: p.partition.clone(),
                }),
            months: Months::of(partitions, at),
            tables: disk::tables(partitions),
        }
    }
}

/// The inserts that the server refused since its start (`RejectedInserts` with the local `NOT_ENOUGH_SPACE` errors), and
/// its uptime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Refused {
    uptime: u64,
    inserts: u64,
}

impl Refused {
    /// The inserts refused since the read `last`. A server restart starts the count and the uptime again from 0: after it
    /// every count is new. A restart is missed only when the new server has run longer than the old one had and has
    /// refused as many.
    fn since(self, last: Refused) -> u64 {
        if self.uptime < last.uptime || self.inserts < last.inserts {
            self.inserts
        } else {
            self.inserts - last.inserts
        }
    }
}

#[cfg(test)]
mod tests;
