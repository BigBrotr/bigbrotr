//! Compaction of the record (docs/spec/data.md#compaction): `OPTIMIZE TABLE … PARTITION … FINAL` on each partition of
//! `events` and `copy_changes` that meets a harm rule, but the one of the current month, the most harm first, only with
//! room above the history guard and only while the governor gives bulk work the go-ahead, and each after the parts that the
//! one before it replaced are gone (docs/spec/data.md#replaced-parts); then the daily part snapshot. A run rewrites one
//! partition, so the other heavy jobs go between two, and the runs that try each partition once are a round. Exact
//! reads never depend on it (docs/spec/data.md#exact-counts): it buys disk space and lookup time. When to run it (the
//! hour for heavy jobs) and its cancel are maintain's.

use std::cmp::Ordering;
use std::time::{Duration, SystemTime};

use bigbrotr_core::clock;
use serde::{Deserialize, Serialize};

use super::Hooks;
use crate::disk::{self, DiskFreeMin};
use crate::governor::{self, Bulk};
use crate::partition::OF_STANDING;
use crate::pg::lock::{JobLock, Key};
use crate::pg::rows::job;
use crate::pg::rows::part_snapshot::{self, Part};
use crate::pg::rows::repeats::{self, Repeats, Table};
use crate::{Error, Store, ch_error};

/// The job whose row holds the last rewrite; the job lock of compaction has its name.
const JOB: &str = job::COMPACT;

/// More active parts than this is harm (start value).
const PARTS_MAX: u64 = 30;
/// Known repeated rows above 1/20 (5%) of the partition's rows is harm (start value).
const SHARE_DIVISOR: u64 = 20;
/// An `OPTIMIZE … FINAL` took up to 1.34 × the partition free (measured), so the room check reserves 1.4 ×.
const ROOM_NUM: u128 = 7;
const ROOM_DEN: u128 = 5;
/// The record tables that compaction rewrites: those that a prune deletes rows from.
const TABLES: [Table; 2] = [Table::Events, Table::CopyChanges];
/// The start of the `query_id` of each `OPTIMIZE`: `compact_<database>_<table>`. A run starts no `OPTIMIZE` while
/// one of these ids of its database runs (one that a killed maintain left: the engine goes on with it), and
/// `bulk::cancel` cancels the ids of its database.
pub const QUERY_ID_PREFIX: &str = "compact_";
/// The start of the engine's answer to an `OPTIMIZE` that merged nothing: `CANNOT_ASSIGN_OPTIMIZE`.
const NOOP: &str = "Code: 388.";
/// The longest wait for the parts that a rewrite replaced, from the end of the rewrite (start value,
/// docs/spec/data.md#replaced-parts): the engine removes them after its `old_parts_lifetime` (480 s), and on the
/// full-density month they went 651 s after the end (measured, #523). A test passes another one (`Hooks::bound`).
pub const REPLACED_WAIT: Duration = Duration::from_secs(900);
const DAY_MS: i64 = 86_400_000;
const PROVE: &str =
    "prove the job lock compact: its session ended, so another run can rewrite; this one stopped";

/// The active parts of one partition of a record table, summed. The current month is never one: it will end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Partition {
    pub table: Table,
    /// The partition value, as `repeats.part`.
    pub part: i32,
    pub parts: u64,
    pub rows: u64,
    pub bytes: u64,
}

/// A partition that meets a harm rule, with its counters as read.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub partition: Partition,
    /// Rows known to repeat a stored key, as read.
    pub repeats: i64,
    /// `pruned_at` as read; `Some` is harm above any repeat share.
    pub pruned_at: Option<SystemTime>,
}

impl Partition {
    /// The parts that the merges of the engine left. Not those of the partition of `STANDING`: it gets one in every epoch,
    /// so a rewrite would be due again at once.
    fn left_parts(&self) -> u64 {
        if u32::try_from(self.part) == Ok(OF_STANDING) {
            0
        } else {
            self.parts
        }
    }
}

impl Target {
    /// The harm as a multiple of its rule, the larger of the two: active parts over 30, the repeat share over 5%.
    /// An exact fraction `(numerator, denominator)`; a denominator 0 is infinite: repeats in a partition of no rows.
    pub fn harm(&self) -> (u128, u128) {
        let p = &self.partition;
        let parts = u128::from(p.left_parts());
        let repeats = u128::try_from(self.repeats).unwrap_or(0);
        if p.rows == 0 {
            return if repeats > 0 {
                (1, 0)
            } else {
                (parts, u128::from(PARTS_MAX))
            };
        }
        // parts / 30 and 20 × repeats / rows over the one denominator 30 × rows.
        let rows = u128::from(p.rows);
        (
            parts
                .saturating_mul(rows)
                .max(repeats.saturating_mul(u128::from(SHARE_DIVISOR * PARTS_MAX))),
            u128::from(PARTS_MAX) * rows,
        )
    }

    /// The bytes that its rewrite needs free: 1.4 × the partition.
    pub fn room(&self) -> u64 {
        room(self.partition.bytes)
    }

    fn name(&self) -> (String, i32) {
        (
            self.partition.table.as_str().to_owned(),
            self.partition.part,
        )
    }

    /// Pruned first, then the larger harm; the table and the partition only make the order total.
    fn first(a: &Target, b: &Target) -> Ordering {
        b.pruned_at
            .is_some()
            .cmp(&a.pruned_at.is_some())
            .then_with(|| compare(b.harm(), a.harm()))
            .then_with(|| a.partition.table.as_str().cmp(b.partition.table.as_str()))
            .then_with(|| a.partition.part.cmp(&b.partition.part))
    }
}

/// The bytes that the rewrite of a partition of `bytes` needs free: 1.4 ×. The rewrite of a heavy migration has the same
/// rule.
pub(crate) fn room(bytes: u64) -> u64 {
    u64::try_from(u128::from(bytes) * ROOM_NUM / ROOM_DEN).unwrap_or(u64::MAX)
}

/// Two fractions of `harm`. A product saturates only far past any count of rows that a disk holds.
fn compare((an, ad): (u128, u128), (bn, bd): (u128, u128)) -> Ordering {
    match (ad, bd) {
        (0, 0) => Ordering::Equal,
        (0, _) => Ordering::Greater,
        (_, 0) => Ordering::Less,
        _ => an.saturating_mul(bd).cmp(&bn.saturating_mul(ad)),
    }
}

/// The partitions to rewrite, in their order, and those that meet a rule but have no room now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    pub targets: Vec<Target>,
    pub no_room: Vec<Target>,
}

/// The pure part: each partition that meets a harm rule (more than 30 active parts, known repeats above 5% of its
/// rows, a prune since its last compaction), in the order of harm; a target whose rewrite would leave `free` at or
/// under `history_guard` goes to `no_room`. A `repeats` row with no partition is no target: nothing is left to rewrite.
pub fn plan(partitions: &[Partition], repeats: &[Repeats], free: u64, history_guard: u64) -> Plan {
    let mut harmed: Vec<Target> = partitions
        .iter()
        .map(|p| {
            let r = repeats
                .iter()
                .find(|r| r.table == p.table && r.part == p.part);
            Target {
                partition: p.clone(),
                repeats: r.map_or(0, |r| r.rows),
                pruned_at: r.and_then(|r| r.pruned_at),
            }
        })
        .filter(|t| {
            let p = &t.partition;
            let share = u128::try_from(t.repeats).unwrap_or(0) * u128::from(SHARE_DIVISOR);
            t.pruned_at.is_some() || p.left_parts() > PARTS_MAX || share > u128::from(p.rows)
        })
        .collect();
    harmed.sort_by(Target::first);
    let (targets, no_room) = harmed
        .into_iter()
        .partition(|t| free > history_guard.saturating_add(t.room()));
    Plan { targets, no_room }
}

/// What one run did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    /// Another process held the job lock `compact`: this run changed nothing.
    pub busy: bool,
    /// The partition rewritten; its counters lost what was read before the rewrite.
    pub done: Option<Target>,
    /// The partitions that meet a rule but would leave the free space at or under the history guard.
    pub no_room: Vec<Target>,
    /// The go-ahead that stopped the run.
    pub stopped: Option<Bulk>,
    /// The partitions that the next runs of the round try.
    pub waiting: Vec<Target>,
    /// The tables whose `OPTIMIZE` of an earlier run (a killed maintain) still ran in the engine: the run stopped
    /// before its next one, and its partitions wait for the next run.
    pub running: Vec<Table>,
    /// The partitions whose `OPTIMIZE` merged nothing (a merge or a mutation of the partition ran): their parts and
    /// their counters are as before, the run went on to the next partition, and the next round tries them again.
    pub held: Vec<Target>,
    /// Parts that the last rewrite replaced are on disk: the run rewrote nothing.
    pub replaced: Option<Replaced>,
    /// Rows of the part snapshot, which the run that ends or stops a round writes.
    pub snapshot: u64,
}

impl Report {
    /// The next run can go on at once, or once the replaced parts are gone. Otherwise the round is over, or it stopped.
    pub fn goes_on(&self) -> bool {
        self.done.is_some() || self.replaced.is_some()
    }
}

/// The parts that one rewrite replaced, still on disk: the partition and their bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replaced {
    pub table: String,
    pub part: i32,
    pub bytes: u64,
}

/// A point of a run where a test acts (`Hooks`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// An `OPTIMIZE` rewrote its partition and the checkpoint names it; the counters are not reset yet.
    Rewritten,
}

/// The checkpoint of the job row `compact`, the newest row of that name. The job lock covers the read and the write.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Checkpoint {
    #[serde(flatten)]
    rewrite: Option<Rewrite>,
    /// The end of the first round in a row that left a partition, Unix ms (`job::WAITS_SINCE`); `None` after one that
    /// left none.
    #[serde(skip_serializing_if = "Option::is_none")]
    waits_since: Option<i64>,
    /// The start of the round, Unix ms: after a day the next one begins.
    #[serde(skip_serializing_if = "Option::is_none")]
    began: Option<i64>,
    /// The partitions that the runs of this round rewrote, by table and value: each gets one `OPTIMIZE` a round.
    done: Vec<(String, i32)>,
    /// Those whose `OPTIMIZE` merged nothing.
    held: Vec<(String, i32)>,
    /// Those whose last `OPTIMIZE` failed, in this round or before, the last one at the end: they are tried after the
    /// others, in this order, so each has its turn.
    failed: Vec<(String, i32)>,
}

/// The last rewrite: the table, the partition, and the end of its `OPTIMIZE` in seconds on the clock of ClickHouse, the
/// clock of `remove_time`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Rewrite {
    table: String,
    part: i32,
    end_s: u32,
}

impl Checkpoint {
    /// Empty with no row, and for a checkpoint that this binary cannot read.
    async fn read(store: &Store) -> Result<Checkpoint, Error> {
        let found = job::position(store.postgres(), JOB).await?;
        Ok(found
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default())
    }

    async fn save(&self, store: &Store) -> Result<(), Error> {
        let checkpoint = serde_json::to_value(self).unwrap_or_default();
        job::set_position(store.postgres(), JOB, &checkpoint, clock::now()).await
    }

    /// The round goes on, or a new one begins: a day after the start of the last one, and with a start later than now,
    /// which is of a clock that was ahead.
    fn begin(&mut self, now_ms: i64) {
        let is_open = |began: i64| (began..began.saturating_add(DAY_MS)).contains(&now_ms);
        if !self.began.is_some_and(is_open) {
            self.end();
            self.began = Some(now_ms);
        }
    }

    fn end(&mut self) {
        (self.began, self.done, self.held) = (None, Vec::new(), Vec::new());
    }

    /// The `targets` that the round has not tried, with those that failed after the others.
    fn left(&mut self, targets: Vec<Target>) -> Vec<Target> {
        self.failed
            .retain(|f| targets.iter().any(|t| t.name() == *f));
        let mut left: Vec<Target> = targets
            .into_iter()
            .filter(|t| !self.done.contains(&t.name()) && !self.held.contains(&t.name()))
            .collect();
        // `None`, of one that did not fail, is before each `Some`.
        left.sort_by_key(|t| self.failed.iter().position(|f| *f == t.name()));
        left
    }

    /// The end of a round, or of its run that stopped, which left a partition when `is_left`. A time later than now comes
    /// from a clock that was ahead: it counts from now.
    fn waits(&mut self, is_left: bool) {
        let now_ms = clock::now_ms();
        let since = self.waits_since.map_or(now_ms, |since| since.min(now_ms));
        self.waits_since = is_left.then_some(since);
    }

    /// The parts on disk that the last rewrite replaced, until `wait` after its end.
    async fn replaced(&self, store: &Store, wait: Duration) -> Result<Option<Replaced>, Error> {
        let Some(Rewrite { table, part, end_s }) = &self.rewrite else {
            return Ok(None);
        };
        let on_disk = replaced(store, table, &part.to_string(), *end_s, wait).await?;
        Ok((on_disk.parts > 0 && !on_disk.past).then(|| Replaced {
            table: table.clone(),
            part: *part,
            bytes: on_disk.bytes,
        }))
    }
}

/// One run of the daily compaction, with `disk_free_min` = `min` for the history guard. A second run while one holds the
/// job lock returns `busy`.
pub async fn run(store: &Store, min: DiskFreeMin) -> Result<Report, Error> {
    run_with(store, min, Hooks::default()).await
}

/// `run` with the hooks of a test at its `Step`s: a kill at `Rewritten` leaves the lock to its session. `bound` is the
/// wait for the replaced parts in place of `REPLACED_WAIT`.
pub async fn run_with(
    store: &Store,
    min: DiskFreeMin,
    mut hooks: Hooks<'_, Step>,
) -> Result<Report, Error> {
    let wait = hooks.bound.unwrap_or(REPLACED_WAIT);
    // One run at a time (docs/spec/data.md#postgresql). Before each rewrite the run proves that it still holds the
    // lock: a PostgreSQL restart frees it, and a second run could start.
    let Some(lock) = JobLock::try_take(store, Key::COMPACT).await? else {
        return Ok(Report {
            busy: true,
            ..Report::default()
        });
    };
    let database: String = store
        .clickhouse()
        .query("SELECT currentDatabase()")
        .fetch_one()
        .await
        .map_err(ch_error("read the database"))?;
    let before = Checkpoint::read(store).await?;
    let mut round = before.clone();
    round.begin(clock::now_ms());
    let mut report = Report::default();
    // Each pass reads the engines again: a try that a merge of the partition held took minutes.
    loop {
        let replaced = round.replaced(store, wait).await?;
        // After the read of the replaced parts: with none on disk the free space holds what the last rewrite gave back.
        let plan = read_plan(store, min).await?;
        let mut targets = round.left(plan.targets);
        report.no_room = plan.no_room;
        if replaced.is_some() && !(targets.is_empty() && report.no_room.is_empty()) {
            report.replaced = replaced;
            report.waiting = targets;
            break;
        }
        if targets.is_empty() {
            break;
        }
        let bulk = governor::go_ahead(store, min).await;
        if bulk != Bulk::MayStart {
            report.stopped = Some(bulk);
            report.waiting = targets;
            break;
        }
        // A rewrite left running takes disk that the free space does not show yet, so no second one starts beside it.
        let running = running(store, &database).await?;
        if !running.is_empty() {
            report.running = running;
            report.waiting = targets;
            break;
        }
        let target = targets.remove(0);
        lock.prove(PROVE).await?;
        match optimize(store, &database, &target).await {
            Ok(true) => {}
            Ok(false) => {
                round.held.push(target.name());
                report.held.push(target);
                continue;
            }
            Err(e) => {
                round.failed.retain(|f| *f != target.name());
                round.failed.push(target.name());
                round.waits(true);
                // The error of the engine is the one to report.
                let _ = round.save(store).await;
                // A round with a partition that always fails has no end, and the snapshot of the others waits for none.
                if targets.iter().all(|t| round.failed.contains(&t.name())) {
                    let _ = snapshot(store).await;
                }
                return Err(e);
            }
        }
        let end_s = clock(store).await?;
        round.rewrite = Some(Rewrite {
            table: target.partition.table.as_str().to_owned(),
            part: target.partition.part,
            end_s,
        });
        round.save(store).await?;
        if hooks.halted(|s| *s == Step::Rewritten).await {
            return Ok(report);
        }
        repeats::reset(
            store.postgres(),
            target.partition.table,
            target.partition.part,
            target.repeats,
            target.pruned_at,
            SystemTime::UNIX_EPOCH + Duration::from_secs(end_s.into()),
        )
        .await?;
        round.done.push(target.name());
        report.done = Some(target);
        report.waiting = targets;
        break;
    }
    if !report.goes_on() {
        round.waits(
            !round.held.is_empty() || !report.waiting.is_empty() || !report.no_room.is_empty(),
        );
        if report.waiting.is_empty() {
            round.end();
        }
    }
    if round != before {
        round.save(store).await?;
    }
    if !report.goes_on() {
        report.snapshot = snapshot(store).await?;
    }
    lock.release("free the job lock compact").await?;
    Ok(report)
}

/// The partitions, the counters and the room now.
async fn read_plan(store: &Store, min: DiskFreeMin) -> Result<Plan, Error> {
    let volume = disk::volume(store).await?;
    let guard = disk::thresholds(min.value(volume, &disk::partitions(store).await?)).history;
    let names: Vec<&str> = TABLES.iter().map(|t| t.as_str()).collect();
    let rows: Vec<(String, i32, u64, u64, u64)> = store
        .clickhouse()
        .query(
            "SELECT table, toInt32(partition_id) AS part, count(), sum(rows), sum(bytes_on_disk) FROM system.parts \
             WHERE active AND database = currentDatabase() AND has(?, table) \
               AND partition_id != toString(toYYYYMM(toDateTime(?, 'UTC'))) \
             GROUP BY table, part ORDER BY table, part",
        )
        .bind(names)
        .bind(clock::now_ms() / 1_000)
        .fetch_all()
        .await
        .map_err(ch_error("read the record partitions"))?;
    let partitions: Vec<Partition> = rows
        .into_iter()
        .filter_map(|(table, part, parts, rows, bytes)| {
            Some(Partition {
                table: table_of(&table)?,
                part,
                parts,
                rows,
                bytes,
            })
        })
        .collect();
    let repeats = repeats::list(store.postgres()).await?;
    Ok(plan(&partitions, &repeats, volume.free, guard))
}

/// The `query_id` of the `OPTIMIZE` of `table` in `database`.
fn query_id(database: &str, table: Table) -> String {
    format!("{QUERY_ID_PREFIX}{database}_{}", table.as_str())
}

/// The `query_id` of the `OPTIMIZE` of each table in `database`. Matched whole, so the ids of a database whose name
/// starts with this one's name are not these.
pub(super) fn query_ids(database: &str) -> Vec<String> {
    TABLES.iter().map(|&t| query_id(database, t)).collect()
}

/// The record tables with an `OPTIMIZE` of this database that runs in the engine now.
async fn running(store: &Store, database: &str) -> Result<Vec<Table>, Error> {
    let ids = query_ids(database);
    let found: Vec<String> = store
        .clickhouse()
        .query("SELECT DISTINCT query_id FROM system.processes WHERE has(?, query_id)")
        .bind(&ids)
        .fetch_all()
        .await
        .map_err(ch_error("read the rewrites that run"))?;
    Ok(TABLES
        .into_iter()
        .filter(|&t| found.contains(&query_id(database, t)))
        .collect())
}

fn table_of(name: &str) -> Option<Table> {
    TABLES.into_iter().find(|t| t.as_str() == name)
}

/// One `OPTIMIZE … FINAL` of the partition, which also rewrites a one-part partition: a prune's deleted rows go only
/// then. The engine replaces the parts at the end in one step, so a rewrite that fails or is killed leaves the old
/// parts. `false`: it merged nothing, because a merge or a mutation of the partition ran past the table's
/// `lock_acquire_timeout_for_background_operations`, which is normal for a merge of minutes. Only
/// `optimize_throw_if_noop = 1` tells that from a rewrite: without it the engine answers OK to both, and the reset
/// would clear the counters of a partition that was not rewritten.
async fn optimize(store: &Store, database: &str, t: &Target) -> Result<bool, Error> {
    let table = t.partition.table.as_str();
    let done = store
        .clickhouse()
        .query(&format!(
            "OPTIMIZE TABLE `{table}` PARTITION ID '{}' FINAL",
            t.partition.part
        ))
        .with_setting("query_id", query_id(database, t.partition.table))
        .with_setting("optimize_throw_if_noop", "1")
        .execute()
        .await;
    match done {
        Ok(()) => Ok(true),
        Err(clickhouse::error::Error::BadResponse(text)) if text.starts_with(NOOP) => Ok(false),
        Err(e) => Err(ch_error(format!(
            "compact the partition {} of {table}",
            t.partition.part
        ))(e)),
    }
}

/// The clock of ClickHouse in seconds, the clock of `remove_time` in `system.parts`.
pub(crate) async fn clock(store: &Store) -> Result<u32, Error> {
    store
        .clickhouse()
        .query("SELECT toUnixTimestamp(now())")
        .fetch_one()
        .await
        .map_err(ch_error("read the clock of clickhouse"))
}

/// The parts that a rewrite replaced, at one read.
pub(crate) struct OnDisk {
    pub(crate) parts: u64,
    pub(crate) bytes: u64,
    /// `wait` after the end of the rewrite is over.
    pub(crate) past: bool,
}

/// The parts still on disk that the rewrite of `partition` of `table`, which ended at `end_s` on the clock of
/// ClickHouse, replaced (docs/spec/data.md#replaced-parts): the inactive parts whose `remove_time` is at or before its
/// end. The read names `_state`: without that column `system.parts` leaves out a part whose files the engine removes now
/// (`Deleting`), which is still on disk. Parts that a merge of the engine replaced later do not count: on a partition
/// that gets rows they come all the time. A part that is being written is inactive too, with no `remove_time` (0): it is
/// no replaced part.
pub(crate) async fn replaced(
    store: &Store,
    table: &str,
    partition: &str,
    end_s: u32,
    wait: Duration,
) -> Result<OnDisk, Error> {
    let (parts, bytes, past): (u64, u64, u8) = store
        .clickhouse()
        .query(
            "SELECT count(), sum(bytes_on_disk), toUInt8(now() >= toDateTime(?) + ?) FROM system.parts \
             WHERE database = currentDatabase() AND table = ? AND partition_id = ? AND _state != 'Active' \
               AND remove_time > toDateTime(0) AND remove_time <= toDateTime(?)",
        )
        .bind(end_s)
        .bind(wait.as_secs())
        .bind(table)
        .bind(partition)
        .bind(end_s)
        .fetch_one()
        .await
        .map_err(ch_error("read the parts that the last rewrite replaced"))?;
    Ok(OnDisk {
        parts,
        bytes,
        past: past != 0,
    })
}

#[derive(clickhouse::Row, Deserialize)]
struct ActivePart {
    table: String,
    partition_id: String,
    min_block_number: i64,
    max_block_number: i64,
    rows: u64,
}

/// Replaces every `part_snapshot` row with the active parts of every record table (the storage policy `record`), in
/// one statement, which `doctor` checks against the parts of the engine (docs/spec/data.md#postgresql). A part with no
/// row, or with rows that a prune deleted, is left out: a merge can drop it whole, and its range would read as lost.
/// Returns the rows written.
pub async fn snapshot(store: &Store) -> Result<u64, Error> {
    let since = store.disk().since();
    let active: Vec<ActivePart> = store
        .clickhouse()
        .query(
            "SELECT table, partition_id, min_block_number, max_block_number, rows FROM system.parts \
             WHERE active AND rows > 0 AND NOT has_lightweight_delete AND database = currentDatabase() AND table IN \
               (SELECT name FROM system.tables WHERE database = currentDatabase() AND storage_policy = 'record' \
                AND NOT endsWith(name, '_next')) \
             ORDER BY table, partition_id, min_block_number",
        )
        .fetch_all()
        .await
        .map_err(ch_error("read the active parts of the record"))?;
    let parts: Vec<Part> = active
        .into_iter()
        .map(|p| Part {
            tbl: p.table,
            partition: p.partition_id,
            min_block: p.min_block_number,
            max_block: p.max_block_number,
            rows: i64::try_from(p.rows).unwrap_or(i64::MAX),
        })
        .collect();
    // A merge that a stop of the host takes back would read as lost.
    store.disk().sync(since).await?;
    part_snapshot::replace(store.postgres(), clock::now(), &parts).await
}
