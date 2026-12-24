//! Compaction of the record (docs/spec/data.md#compaction): `OPTIMIZE TABLE … PARTITION … FINAL` on each past
//! partition of `events`, `sightings` and `transitions` that meets a harm rule, the most harm first, one statement
//! at a time, only with room above the history guard and only while the governor gives bulk work the go-ahead, and
//! each after the parts that the one before it replaced are gone (docs/spec/data.md#replaced-parts); then the daily
//! part snapshot. Exact reads never depend on it (docs/spec/data.md#exact-counts): it buys disk space and lookup time.
//! When to run it (the hour for heavy jobs) and its cancel are maintain's.

use std::cmp::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::Hooks;
use crate::disk::{self, DiskFreeMin};
use crate::governor::{self, Bulk};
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
/// The record tables that compaction rewrites; `transitions` has parts from v0.5.
const TABLES: [Table; 3] = [Table::Events, Table::Sightings, Table::Transitions];
/// The start of the `query_id` of each `OPTIMIZE`: `compact_<database>_<table>`. A run starts no `OPTIMIZE` while
/// one of these ids of its database runs (one that a killed maintain left: the engine goes on with it), and
/// `bulk::cancel` cancels the ids of its database.
pub const QUERY_ID_PREFIX: &str = "compact_";
/// The start of the engine's answer to an `OPTIMIZE` that merged nothing: `CANNOT_ASSIGN_OPTIMIZE`.
const NOOP: &str = "Code: 388.";
/// The longest wait for the parts that a rewrite replaced, from the end of the rewrite (start value,
/// docs/spec/data.md#replaced-parts): the engine removes them after its `old_parts_lifetime` (480 s), and on the
/// full-density month they went 651 s after the end (measured, #523). A test passes a shorter one (`Hooks::bound`).
pub const REPLACED_WAIT: Duration = Duration::from_secs(900);
/// The reads of `system.parts` in that wait: one every 10 s of 900 s, and as often in the shorter wait of a test.
const REPLACED_READS: u32 = 90;
const PROVE: &str =
    "prove the job lock compact: its session ended, so another run can rewrite; this one stopped";

/// The active parts of one partition of a record table, summed. The current month is never one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Partition {
    pub table: Table,
    /// The partition value: YYYYMM, 0 or 1, as `repeats.part`.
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

impl Target {
    /// The harm as a multiple of its rule, the larger of the two: active parts over 30, the repeat share over 5%.
    /// An exact fraction `(numerator, denominator)`; a denominator 0 is infinite: repeats in a partition of no rows.
    pub fn harm(&self) -> (u128, u128) {
        let p = &self.partition;
        let parts = u128::from(p.parts);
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

    fn key(&self) -> (Table, i32) {
        (self.partition.table, self.partition.part)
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
            t.pruned_at.is_some() || p.parts > PARTS_MAX || share > u128::from(p.rows)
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
    /// The partitions rewritten, in their order; their counters lost what was read before the rewrite.
    pub done: Vec<Target>,
    /// The partitions that meet a rule but would leave the free space at or under the history guard.
    pub no_room: Vec<Target>,
    /// The go-ahead that stopped the run, and the partitions left for the next one.
    pub stopped: Option<Bulk>,
    pub waiting: Vec<Target>,
    /// The tables whose `OPTIMIZE` of an earlier run (a killed maintain) still ran in the engine: the run stopped
    /// before its next one, and its partitions wait for the next run.
    pub running: Vec<Table>,
    /// The partitions whose `OPTIMIZE` merged nothing (a merge or a mutation of the partition ran): their parts and
    /// their counters are as before, the run went on to the next partition, and the next run tries them again.
    pub held: Vec<Target>,
    /// The parts that the last rewrite replaced and that were still on disk at the end of their wait (a read held
    /// them): the run ended there, and its partitions wait for the next run.
    pub replaced_left: Option<Replaced>,
    /// Rows of the part snapshot written at the end.
    pub snapshot: u64,
}

/// The parts that one rewrite replaced, still on disk: the partition and their bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replaced {
    pub table: Table,
    pub part: i32,
    pub bytes: u64,
}

/// A point of a run where a test acts (`Hooks`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// An `OPTIMIZE` rewrote its partition and the checkpoint names it; the counters are not reset yet.
    Rewritten,
    /// A read of the wait found replaced parts on disk; the go-ahead is not read yet.
    Waiting,
    /// A read of the wait found no replaced part on disk: the wait is over; the next pass did not read the parts yet.
    Gone,
}

/// A rewrite as the checkpoint of the job row `compact` keeps it: the table, the partition, and the end of its
/// `OPTIMIZE` in seconds on the clock of ClickHouse, the clock of `remove_time`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rewrite {
    table: Table,
    part: i32,
    end_s: u32,
}

/// How the wait for the parts that a rewrite replaced ended.
enum Wait {
    /// None is on disk.
    Gone,
    /// The go-ahead of the governor is not `may_start`.
    Stopped(Bulk),
    /// Some were still on disk at the end of the wait.
    Left(Replaced),
}

/// The daily compaction, with `disk_free_min` = `min` for the history guard. A second run while one holds the job
/// lock returns `busy`. The part snapshot is written at the end, also when the governor stopped the rewrites.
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
    let mut report = Report::default();
    // The rewrite whose replaced parts the next pass waits for: first the one of the checkpoint, which a run that a
    // pause or a kill ended in its wait leaves, then the last one of this run (docs/spec/data.md#replaced-parts).
    let mut last = checkpoint(store, wait).await?;
    // Each pass reads the engines again: the parts, the counters and the free space change while a rewrite runs, and
    // the space of a rewrite shows in the free space of the next pass. A partition gets one `OPTIMIZE` per run.
    loop {
        let waited = match last.take() {
            Some(rewrite) => wait_replaced(store, rewrite, wait, min, &mut hooks).await?,
            None => Wait::Gone,
        };
        let plan = read_plan(store, min).await?;
        let mut targets = plan.targets.into_iter().filter(|t| {
            let mut tried = report.done.iter().chain(&report.held);
            !tried.any(|d| d.key() == t.key())
        });
        report.no_room = plan.no_room;
        match waited {
            Wait::Gone => {}
            Wait::Stopped(bulk) => {
                report.stopped = Some(bulk);
                report.waiting = targets.collect();
                break;
            }
            Wait::Left(left) => {
                report.replaced_left = Some(left);
                report.waiting = targets.collect();
                break;
            }
        }
        let Some(target) = targets.next() else { break };
        let bulk = governor::go_ahead(store, min).await;
        if bulk != Bulk::MayStart {
            report.stopped = Some(bulk);
            report.waiting = std::iter::once(target).chain(targets).collect();
            break;
        }
        // A rewrite left running takes disk that the free space does not show yet, so no second one starts beside it.
        let running = running(store, &database).await?;
        if !running.is_empty() {
            report.running = running;
            report.waiting = std::iter::once(target).chain(targets).collect();
            break;
        }
        lock.prove(PROVE).await?;
        match optimize(store, &database, &target).await {
            Ok(true) => {}
            Ok(false) => {
                report.held.push(target);
                continue;
            }
            Err(e) => {
                // A rewrite that fails every day leaves its partition too. The error of the engine is the one to report.
                let _ = keep_wait(store, true).await;
                return Err(e);
            }
        }
        let rewrite = Rewrite {
            table: target.partition.table,
            part: target.partition.part,
            end_s: clock(store).await?,
        };
        save(store, rewrite).await?;
        last = Some(rewrite);
        if hooks.halted(|s| *s == Step::Rewritten).await {
            return Ok(report);
        }
        repeats::reset(
            store.postgres(),
            target.partition.table,
            target.partition.part,
            target.repeats,
            target.pruned_at,
            SystemTime::UNIX_EPOCH + Duration::from_secs(rewrite.end_s.into()),
        )
        .await?;
        report.done.push(target);
    }
    let left = [&report.waiting, &report.no_room, &report.held];
    keep_wait(store, left.iter().any(|l| !l.is_empty())).await?;
    report.snapshot = snapshot(store).await?;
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
               AND partition_id != toString(toYYYYMM(now(), 'UTC')) \
             GROUP BY table, part ORDER BY table, part",
        )
        .bind(names)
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

/// The checkpoint of the job row `compact`, the newest row of that name; empty with none, and for one that is no object.
/// The job lock covers the read and the write that follows it.
async fn position(store: &Store) -> Result<serde_json::Map<String, serde_json::Value>, Error> {
    let found = job::position(store.postgres(), JOB).await?;
    Ok(match found {
        Some(serde_json::Value::Object(fields)) => fields,
        _ => serde_json::Map::new(),
    })
}

/// Writes `rewrite` into the checkpoint of the job row `compact`, or into a first row.
async fn save(store: &Store, rewrite: Rewrite) -> Result<(), Error> {
    let mut fields = position(store).await?;
    fields.insert("table".into(), rewrite.table.as_str().into());
    fields.insert("part".into(), rewrite.part.into());
    fields.insert("end_s".into(), rewrite.end_s.into());
    job::set_position(
        store.postgres(),
        JOB,
        &serde_json::Value::Object(fields),
        SystemTime::now(),
    )
    .await
}

/// The end of a run that `left` a partition, or none: `waits_since` of the checkpoint stays the end of the first run in
/// a row that left one, and goes with a run that leaves none. An end later than now comes from a clock that was ahead:
/// it counts from now.
async fn keep_wait(store: &Store, left: bool) -> Result<(), Error> {
    let now = SystemTime::now();
    let now_ms = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let mut fields = position(store).await?;
    let since = fields.remove(job::WAITS_SINCE).and_then(|v| v.as_i64());
    let kept = left.then(|| since.map_or(now_ms, |since| since.min(now_ms)));
    if kept == since {
        return Ok(());
    }
    if let Some(since) = kept {
        fields.insert(job::WAITS_SINCE.into(), since.into());
    }
    job::set_position(
        store.postgres(),
        JOB,
        &serde_json::Value::Object(fields),
        now,
    )
    .await
}

/// The rewrite in the checkpoint of the newest job row `compact` while its end is less than `wait` old on the clock of
/// ClickHouse: a run waits for its replaced parts first. `None` with none, for an older one (its wait is over: the run
/// that wrote it waited, or a run after it), and for a checkpoint that this binary cannot read or that names no record
/// table of compaction.
async fn checkpoint(store: &Store, wait: Duration) -> Result<Option<Rewrite>, Error> {
    let found = position(store).await?;
    let read = |v: serde_json::Map<String, serde_json::Value>| {
        Some(Rewrite {
            table: table_of(v.get("table")?.as_str()?)?,
            part: i32::try_from(v.get("part")?.as_i64()?).ok()?,
            end_s: u32::try_from(v.get("end_s")?.as_u64()?).ok()?,
        })
    };
    let Some(rewrite) = read(found) else {
        return Ok(None);
    };
    let now = u64::from(clock(store).await?);
    Ok((now < u64::from(rewrite.end_s) + wait.as_secs()).then_some(rewrite))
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

/// Waits until the parts that `rewrite` replaced are gone (`replaced`). One read every `wait` / 90, until `wait` after
/// the end of the rewrite: parts still there then are `Left`, at the first read with a `wait` of 0. After each read that
/// finds parts, the go-ahead of the governor: a pause or a stop ends the wait.
async fn wait_replaced(
    store: &Store,
    rewrite: Rewrite,
    wait: Duration,
    min: DiskFreeMin,
    hooks: &mut Hooks<'_, Step>,
) -> Result<Wait, Error> {
    let (table, part) = (rewrite.table, rewrite.part);
    loop {
        let on_disk = replaced(
            store,
            table.as_str(),
            &part.to_string(),
            rewrite.end_s,
            wait,
        )
        .await?;
        if on_disk.parts == 0 {
            hooks.reached(|s| *s == Step::Gone).await;
            return Ok(Wait::Gone);
        }
        if on_disk.past {
            return Ok(Wait::Left(Replaced {
                table,
                part,
                bytes: on_disk.bytes,
            }));
        }
        hooks.reached(|s| *s == Step::Waiting).await;
        let bulk = governor::go_ahead(store, min).await;
        if bulk != Bulk::MayStart {
            return Ok(Wait::Stopped(bulk));
        }
        tokio::time::sleep(wait / REPLACED_READS).await;
    }
}

#[derive(clickhouse::Row, serde::Deserialize)]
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
    let active: Vec<ActivePart> = store
        .clickhouse()
        .query(
            "SELECT table, partition_id, min_block_number, max_block_number, rows FROM system.parts \
             WHERE active AND rows > 0 AND NOT has_lightweight_delete AND database = currentDatabase() AND table IN \
               (SELECT name FROM system.tables WHERE database = currentDatabase() AND storage_policy = 'record') \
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
    part_snapshot::replace(store.postgres(), SystemTime::now(), &parts).await
}
