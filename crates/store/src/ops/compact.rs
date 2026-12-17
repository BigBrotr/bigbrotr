//! Compaction of the record (docs/spec/data.md#compaction): `OPTIMIZE TABLE … PARTITION … FINAL` on each past
//! partition of `events`, `sightings` and `transitions` that meets a harm rule, the most harm first, one statement
//! at a time, only with room above the history guard and only while the governor gives bulk work the go-ahead; then
//! the daily part snapshot. Exact reads never depend on it (docs/spec/data.md#exact-counts): it buys disk space and
//! lookup time. When to run it (the hour for heavy jobs) and its cancel are maintain's.

use std::cmp::Ordering;
use std::future::Future;
use std::pin::Pin;
use std::time::SystemTime;

use crate::disk::{self, DiskFreeMin};
use crate::governor::{self, Bulk};
use crate::pg::rows::part_snapshot::{self, Part};
use crate::pg::rows::repeats::Table;
use crate::{Error, Store, ch_error, pg_error};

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
/// one of these ids of its database runs (one that a killed maintain left: the engine goes on with it), and maintain
/// can cancel them with `KILL QUERY WHERE startsWith(query_id, 'compact_')`.
pub const QUERY_ID_PREFIX: &str = "compact_";
/// The start of the engine's answer to an `OPTIMIZE` that merged nothing: `CANNOT_ASSIGN_OPTIMIZE`.
const NOOP: &str = "Code: 388.";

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

/// One `repeats` row as read before the rewrite: the reset takes off only what it read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repeats {
    pub table: Table,
    pub part: i32,
    pub rows: i64,
    pub pruned_at: Option<SystemTime>,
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
        u64::try_from(u128::from(self.partition.bytes) * ROOM_NUM / ROOM_DEN).unwrap_or(u64::MAX)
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
    /// Rows of the part snapshot written at the end.
    pub snapshot: u64,
}

/// The daily compaction, with `disk_free_min` = `min` for the history guard. A second run while one holds the job
/// lock returns `busy`. The part snapshot is written at the end, also when the governor stopped the rewrites.
pub async fn run(store: &Store, min: DiskFreeMin) -> Result<Report, Error> {
    act(store, min, None).await
}

/// `run`, which awaits `then` once the first `OPTIMIZE` returned, before its reset, and then goes on.
#[cfg(feature = "testkit")]
pub async fn run_awaiting(
    store: &Store,
    min: DiskFreeMin,
    then: impl Future<Output = ()> + Send,
) -> Result<Report, Error> {
    act(store, min, Some(Halt::Await(Box::pin(then)))).await
}

/// `run`, stopped as by a kill once the first `OPTIMIZE` returned, before its reset: the lock goes with its session.
#[cfg(feature = "testkit")]
pub async fn run_killed_after_optimize(store: &Store, min: DiskFreeMin) -> Result<Report, Error> {
    act(store, min, Some(Halt::Kill)).await
}

/// What the run does after its first `OPTIMIZE`; only the testkit sets one, so a release build constructs no variant.
#[cfg_attr(not(feature = "testkit"), allow(dead_code))]
enum Halt<'a> {
    Kill,
    Await(Pin<Box<dyn Future<Output = ()> + Send + 'a>>),
}

async fn act(store: &Store, min: DiskFreeMin, mut halt: Option<Halt<'_>>) -> Result<Report, Error> {
    let Some(lock) = Lock::take(store).await? else {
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
    // Each pass reads the engines again: the parts, the counters and the free space change while a rewrite runs, and
    // the space of a rewrite shows in the free space of the next pass. A partition gets one `OPTIMIZE` per run.
    loop {
        let plan = read_plan(store, min).await?;
        let mut targets = plan.targets.into_iter().filter(|t| {
            let mut tried = report.done.iter().chain(&report.held);
            !tried.any(|d| d.key() == t.key())
        });
        report.no_room = plan.no_room;
        let Some(target) = targets.next() else { break };
        let bulk = governor::go_ahead(store).await;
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
        lock.prove().await?;
        if !optimize(store, &database, &target).await? {
            report.held.push(target);
            continue;
        }
        match halt.take() {
            Some(Halt::Kill) => return Ok(report),
            Some(Halt::Await(then)) => then.await,
            None => {}
        }
        reset(store, &target).await?;
        report.done.push(target);
    }
    report.snapshot = snapshot(store).await?;
    lock.release().await?;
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
    let at = "read the harm counters";
    let repeats = store
        .postgres()
        .query("SELECT tbl, part, rows, pruned_at FROM repeats", &[])
        .await
        .map_err(pg_error(at))?
        .iter()
        .map(|r| {
            Ok(Repeats {
                table: r.try_get(0).map_err(pg_error(at))?,
                part: r.try_get(1).map_err(pg_error(at))?,
                rows: r.try_get(2).map_err(pg_error(at))?,
                pruned_at: r.try_get(3).map_err(pg_error(at))?,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(plan(&partitions, &repeats, volume.free, guard))
}

/// The `query_id` of the `OPTIMIZE` of `table` in `database`.
fn query_id(database: &str, table: Table) -> String {
    format!("{QUERY_ID_PREFIX}{database}_{}", table.as_str())
}

/// The record tables with an `OPTIMIZE` of this database that runs in the engine now. The ids are matched whole, so
/// a database whose name starts with this one's name stops nothing here.
async fn running(store: &Store, database: &str) -> Result<Vec<Table>, Error> {
    let ids: Vec<String> = TABLES.iter().map(|&t| query_id(database, t)).collect();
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

/// The counters of a rewritten partition lose what was read before the rewrite, in one statement. The writer adds
/// rows in its epoch transaction and a prune marks a partition at any time; what came during the rewrite stays,
/// because its rows can be in parts that the rewrite did not take.
async fn reset(store: &Store, t: &Target) -> Result<(), Error> {
    store
        .postgres()
        .execute(
            "UPDATE repeats SET rows = greatest(rows - $3, 0), \
               pruned_at = CASE WHEN pruned_at IS NOT DISTINCT FROM $4 THEN NULL ELSE pruned_at END \
             WHERE tbl = $1 AND part = $2",
            &[
                &t.partition.table.as_str(),
                &t.partition.part,
                &t.repeats,
                &t.pruned_at,
            ],
        )
        .await
        .map_err(pg_error("reset the counters of a compacted partition"))?;
    Ok(())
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
/// one statement, which `doctor` checks against the parts of the engine (docs/spec/data.md#postgresql). Returns the
/// rows written.
pub async fn snapshot(store: &Store) -> Result<u64, Error> {
    let active: Vec<ActivePart> = store
        .clickhouse()
        .query(
            "SELECT table, partition_id, min_block_number, max_block_number, rows FROM system.parts \
             WHERE active AND database = currentDatabase() AND table IN \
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

/// The job lock `compact` (docs/spec/data.md#postgresql) on a session of its own: one run at a time. Before each
/// rewrite the run proves that it still holds it: a PostgreSQL restart frees the lock, and a second run could start.
struct Lock(tokio_postgres::Client);

impl Lock {
    /// `None` while another process holds it.
    async fn take(store: &Store) -> Result<Option<Lock>, Error> {
        let client = super::lock_session(store, "compact").await?;
        let got: bool = client
            .query_one("SELECT pg_try_advisory_lock(hashtext('compact'))", &[])
            .await
            .map_err(pg_error("take the job lock compact"))?
            .get(0);
        Ok(got.then_some(Lock(client)))
    }

    /// An answer on the session of the lock proves that it held the lock since `take`: the client never connects again.
    async fn prove(&self) -> Result<(), Error> {
        self.0.query_one("SELECT 1", &[]).await.map_err(pg_error(
            "prove the job lock compact: its session ended, so another run can rewrite; this one stopped",
        ))?;
        Ok(())
    }

    async fn release(self) -> Result<(), Error> {
        self.0
            .query_one("SELECT pg_advisory_unlock(hashtext('compact'))", &[])
            .await
            .map_err(pg_error("free the job lock compact"))?;
        Ok(())
    }
}
