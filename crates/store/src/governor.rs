//! The governor (docs/spec/flow.md#governor): every 10 s it reads the engine, applies the credit law, the epoch rule
//! and the give-up order (docs/spec/flow.md#give-up-order), sets the history credit, sends the epoch length to the
//! writer and upserts the `governor` row. So history uses only what live leaves idle. Bulk work (import, rebuilds,
//! compaction) reads the row through `go_ahead` before each block.
//!
//! `decide` and `step` are pure; `Governor::tick` and `go_ahead` are the only parts that read the engines.

use std::collections::BTreeMap;
use std::future::Future;
use std::time::{Duration, SystemTime};

use bigbrotr_core::permit::Credit;
use tokio::sync::{mpsc, watch};

use crate::disk::{self, DiskFreeMin, Guards, PartitionSize, Volume};
use crate::metrics::{StoreMetrics, TableLabel};
use crate::pg::Again;
pub use crate::pg::rows::governor::{Bulk, Guard as Disk, Live};
use crate::pg::rows::{governor as row, marked_day, wanted};
use crate::transfer::{MonthCount, Received};
use crate::{Error, Store, ch_error};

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
/// The bound on the rows of `wanted`, about 10 min of body fetch (docs/spec/flow.md, the limits table row 11): above
/// it no new NIP-77 session starts (`Neg::Hold`).
pub const WANTED_MAX: u64 = 5_000_000;
/// A `governor` row older than this is no go-ahead: collect stopped or cannot write it.
const ROW_FRESH: Duration = Duration::from_secs(30);

/// The engine signals of one tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Signals {
    /// P: the most active parts in one partition of the database.
    pub parts: u64,
    /// M: the use of the merge pool, 0 to 1.
    pub merge_pool: f64,
    /// L: the longer of the median chain time of the epochs acknowledged in the last tick and the age of the chain in
    /// flight at the tick, as a part of the epoch length; 0 when neither is there.
    pub chain_ratio: f64,
    /// `DelayedInserts` since the last tick.
    pub delayed_inserts: u64,
    /// `RejectedInserts` since the last tick. No rule of the credit reads it: ClickHouse refuses only past the delay,
    /// which is hot. The row carries it for `InsertRejected` (docs/spec/flow.md#status).
    pub rejected_inserts: u64,
    /// The lowest free space of the disks of the storage policies, bytes.
    pub disk_free: u64,
    /// The rows of `wanted`.
    pub wanted: u64,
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

/// The rule of docs/spec/flow.md#governor, in its order of evaluation, and the branch it took.
fn rule(s: &Signals, now: &State, max: u64, wanted_max: u64, g: &Guards) -> (State, Rule) {
    // `wanted` holds new NIP-77 work and never the credit: the body fetch that lowers `wanted` takes history credit,
    // so a credit of 0 for a high `wanted` would stop history for good.
    let neg = if s.wanted > wanted_max {
        Neg::Hold
    } else {
        Neg::MayStart
    };
    let now = &State { neg, ..*now };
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
    // Past the history guard the relays above the sole-source value close first.
    let live = if disk == Disk::History {
        Live::SoleClosed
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
        // Live latency is given back before history.
        if now.epoch > EPOCH_MIN {
            return (
                now.with_epoch((now.epoch / 2).max(EPOCH_MIN)),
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

async fn read(store: &Store) -> Result<Reading, Error> {
    let ch = store.clickhouse();
    let at = "read the governor signals";
    let partitions = disk::partitions(store).await?;
    // One row of aggregates: a metric or an event that has no row yet counts 0.
    let (merge_tasks, merge_size, uptime, delayed, rejected): (i64, i64, u64, u64, u64) = ch
        .query(
            "SELECT task, size, toUInt64(uptime()), delayed, rejected FROM \
             (SELECT sumIf(value, metric = 'BackgroundMergesAndMutationsPoolTask') AS task, \
                     sumIf(value, metric = 'BackgroundMergesAndMutationsPoolSize') AS size FROM system.metrics) AS m \
             CROSS JOIN (SELECT sumIf(value, event = 'DelayedInserts') AS delayed, \
                     sumIf(value, event = 'RejectedInserts') AS rejected FROM system.events) AS e",
        )
        .fetch_one()
        .await
        .map_err(ch_error(at))?;
    let volume = disk::volume(store).await?;
    let wanted = store.postgres_run(Again::Always, wanted::count).await?;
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

/// The go-ahead of bulk work now: `bulk` of the `governor` row. maintain and the import call it before each block
/// (docs/spec/flow.md#give-up-order, step 3). A row that cannot be read is no go-ahead: `pause`, as collect may have
/// stopped and nothing guards the disk.
pub async fn go_ahead(store: &Store) -> Bulk {
    match store.postgres_run(Again::Always, row::read).await {
        Ok(r) => go_ahead_at(r.as_ref(), SystemTime::now()),
        Err(e) => {
            tracing::warn!(error = %e, "governor row not read: no go-ahead");
            Bulk::Pause
        }
    }
}

/// The go-ahead that `row` gives at `now` on the host clock, the clock collect writes `at` with: its `bulk`, but
/// `pause` for an absent row and for a row more than 30 s older or ahead of `now`. The clock is a parameter so that a
/// test decides the 30 s edge on a time it holds, not on how long its host takes.
pub fn go_ahead_at(row: Option<&row::Governor>, now: SystemTime) -> Bulk {
    let age = |at: SystemTime| {
        now.duration_since(at)
            .unwrap_or_else(|ahead| ahead.duration())
    };
    match row {
        Some(r) if age(r.at) <= ROW_FRESH => r.bulk,
        _ => Bulk::Pause,
    }
}

/// What the configuration sets for the governor (docs/spec/config.md#resources).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The history cap, bytes.
    pub max: u64,
    pub disk_free_min: DiskFreeMin,
    /// `transfer_per_month`, bytes; 0 is no limit.
    pub transfer_per_month: u64,
}

/// The state of the governor between ticks: its handles and the memory of the rule.
pub struct Governor {
    credit: Credit,
    limits: Limits,
    /// The bound on `wanted`: `WANTED_MAX`, lower only in a test (`with_wanted_max`).
    wanted_max: u64,
    /// The sockets count the bytes they receive; the governor takes them at each tick.
    received: Received,
    /// The count of the month; `None` until the first tick reads it from the row.
    month: Option<MonthCount>,
    /// The writer sends the chain time of each epoch at its acknowledgement (`try_send`: a full channel drops a time,
    /// never blocks the chain).
    chain_times: mpsc::Receiver<Duration>,
    /// The writer publishes the time at which the chain took the epoch in flight, and `None` at its acknowledgement.
    chain_running: watch::Receiver<Option<SystemTime>>,
    /// The epoch length the writer uses.
    epoch_tx: watch::Sender<Duration>,
    metrics: StoreMetrics,
    state: State,
    pressed: bool,
    reason: String,
    /// The last signals and sizes read; a tick that cannot read the engines writes these. `None` before the first
    /// read: no row is written then, as the row would give an unread disk and `wanted` as facts.
    last: Option<(Signals, Sizes)>,
    /// The `collect` part of the row: the summary that collect builds at its own tick (docs/spec/flow.md#status).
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
        chain_times: mpsc::Receiver<Duration>,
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
            wanted_max: WANTED_MAX,
            received,
            month: None,
            chain_times,
            chain_running,
            epoch_tx,
            metrics,
            state: State::START,
            pressed: false,
            reason: "start".to_owned(),
            last: None,
            collect,
            counters: None,
        }
    }

    /// The governor whose bound on `wanted` is `rows`, not `WANTED_MAX`: a test reaches the bound with a few rows.
    #[cfg(feature = "testkit")]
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
    pub async fn tick(&mut self, store: &Store, at: SystemTime) -> Result<State, Error> {
        let cap = self.limits.transfer_per_month;
        let month = match self.month {
            Some(m) => m,
            None => store
                .postgres_run(Again::Always, row::read)
                .await?
                .and_then(|r| serde_json::from_value(r.stages.get("transfer")?.clone()).ok())
                .unwrap_or_else(|| MonthCount::start(at)),
        };
        let (live, history) = self.received.take();
        let month = month.at(at).add(live, history);
        self.month = Some(month);
        let spent = month.spent(cap);
        let max = self.limits.max;
        let mut ended = Vec::new();
        while let Ok(t) = self.chain_times.try_recv() {
            ended.push(t);
        }
        let running = *self.chain_running.borrow();
        let chain = chain_ratio(ended, running, at, self.state.epoch);
        // The first read of the counters is only the base of the next difference.
        let based = self.counters.is_some();
        let (next, pressed, reason, read) = match read(store).await {
            Ok(r) => {
                let s = self.signals(&r, chain);
                let sizes = Sizes {
                    record: r
                        .partitions
                        .iter()
                        .filter(|p| p.record_policy)
                        .map(|p| p.bytes)
                        .sum(),
                    volume: r.volume.total,
                };
                let step = step(
                    &s,
                    &self.state,
                    self.pressed,
                    max,
                    self.wanted_max,
                    &self.guards(r.volume, &r.partitions),
                    spent,
                );
                (step.state, step.pressed, step.reason, Some((s, sizes)))
            }
            Err(e) => {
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
            tracing::info!(
                credit = next.credit,
                epoch_ms = next.epoch.as_millis(),
                live = next.live.as_str(),
                bulk = next.bulk.as_str(),
                disk = next.disk.as_str(),
                neg = next.neg.as_str(),
                %reason,
                "governor"
            );
            self.reason = reason;
        }
        self.credit.set(next.credit);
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
            "store": { "record_bytes": sizes.record, "volume_bytes": sizes.volume },
        });
        if let Some((delayed_tick, rejected_tick)) = tick_counts {
            stages["store"]["delayed_inserts"] = delayed_tick.into();
            stages["store"]["rejected_inserts"] = rejected_tick.into();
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
        Ok(next)
    }

    /// The last value of collect, also after its sender dropped; `None` for `null` (no value yet): no key, so the
    /// upsert keeps the part of the row (a JSON `null` would replace it).
    fn collect_part(&self) -> Option<serde_json::Value> {
        let part = self.collect.borrow().clone();
        (!part.is_null()).then_some(part)
    }

    /// The thresholds on the volume and the partitions of this tick, so `"auto"` follows a partition that grows; sets
    /// the disk metrics.
    fn guards(&self, volume: Volume, partitions: &[PartitionSize]) -> Guards {
        let g = disk::thresholds(self.limits.disk_free_min.value(volume, partitions));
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
        let wanted = u64::try_from(r.wanted).unwrap_or(0);
        let s = Signals {
            parts,
            merge_pool: ratio(merges, size),
            chain_ratio,
            delayed_inserts: delayed,
            rejected_inserts: rejected,
            disk_free: r.volume.free,
            wanted,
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

/// L at the tick `at` (docs/spec/flow.md#governor): the longer of the median of the chain times `ended` since the last
/// tick and the age of the chain that took its epoch at `running`, / the epoch length. A chain stuck in a disk stall
/// writes no part and delays no insert, so only its age shows it; with no chain in flight and none ended nothing waits
/// on the disk, and L is 0. A wall clock set back gives an age of 0.
fn chain_ratio(
    mut ended: Vec<Duration>,
    running: Option<SystemTime>,
    at: SystemTime,
    epoch: Duration,
) -> f64 {
    ended.sort_unstable();
    let median = ended.get(ended.len() / 2).copied().unwrap_or_default();
    let age = running
        .and_then(|taken| at.duration_since(taken).ok())
        .unwrap_or_default();
    median.max(age).as_secs_f64() / epoch.as_secs_f64()
}

/// The sizes of the `store` part of the row, bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sizes {
    /// The active parts of the tables of the storage policy `record`; the derived tables are not the record.
    record: u64,
    /// The disk of the storage policies with the lowest free space.
    volume: u64,
}

/// The engine counters `DelayedInserts` and `RejectedInserts`, counted since the server start, and the server uptime.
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
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::{Counters, chain_ratio};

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

    // Property: L is the longer of the median chain time of the tick and the age of the chain in flight, over the
    // epoch length; 0 with no chain in flight and none ended (an idle writer, or no writer at all); a healthy chain
    // at a long epoch is never hot because no epoch ended in the tick; a chain stuck past the tick is hot.
    // Source of truth: the L row and the hot (0.5) and calm (0.25) thresholds of docs/spec/flow.md#governor; the
    // cases of PR #1103's review (a 10 s epoch whose 1.5 s chain ends 1 s after the tick; a governor with no writer).
    #[test]
    fn chain_ratio_cases() {
        let at = UNIX_EPOCH + Duration::from_secs(1_000);
        let ago = |ms| Some(at - Duration::from_millis(ms));
        let ms = |v: &[u64]| {
            v.iter()
                .map(|m| Duration::from_millis(*m))
                .collect::<Vec<_>>()
        };
        // (ended chain times, the chain in flight taken this long ago, epoch s, L)
        let cases = [
            (ms(&[]), None, 2, 0.0),
            (ms(&[]), None, 10, 0.0),
            (ms(&[200]), None, 2, 0.1),
            (ms(&[900, 100, 200, 300, 250]), None, 2, 0.125),
            (ms(&[100, 300]), None, 2, 0.15),
            (ms(&[]), ago(500), 10, 0.05),
            (ms(&[200]), ago(500), 2, 0.25),
            (ms(&[1_500]), ago(100), 2, 0.75),
            (ms(&[]), ago(9_000), 2, 4.5),
            (ms(&[200]), ago(30_000), 10, 3.0),
            (ms(&[]), Some(at + Duration::from_secs(1)), 2, 0.0),
        ];
        for (ended, running, epoch, want) in cases {
            let got = chain_ratio(ended.clone(), running, at, Duration::from_secs(epoch));
            assert!(
                (got - want).abs() < 1e-9,
                "{ended:?} {running:?} {epoch} s: {got}, want {want}"
            );
        }
    }
}
