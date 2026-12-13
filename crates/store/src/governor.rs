//! The governor (docs/spec/flow.md#governor): every 10 s it reads the engine, applies the credit law, the epoch rule
//! and the give-up order (docs/spec/flow.md#give-up-order), sets the history credit, sends the epoch length to the
//! writer and upserts the `governor` row. So history uses only what live leaves idle.
//!
//! `decide` and `step` are pure; `Governor::tick` is the only part that reads the engines.

use std::future::Future;
use std::time::{Duration, SystemTime};

use bigbrotr_core::permit::Credit;
use tokio::sync::{mpsc, watch};

use crate::metrics::{StoreMetrics, TableLabel};
pub use crate::pg::rows::governor::{Bulk, Guard as Disk, Live};
use crate::pg::rows::{governor as row, wanted};
use crate::{Error, Store, ch_error};

/// The tick of the loop. The thresholds below are constants: start values until the v0.2 load test, changed only by
/// a release that passes it again, so every installation behaves the same way.
pub const TICK: Duration = Duration::from_secs(10);
/// The epoch length of the writer when nothing presses (docs/spec/flow.md#epoch).
pub const EPOCH_MIN: Duration = Duration::from_secs(2);
/// The longest epoch the doubling gives.
pub const EPOCH_MAX: Duration = Duration::from_secs(10);
// A tick in which no epoch ended reads L as at least one tick / the epoch length (`Governor::chain_ratio`): at least
// 1, so hot, only while no epoch is longer than a tick.
const _: () = assert!(TICK.as_millis() >= EPOCH_MAX.as_millis());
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

/// The engine signals of one tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Signals {
    /// P: the most active parts in one partition of the database.
    pub parts: u64,
    /// M: the use of the merge pool, 0 to 1.
    pub merge_pool: f64,
    /// L: the median chain time of the epochs of the last tick, as a part of the epoch length; with no epoch ended
    /// in the tick, the time since the last chain time arrived, as a part of the epoch length.
    pub chain_ratio: f64,
    /// `DelayedInserts` since the last tick.
    pub delayed_inserts: u64,
    /// `RejectedInserts` since the last tick. No rule reads it: ClickHouse refuses only past the delay, which is hot.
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

/// The disk guards as free space in bytes (docs/spec/flow.md#disk). The caller computes them from `disk_free_min`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guards {
    /// Below it every live subscription closes.
    pub collection: u64,
    /// Below it history stops and the relays above the sole-source value close.
    pub history: u64,
    /// A guard is left only this far above it, so it does not flip at each merge.
    pub resume: u64,
}

impl Guards {
    /// The guard that holds at `free` bytes, after `prev` held at the last tick.
    pub fn disk(&self, free: u64, prev: Disk) -> Disk {
        let holds = |guard: u64, held: bool| {
            free < guard || (held && free < guard.saturating_add(self.resume))
        };
        if holds(self.collection, prev == Disk::Collection) {
            Disk::Collection
        } else if holds(self.history, prev != Disk::None) {
            Disk::History
        } else {
            Disk::None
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
    let now = State { live, disk, ..*now };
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

/// One tick with the memory of the caller.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub state: State,
    /// This tick ended with credit 0 and P > 300.
    pub pressed: bool,
    /// The reason of the change; `None` when the state did not change.
    pub reason: Option<String>,
}

/// `decide`, then the epoch rule of its caller: when the credit is 0 and P > 300 for two ticks in a row, the epoch
/// doubles, up to 10 s. `pressed`: the last tick ended with credit 0 and P > 300.
pub fn step(s: &Signals, now: &State, pressed: bool, max: u64, g: &Guards) -> Step {
    let (mut next, rule) = rule(s, now, max, g);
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
        Rule::PartsStop => why.push(format!("parts {} > {PARTS_STOP}", s.parts)),
        Rule::Halve if next.credit == 0 => {
            why.push(format!("halve below 1% of max: {}", hot(s).join(", ")))
        }
        Rule::Halve => why.push(format!("halve: {}", hot(s).join(", "))),
        Rule::EpochBack => why.push(format!("calm: {}", signals())),
        Rule::CreditUp => why.push(format!("+5% (calm: {})", signals())),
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
    /// The most active parts in one partition, per table.
    parts: Vec<(String, u64)>,
    merge_tasks: i64,
    merge_size: i64,
    /// The engine counters since the server start.
    delayed: u64,
    rejected: u64,
    disk_free: u64,
    wanted: i64,
}

async fn read(store: &Store) -> Result<Reading, Error> {
    let ch = store.clickhouse();
    let at = "read the governor signals";
    let parts: Vec<(String, u64)> = ch
        .query(
            "SELECT table, max(c) FROM (SELECT table, partition, count() AS c FROM system.parts \
             WHERE active AND database = currentDatabase() GROUP BY table, partition) GROUP BY table ORDER BY table",
        )
        .fetch_all()
        .await
        .map_err(ch_error(at))?;
    // One row of aggregates: a metric or an event that has no row yet counts 0.
    let (merge_tasks, merge_size, delayed, rejected, disk_free): (i64, i64, u64, u64, u64) = ch
        .query(
            "SELECT task, size, delayed, rejected, free FROM \
             (SELECT sumIf(value, metric = 'BackgroundMergesAndMutationsPoolTask') AS task, \
                     sumIf(value, metric = 'BackgroundMergesAndMutationsPoolSize') AS size FROM system.metrics) AS m \
             CROSS JOIN (SELECT sumIf(value, event = 'DelayedInserts') AS delayed, \
                     sumIf(value, event = 'RejectedInserts') AS rejected FROM system.events) AS e \
             CROSS JOIN (SELECT min(free_space) AS free FROM system.disks WHERE name IN \
                     (SELECT arrayJoin(disks) FROM system.storage_policies \
                      WHERE policy_name IN ('record', 'derived'))) AS d",
        )
        .fetch_one()
        .await
        .map_err(ch_error(at))?;
    let wanted = wanted::count(store.postgres()).await?;
    Ok(Reading {
        parts,
        merge_tasks,
        merge_size,
        delayed,
        rejected,
        disk_free,
        wanted,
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

/// The state of the governor between ticks: its handles and the memory of the rule.
pub struct Governor {
    credit: Credit,
    /// The history cap, bytes.
    max: u64,
    guards: Guards,
    /// The writer sends the chain time of each epoch it seals, also of an epoch with no rows (`try_send`: a full
    /// channel drops a time, never blocks the chain).
    chain_times: mpsc::Receiver<Duration>,
    /// The tick at which a chain time last arrived; `None` before the first.
    chain_seen: Option<SystemTime>,
    /// The epoch length the writer uses.
    epoch_tx: watch::Sender<Duration>,
    metrics: StoreMetrics,
    state: State,
    pressed: bool,
    reason: String,
    /// The last signals read; a tick that cannot read the engines writes these. `None` before the first read: no row
    /// is written then, as the row would give an unread disk and `wanted` as facts.
    last: Option<Signals>,
    /// The engine counters `DelayedInserts` and `RejectedInserts` at the last read; `None` before the first.
    counters: Option<(u64, u64)>,
}

impl Governor {
    pub fn new(
        credit: Credit,
        max: u64,
        guards: Guards,
        chain_times: mpsc::Receiver<Duration>,
        epoch_tx: watch::Sender<Duration>,
        metrics: StoreMetrics,
    ) -> Governor {
        credit.set(State::START.credit);
        epoch_tx.send_replace(State::START.epoch);
        Governor {
            credit,
            max,
            guards,
            chain_times,
            chain_seen: None,
            epoch_tx,
            metrics,
            state: State::START,
            pressed: false,
            reason: "start".to_owned(),
            last: None,
            counters: None,
        }
    }

    /// One tick at `at`: read, decide, set the credit and the epoch, write the row and the metrics. An engine that
    /// cannot be read halves the credit: no signal is no proof of calm. Before the first read no row is written: an
    /// old or absent row is no go-ahead. The error is the one of the row upsert.
    pub async fn tick(&mut self, store: &Store, at: SystemTime) -> Result<State, Error> {
        let chain = self.chain_ratio(at);
        let (next, pressed, reason, signals) = match read(store).await {
            Ok(r) => {
                let s = self.signals(&r, chain);
                let step = step(&s, &self.state, self.pressed, self.max, &self.guards);
                (step.state, step.pressed, step.reason, Some(s))
            }
            Err(e) => {
                tracing::warn!(error = %e, "governor: the engines cannot be read");
                let next = self.state.halved(self.max);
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
        if signals.is_some() {
            self.last = signals;
        }
        self.metrics
            .governor_credit_ratio
            .set(ratio(next.credit, self.max));
        self.metrics.epoch_seconds.set(next.epoch.as_secs_f64());
        let Some(s) = &self.last else {
            return Ok(next);
        };
        let (delayed, rejected) = self.counters.unwrap_or_default();
        let known = signals.is_some();
        let g = row::Governor {
            at,
            credit: int(next.credit),
            cap: int(self.max),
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
            stages: serde_json::Value::Object(serde_json::Map::new()),
        };
        row::upsert(store.postgres(), &g).await?;
        Ok(next)
    }

    /// The signals of a reading; updates the counter memory and the engine metrics.
    fn signals(&mut self, r: &Reading, chain_ratio: f64) -> Signals {
        // The first read is the base.
        let (delayed, rejected) = match self.counters {
            Some((d, j)) => (since(r.delayed, d), since(r.rejected, j)),
            None => (0, 0),
        };
        self.counters = Some((r.delayed, r.rejected));
        let parts = r.parts.iter().map(|(_, n)| *n).max().unwrap_or(0);
        let merges = u64::try_from(r.merge_tasks).unwrap_or(0);
        let size = u64::try_from(r.merge_size).unwrap_or(0);
        let wanted = u64::try_from(r.wanted).unwrap_or(0);
        let s = Signals {
            parts,
            merge_pool: ratio(merges, size),
            chain_ratio,
            delayed_inserts: delayed,
            rejected_inserts: rejected,
            disk_free: r.disk_free,
            wanted,
        };
        let m = &self.metrics;
        m.parts_max.clear();
        for (table, n) in &r.parts {
            m.parts_max
                .get_or_create(&TableLabel {
                    table: table.clone(),
                })
                .set(int(*n));
        }
        m.merge_pool_ratio.set(s.merge_pool);
        m.inserts_delayed_total.inc_by(delayed);
        m.inserts_rejected_total.inc_by(rejected);
        m.wanted_rows.set(r.wanted);
        s
    }

    /// L at the tick `at`: the median chain time of the epochs since the last tick / the epoch length. When no epoch
    /// ended, the time since the last chain time arrived (at least one tick, as the channel was read one tick ago) /
    /// the epoch length: a chain stuck in a disk stall writes no part and delays no insert, so only L sees it, and no
    /// signal is no proof of calm. As a tick is at least the longest epoch, that L is at least 1: hot.
    fn chain_ratio(&mut self, at: SystemTime) -> f64 {
        let mut times = Vec::new();
        while let Ok(t) = self.chain_times.try_recv() {
            times.push(t);
        }
        times.sort_unstable();
        let chain = match times.get(times.len() / 2) {
            Some(median) => {
                self.chain_seen = Some(at);
                *median
            }
            None => self
                .chain_seen
                .and_then(|seen| at.duration_since(seen).ok())
                .unwrap_or_default()
                .max(TICK),
        };
        chain.as_secs_f64() / self.state.epoch.as_secs_f64()
    }
}

/// The count of an engine counter since its value `last` at the last read. A server restart starts the counters again
/// from 0: a value below `last` is all counted since the restart.
fn since(now: u64, last: u64) -> u64 {
    now.checked_sub(last).unwrap_or(now)
}

#[cfg(test)]
mod tests {
    // Property: the difference of an engine counter is the growth since the last read, and after a server restart
    // (a value below the last one) every count since the restart.
    // Source of truth: docs/spec/flow.md#governor (the governor uses the difference of the last value); ClickHouse
    // counts `system.events` from 0 at each server start.
    #[test]
    fn counter_since() {
        for (now, last, want) in [(7, 7, 0), (12, 7, 5), (0, 7, 0), (3, 7, 3), (3, 0, 3)] {
            assert_eq!(super::since(now, last), want, "{now} after {last}");
        }
    }
}
