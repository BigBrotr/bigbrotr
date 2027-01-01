//! `prune_stats`: the statistics rows of the months that a removal takes from the record
//! (docs/spec/data.md#prune-stats). Once the events of a month are gone nothing can count them again, so a removal of
//! whole months first writes a copy of these rows into the record, where a backup finds them. A rebuild takes the
//! removed months from the newest copy and from nowhere else.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use bigbrotr_core::{clock, unix_ms};
use serde::Deserialize;

use super::{Lock, author, keys, room};
use crate::disk::DiskFreeMin;
use crate::governor::{self, Bulk};
use crate::ops::bulk;
use crate::pg::lock::{JobLock, Key};
use crate::pg::rows::derived::{self, Derived, State};
use crate::pg::rows::part_snapshot;
use crate::{Error, Store, ch_error};

const COPIES: &str = "prune_stats";

/// How often a removal that waits for the day job looks for a disk guard: a tick of the governor.
const GUARD_EVERY: Duration = Duration::from_secs(10);

/// A statistics table whose rows of a removed month stay.
#[derive(Clone, Copy, Debug)]
pub struct Kept {
    pub table: &'static str,
    /// The month of a row, as a partition value.
    pub month: &'static str,
}

/// Every statistics table that keeps the rows of a removed month.
pub const TABLES: [Kept; 1] = [Kept {
    table: "write_relay_span",
    // the month of the list, which holds also in the months after it
    month: "multiIf(valid_from < 1577836800, 0, valid_from >= 2208988800, 1, toYYYYMM(toDateTime(least(valid_from, 4294967295))))",
}];

/// Each table with its checkpoint, `None` for one that no job made or that holds no row.
async fn standing(store: &Store) -> Result<Vec<(&'static Kept, Option<Derived>)>, Error> {
    let mut tables = Vec::new();
    for table in &TABLES {
        let row = derived::get(store.postgres(), table.table).await?;
        tables.push((table, row.filter(|row| row.done_insert_day != 0)));
    }
    Ok(tables)
}

/// What a removal has from before the copy to after the drop: the lock of the day job, which a rebuild holds too, so no
/// day counts rows that go and that the copy lacks. Beside a rebuild it has the other lock of the day job, and with
/// neither the day stands still (`beside`).
pub struct Alone(Option<JobLock>);

impl Alone {
    pub async fn release(self) -> Result<(), Error> {
        match self.0 {
            Some(lock) => lock.release("free the lock of the day job").await,
            None => Ok(()),
        }
    }
}

/// `None`: a day is counted or a table rebuilt now.
pub async fn try_alone(store: &Store) -> Result<Option<Alone>, Error> {
    let lock = JobLock::try_take(store, Key::DAY_PASS).await?;
    Ok(lock.map(|lock| Alone(Some(lock))))
}

/// `None`: a day is counted or a table rebuilt, for `GUARD_EVERY` from here at least. The wait is for a removal that
/// lost its lock and ends now: it has this one until then.
pub(super) async fn alone_now(store: &Store) -> Result<Option<Alone>, Error> {
    if let Some(alone) = try_alone(store).await? {
        return Ok(Some(alone));
    }
    if let Some(alone) = beside(store, room::floor(store).await?).await? {
        return Ok(Some(alone));
    }
    let lock = JobLock::take_within(store, Key::DAY_PASS, GUARD_EVERY).await?;
    Ok(lock.map(|lock| Alone(Some(lock))))
}

/// The right to remove beside the one that has the lock of the day job, while that one waits for the free space that only a
/// removal brings: under the collection guard anyone, past the history guard a rebuild alone. `None`: no disk guard holds,
/// or the daily statistics go on past the history guard and end by themselves (docs/spec/flow.md#days).
pub async fn beside(store: &Store, disk_free_min: DiskFreeMin) -> Result<Option<Alone>, Error> {
    if !governor::disk_guarded(store, disk_free_min).await? {
        return Ok(None);
    }
    // No day runs, so a rebuild has the lock. It can end at the guard: with this one no day starts beside the removal.
    if let Some(lock) = JobLock::try_take(store, Key::DAY_JOB).await? {
        return Ok(Some(Alone(Some(lock))));
    }
    Ok((!days_go_on(store).await?).then_some(Alone(None)))
}

/// Whether the daily statistics may go on now, as past the history guard. They go by the last tick, so that tick says
/// whether they stand still, and no guard that is read here: the engine refusal, from which `prune` has its
/// `disk_free_min`, can be above the one of the governor (`EngineSetting`).
pub async fn days_go_on(store: &Store) -> Result<bool, Error> {
    Ok(governor::told(store).await? != Bulk::Stop)
}

/// It waits for the end of the day or of the rebuild. `keep` has the lock from its caller.
pub(super) async fn alone(store: &Store) -> Result<Alone, Error> {
    let mut told = false;
    loop {
        if let Some(alone) = alone_now(store).await? {
            return Ok(alone);
        }
        if !told {
            tracing::warn!(
                "the prune waits: a day of the statistics is counted, or one of their tables is rebuilt; nothing is \
                 removed yet"
            );
            told = true;
        }
    }
}

/// When the row of `derived` of each table was last written, at its last copy: every change of its rows writes it.
pub(super) type Seen = BTreeMap<&'static str, SystemTime>;

/// Copies the rows of `months`, whose events go, of every table that keeps them, under a proof of the lock, and returns
/// what the copies are of. A table that did not change since `seen` is copied already. A table that is not built holds no such row, and one
/// that waits for its rebuild can lack some: the copy that a month has stays the newest one.
///
/// A copy is one or more inserts of rows, then one row for each month that has some, which says that the copy is whole
/// (`row = ''`): a run that stops between them leaves rows that no reader takes, and the next copy removes them.
pub(super) async fn copy(
    store: &Store,
    lock: &Lock,
    months: &[u32],
    seen: &Seen,
) -> Result<Seen, Error> {
    let mut now = Seen::new();
    if months.is_empty() {
        return Ok(now);
    }
    for (table, row) in standing(store).await? {
        let Some(row) = row else {
            continue;
        };
        now.insert(table.table, row.updated);
        if seen.get(table.table) == Some(&row.updated) {
            continue;
        }
        let earlier = copies(store, table.table).await?;
        let mut gone = months.to_vec();
        if row.state != State::Ok {
            gone.retain(|month| earlier.iter().all(|copy| copy.month != *month));
        }
        if gone.is_empty() {
            continue;
        }
        lock.prove().await?;
        one(
            store,
            table,
            &gone,
            &earlier,
            (row.done_insert_day, row.map_version),
        )
        .await?;
    }
    Ok(now)
}

/// The copy of one table, which has the copies `earlier`. `done`: its last insert day. The rows of a later day can be in
/// place before the checkpoint names it, all of them at once (docs/spec/statistics.md#in-place), so the copy counts up to
/// the last day that a row of the month names. `canon`: its relay map; rows that an earlier removal copied can be of an
/// older one.
async fn one(
    store: &Store,
    table: &Kept,
    gone: &[u32],
    earlier: &[Copied],
    (done, canon): (i32, i32),
) -> Result<(), Error> {
    let name = table.table;
    let ch = bulk::limited(store.clickhouse());
    let failed = || ch_error(format!("copy the removed months of {name}"));
    let at = u64::try_from(clock::now_ms()).unwrap_or(0);
    let at = at.max(earlier.iter().map(|c| c.at + 1).max().unwrap_or(0));
    let month = table.month;
    ch.query(&format!(
        "INSERT INTO {COPIES} (month, tbl, at, row, done, oldest_map_version, rows) \
         SELECT toUInt32({month}), '{name}', {at}, toString(tuple(*)), insert_day, 0, 0 FROM {name} \
         WHERE {month} IN {gone:?} SETTINGS final = 1, max_partitions_per_insert_block = 0"
    ))
    .execute()
    .await
    .map_err(failed())?;
    let (of, maps): (Vec<u32>, Vec<u32>) = earlier
        .iter()
        .map(|c| (c.month, c.oldest_map_version))
        .unzip();
    ch.query(&format!(
        "INSERT INTO {COPIES} (month, tbl, at, row, done, oldest_map_version, rows) \
         SELECT month, tbl, at, '', greatest(toUInt16({done}), max(done)), \
           least(toUInt32({canon}), transform(month, CAST({of:?}, 'Array(UInt32)'), CAST({maps:?}, 'Array(UInt32)'), \
             toUInt32({canon}))), count() \
         FROM {COPIES} WHERE tbl = '{name}' AND at = {at} GROUP BY month, tbl, at \
         SETTINGS max_partitions_per_insert_block = 0"
    ))
    .execute()
    .await
    .map_err(failed())?;
    let mut made = copies(store, name).await?;
    made.retain(|copy| copy.at == at);
    let made: Vec<u32> = made.iter().map(|copy| copy.month).collect();
    if made.is_empty() {
        return Ok(());
    }
    let old = format!("tbl = '{name}' AND month IN {made:?} AND at < {at}");
    delete(store, &old).await
}

/// Deletes the rows that `filter` keeps, off the disk too: nothing compacts this table, so rows that a lightweight delete
/// hides would stay in it and in every later backup. Their parts leave the part snapshot, so `doctor` never takes an
/// emptied part for a lost one.
async fn delete(store: &Store, filter: &str) -> Result<(), Error> {
    let ch = bulk::limited(store.clickhouse());
    let failed = || ch_error("delete old copies of removed months");
    let partitions: Vec<String> = ch
        .query(&format!(
            "SELECT DISTINCT _partition_id FROM {COPIES} WHERE {filter}"
        ))
        .fetch_all()
        .await
        .map_err(failed())?;
    if partitions.is_empty() {
        return Ok(());
    }
    ch.query(&format!("ALTER TABLE {COPIES} DELETE WHERE {filter}"))
        .with_setting("mutations_sync", "1")
        .execute()
        .await
        .map_err(failed())?;
    keys::gone(store, COPIES, filter).await?;
    let partitions: Vec<&str> = partitions.iter().map(String::as_str).collect();
    part_snapshot::forget(store.postgres(), COPIES, &partitions).await
}

/// The newest whole copy of one month of a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clickhouse::Row, Deserialize)]
pub struct Copied {
    pub month: u32,
    at: u64,
    /// The last insert day that the rows count: a rebuild reads the record from the next one on.
    pub done: u16,
    /// The oldest relay map that a row counts by.
    pub oldest_map_version: u32,
    pub rows: u64,
}

/// The newest whole copy of each month that `table` has one of, the oldest month first.
pub async fn copies(store: &Store, table: &str) -> Result<Vec<Copied>, Error> {
    store
        .clickhouse()
        .query(&format!(
            "SELECT month, at, done, oldest_map_version, rows FROM {COPIES} WHERE tbl = ? AND row = '' \
             ORDER BY month, at DESC LIMIT 1 BY month"
        ))
        .bind(table)
        .fetch_all()
        .await
        .map_err(ch_error("read the copies of removed months"))
}

/// The statement that puts the rows of `copies`, copies of `table`, into `into`, a table with the same columns, without
/// those of an author whose removal ended after the copy.
pub async fn back(
    store: &Store,
    table: &str,
    into: &str,
    copies: &[Copied],
) -> Result<String, Error> {
    let columns: Vec<(String, String)> = store
        .clickhouse()
        .query(
            "SELECT name, type FROM system.columns WHERE database = currentDatabase() AND table = ? \
             AND default_kind NOT IN ('ALIAS', 'MATERIALIZED') ORDER BY position",
        )
        .bind(table)
        .fetch_all()
        .await
        .map_err(ch_error(format!("read the columns of {table}")))?;
    let types: Vec<&str> = columns.iter().map(|(_, of)| of.as_str()).collect();
    let row = types.join(", ").replace('\\', "\\\\").replace('\'', "\\'");
    let of: Vec<String> = copies
        .iter()
        .map(|c| format!("({}, {})", c.month, c.at))
        .collect();
    let rows = format!(
        "SELECT CAST(row, 'Tuple({row})') AS r, at FROM {COPIES} \
         WHERE tbl = '{table}' AND row != '' AND (month, at) IN ({})",
        of.join(", ")
    );
    let rows = author::since_removal(table, &columns, &rows);
    Ok(format!("INSERT INTO {into} {rows}"))
}

/// Forgets the copies of `months` of `table`: a person asked that nothing counts them (`rebuild --drop-removed`).
pub async fn forget(store: &Store, table: &str, months: &[u32]) -> Result<(), Error> {
    if months.is_empty() {
        return Ok(());
    }
    delete(store, &format!("tbl = '{table}' AND month IN {months:?}")).await
}

/// The tables that never count some of what a removal takes from the record at `now`: those that are not built, as each one
/// before its first rebuild and after a restore, those whose last job failed, and those that lack an insert day that has
/// ended.
pub async fn lacking(store: &Store, now: SystemTime) -> Result<Vec<&'static str>, Error> {
    let ended = i32::try_from(unix_ms(now).div_euclid(86_400_000) - 1).unwrap_or(i32::MAX);
    let is_whole = |row: &Derived| row.state == State::Ok && row.done_insert_day >= ended;
    let mut tables = standing(store).await?;
    tables.retain(|(_, row)| !row.as_ref().is_some_and(is_whole));
    Ok(tables.into_iter().map(|(table, _)| table.table).collect())
}
