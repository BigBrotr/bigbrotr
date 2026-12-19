//! The governor (docs/spec/flow.md#governor): every 10 s it reads the engine, applies the credit law, the epoch rule
//! and the give-up order (docs/spec/flow.md#give-up-order), sets the history credit, sends the epoch length to the
//! writer and upserts the `governor` row. So history uses only what live leaves idle. Bulk work (import, rebuilds,
//! compaction) reads the row through `go_ahead` before each block.
//!
//! `decide` and `step` are pure; `Governor::tick` and `go_ahead` are the only parts that read the engines.

use std::collections::BTreeMap;
use std::future::Future;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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
/// About 10 min of body fetch (docs/spec/flow.md, the limits table row 11).
const WANTED_HOT: u64 = 5_000_000;
/// A `governor` row older than this is no go-ahead: collect stopped or cannot write it.
const ROW_FRESH: Duration = Duration::from_secs(30);
/// How long a counted refusal stays in `stages.store.rejected_inserts` (docs/spec/flow.md#status): 6 ticks, so a
/// reader that reads the row at least once a minute sees every refusal.
pub const REFUSED_WINDOW: Duration = Duration::from_secs(60);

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
    /// which is hot. The row carries it for `InsertRejected` ([`Refusals`]).
    pub rejected_inserts: u64,
    /// The lowest free space of the disks of the storage policies, bytes.
    pub disk_free: u64,
    /// The rows of `wanted`.
    pub wanted: u64,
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
}

impl State {
    /// After every start: credit 0, the normal epoch, every live subscription read, bulk work waits for a calm tick.
    pub const START: State = State {
        credit: 0,
        epoch: EPOCH_MIN,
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
    if s.wanted > WANTED_HOT {
        why.push(format!("wanted {} > {WANTED_HOT}", s.wanted));
    }
    why
}

fn calm(s: &Signals) -> bool {
    s.parts < PARTS_CALM && s.merge_pool < MERGE_CALM && s.chain_ratio < CHAIN_CALM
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

/// The next state from the signals of one tick, the state now and the history cap `max` (docs/spec/flow.md#governor).
pub fn decide(s: &Signals, now: &State, max: u64, g: &Guards) -> State {
    rule(s, now, max, g).0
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
    g: &Guards,
    day_spent: bool,
) -> Step {
    let (mut next, rule) = rule(s, now, max, g);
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
    refusals: Refusals,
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
            refusals: Refusals::default(),
        }
    }

    /// One tick at `at`: read, decide, set the credit and the epoch, write the row and the metrics. An engine that
    /// cannot be read halves the credit: no signal is no proof of calm. Before the first read no row is written: an
    /// old or absent row is no go-ahead. The count of the month comes from the row at the first tick, so a restart
    /// keeps the bytes used; until that read succeeds no tick decides. The error is the one of a row read or upsert.
    pub async fn tick(&mut self, store: &Store, at: SystemTime) -> Result<State, Error> {
        let cap = self.limits.transfer_per_month;
        let month = match self.month {
            Some(m) => m,
            None => {
                let last = store.postgres_run(Again::Always, row::read).await?;
                // The refusals that the governor before this one counted: this one has no base yet to count them.
                if let Some(r) = &last {
                    self.refusals.carry(r);
                }
                last.and_then(|r| serde_json::from_value(r.stages.get("transfer")?.clone()).ok())
                    .unwrap_or_else(|| MonthCount::start(at))
            }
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
                    &self.guards(r.volume, &r.partitions),
                    spent,
                );
                (step.state, step.pressed, step.reason, Some((s, sizes)))
            }
            Err(e) => {
                tracing::warn!(error = %e, "governor: the engines cannot be read");
                let mut next = self.state.halved(max);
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
        let counted = read.as_ref().filter(|_| based).map(|(s, _)| s);
        let delayed_tick = counted.map(|s| s.delayed_inserts);
        let rejected = self.refusals.key(at, counted.map(|s| s.rejected_inserts));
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
        let counters = self.counters.unwrap_or_default();
        let mut stages = serde_json::json!({
            "transfer": month,
            "store": { "record_bytes": sizes.record, "volume_bytes": sizes.volume },
        });
        if let Some(n) = delayed_tick {
            stages["store"]["delayed_inserts"] = n.into();
        }
        if let Some(n) = rejected {
            stages["store"]["rejected_inserts"] = n.into();
        }
        if let Some(ms) = self.refusals.newest_ms() {
            stages["store"]["rejected_at_ms"] = ms.into();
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
            delayed: int(counters.delayed),
            rejected: int(counters.rejected),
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

/// The rejected inserts that a governor counted in the last [`REFUSED_WINDOW`], each at the time of the tick that
/// counted it: the value of `stages.store.rejected_inserts` (docs/spec/flow.md#status). Why a window and not the count
/// of one tick: the reader of `InsertRejected` samples one row that the last writer replaces, so a count of one tick is
/// lost when two ticks fall between two reads, or when the tick of another governor replaces the `store` part.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Refusals(Vec<(SystemTime, u64)>);

impl Refusals {
    /// Takes over the refusals of `row`, written by another governor (or an earlier start of this one): its count at
    /// the time of its newest refusal (`rejected_at_ms`, else the time of the row), so a chain of new governors, as a
    /// job's tick before each block, never holds a count past its window. Never later than the row: a later time would
    /// hold the count past the window. A key that is no count is no refusal.
    fn carry(&mut self, row: &row::Governor) {
        let store = row.stages.get("store");
        let key = |k: &str| {
            store
                .and_then(|s| s.get(k))
                .and_then(serde_json::Value::as_u64)
        };
        let newest = key("rejected_at_ms")
            .and_then(|ms| UNIX_EPOCH.checked_add(Duration::from_millis(ms)))
            .map_or(row.at, |t| t.min(row.at));
        if let Some(n) = key("rejected_inserts").filter(|n| *n > 0) {
            self.0.push((newest, n));
        }
    }

    /// The key of the tick at `at` that counted `counted` rejected inserts (`None`: no count, as the counters were not
    /// read or had no base). The sum of the window, which drops what is [`REFUSED_WINDOW`] or more older than `at`;
    /// `None` when the tick counted nothing and the window holds no refusal, so no reader takes an unmeasured 0. A
    /// time ahead of `at` (a clock set back) stays: a refusal is never dropped before a reader could see it.
    fn key(&mut self, at: SystemTime, counted: Option<u64>) -> Option<u64> {
        if let Some(n) = counted.filter(|n| *n > 0) {
            self.0.push((at, n));
        }
        self.0.retain(|(t, _)| {
            at.duration_since(*t)
                .map_or(true, |age| age < REFUSED_WINDOW)
        });
        let sum = self
            .0
            .iter()
            .fold(0_u64, |sum, (_, n)| sum.saturating_add(*n));
        (counted.is_some() || sum > 0).then_some(sum)
    }

    /// The time of the newest refusal of the window, Unix ms; `None` when it holds none.
    fn newest_ms(&self) -> Option<u64> {
        let newest = self.0.iter().map(|(t, _)| *t).max()?;
        let ms = newest
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        Some(u64::try_from(ms).unwrap_or(u64::MAX))
    }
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

    use super::{Counters, REFUSED_WINDOW, Refusals, chain_ratio, row};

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

    fn row_with(at: std::time::SystemTime, store: serde_json::Value) -> row::Governor {
        row::Governor {
            at,
            credit: 0,
            cap: 0,
            epoch_ms: 2_000,
            live: row::Live::Reading,
            bulk: row::Bulk::Pause,
            guard: row::Guard::None,
            p: None,
            m: None,
            l: None,
            delayed: 0,
            rejected: 0,
            disk_free: 0,
            wanted: 0,
            reason: String::new(),
            stages: serde_json::json!({ "store": store }),
        }
    }

    // Property: `rejected_inserts` holds each counted refusal from the tick that counted it until 60 s after it, never
    // less: a reader that reads one row in each minute sees it, also when two ticks fall between two reads (the
    // finding on #1773) and when a new governor replaces the row at its first tick, which has no base (it carries the
    // row's count at the time of its newest refusal, so a chain of new governors drops it on time). A tick that counted nothing writes no key unless the window holds a refusal, so
    // no reader takes an unmeasured 0; a tick that counted 0 with an empty window writes 0, and the alert ends.
    // Hostile keys (no number, negative, a fraction, a string) carry nothing; a clock set back drops nothing; a sum
    // past u64 saturates. Source of truth: docs/spec/flow.md#status (`rejected_inserts`, the window of 60 s) and the
    // two loss cases of the review of PR #1771 (issuecomment-7860955073), written out as ticks here.
    #[test]
    fn refusal_window() {
        let t = |s: u64| UNIX_EPOCH + Duration::from_secs(1_000 + s);
        let mut w = Refusals::default();
        // First tick of a governor on an empty row: no base, nothing carried.
        assert_eq!(w.key(t(0), None), None);
        assert_eq!(w.key(t(10), Some(0)), Some(0));
        assert_eq!(w.key(t(20), Some(2)), Some(2));
        // Two ticks before the next read: the read after the second still sees the 2.
        assert_eq!(w.key(t(30), Some(0)), Some(2));
        assert_eq!(w.key(t(40), Some(1)), Some(3));
        // A tick that cannot read the counters keeps the measured refusals of its window.
        assert_eq!(w.key(t(50), None), Some(3));
        // The edge: 59.999 s after the tick that counted the 2 it holds, at 60 s it is gone.
        assert_eq!(w.key(t(79) + Duration::from_millis(999), Some(0)), Some(3));
        assert_eq!(w.key(t(80), Some(0)), Some(1));
        assert_eq!(w.key(t(100), Some(0)), Some(0));
        assert_eq!(w.key(t(110), None), None);

        // The finding: collect counts 1 at t=0, a job's first governor ticks at t=3 with no base.
        let mut job = Refusals::default();
        job.carry(&row_with(
            t(0),
            serde_json::json!({ "rejected_inserts": 1 }),
        ));
        assert_eq!(job.key(t(3), None), Some(1));
        assert_eq!(job.key(t(13), Some(0)), Some(1));
        assert_eq!(job.key(t(60), Some(0)), Some(0));
        // A new governor before each block of a job: each carries the time of the refusal, not of the row before.
        let ms = |s: u64| (1_000 + s) * 1_000;
        let mut row = row_with(
            t(0),
            serde_json::json!({ "rejected_inserts": 2, "rejected_at_ms": ms(0) }),
        );
        for (tick, want) in [(20, Some(2)), (40, Some(2)), (59, Some(2)), (60, None)] {
            let mut fresh = Refusals::default();
            fresh.carry(&row);
            let key = fresh.key(t(tick), None);
            assert_eq!(key, want, "block at {tick}");
            let mut store = serde_json::json!({});
            if let Some(n) = key {
                store["rejected_inserts"] = n.into();
            }
            if let Some(m) = fresh.newest_ms() {
                store["rejected_at_ms"] = m.into();
            }
            let at_ms = key.map(|_| serde_json::Value::from(ms(0)));
            assert_eq!(store.get("rejected_at_ms"), at_ms.as_ref());
            row = row_with(t(tick), store);
        }
        // A time after its row is the row's time: a hostile far time never holds the count past the window.
        let mut ahead = Refusals::default();
        ahead.carry(&row_with(
            t(0),
            serde_json::json!({ "rejected_inserts": 1, "rejected_at_ms": u64::MAX }),
        ));
        assert_eq!(ahead.key(t(60), None), None);
        // A carried row older than the window is no refusal now.
        let mut late = Refusals::default();
        late.carry(&row_with(
            t(0),
            serde_json::json!({ "rejected_inserts": 4 }),
        ));
        assert_eq!(late.key(t(0) + REFUSED_WINDOW, None), None);

        for hostile in [
            serde_json::json!({}),
            serde_json::json!({ "rejected_inserts": null }),
            serde_json::json!({ "rejected_inserts": -1 }),
            serde_json::json!({ "rejected_inserts": 1.5 }),
            serde_json::json!({ "rejected_inserts": "9" }),
            serde_json::json!({ "rejected_inserts": 0, "rejected_at_ms": 1 }),
            serde_json::json!({ "rejected_at_ms": 1_001_000 }),
            serde_json::json!("store"),
        ] {
            let mut w = Refusals::default();
            w.carry(&row_with(t(0), hostile.clone()));
            assert_eq!(w.key(t(1), None), None, "{hostile}");
        }

        // A clock set back an hour keeps the refusal of the later time; a sum past u64 saturates.
        let mut back = Refusals::default();
        assert_eq!(back.key(t(3_600), Some(5)), Some(5));
        assert_eq!(back.key(t(0), Some(0)), Some(5));
        assert_eq!(back.key(t(10), Some(u64::MAX)), Some(u64::MAX));
    }
}
