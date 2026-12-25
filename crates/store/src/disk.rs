//! The disk thresholds of `disk_free_min` (docs/spec/flow.md#disk): the engine refusal, the collection guard, the
//! history guard and the alert floor, and the guard that holds at a free space. The governor reads the volume and the
//! partition sizes and computes the guards at each tick; maintain writes the engine refusal into the record tables.

use bigbrotr_core::doc;

use crate::pg::rows::governor::Guard as Disk;
use crate::{Error, Store, ch_error};

/// The key `disk_free_min` of `[resources]`: `"auto"`, a size, or a percent of the volume
/// (docs/spec/config.md#resources). The configuration accepts a percent from 10 to 50.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskFreeMin {
    Auto,
    Bytes(u64),
    Percent(u8),
}

impl DiskFreeMin {
    /// `disk_free_min` in bytes on `volume`, with the partition sizes `parts` for `"auto"`.
    pub fn value(self, volume: Volume, parts: &[PartitionSize]) -> u64 {
        match self {
            DiskFreeMin::Auto => auto_value(parts),
            DiskFreeMin::Bytes(b) => b,
            DiskFreeMin::Percent(p) => scale(volume.total, u64::from(p), 100),
        }
    }

    /// The partition that `"auto"` follows; `None` before the first, and for a size or a percent, which follow none.
    pub fn follows(self, parts: &[PartitionSize]) -> Option<&PartitionSize> {
        match self {
            DiskFreeMin::Auto => largest(parts),
            DiskFreeMin::Bytes(_) | DiskFreeMin::Percent(_) => None,
        }
    }
}

/// The floor of `"auto"` (start value): a new installation has no partition to size the guards on.
pub const AUTO_FLOOR: u64 = 10_000_000_000;

/// One partition of a table of the database, from `system.parts`: what the governor reads for P and for `"auto"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartitionSize {
    pub table: String,
    pub partition: String,
    /// Active parts.
    pub parts: u64,
    /// `bytes_on_disk` of its active parts.
    pub bytes: u64,
    /// A partition of a record table: storage policy `record`, and a partition key (an unpartitioned table, as
    /// `sessions` or `relays`, has the one partition `all`, which is no month).
    pub record: bool,
}

/// The bytes of the tables that stay: every one but those that a step of a statistics job fills and then drops or puts in
/// place (docs/spec/statistics.md#in-place, #parts). These can be the largest for some minutes, and are no growth.
pub fn table_bytes(parts: &[PartitionSize]) -> u64 {
    const OF_A_STEP: [&str; 3] = ["_next", "_part", "_slice"];
    let stays = |p: &&PartitionSize| !OF_A_STEP.iter().any(|end| p.table.ends_with(end));
    let bytes = parts.iter().filter(stays).map(|p| p.bytes);
    bytes.fold(0, u64::saturating_add)
}

/// `disk_free_min = "auto"`: max(10 GB, 1.2 × the largest partition of a record table) (docs/spec/flow.md#disk). What
/// needs room is a merge, bounded by the largest partition, not by the size of the disk.
pub fn auto_value(parts: &[PartitionSize]) -> u64 {
    scale(largest(parts).map_or(0, |p| p.bytes), 6, 5).max(AUTO_FLOOR)
}

/// The largest partition of a record table; `None` before the first.
fn largest(parts: &[PartitionSize]) -> Option<&PartitionSize> {
    parts.iter().filter(|p| p.record).max_by_key(|p| p.bytes)
}

/// The disk of the `record` and `derived` storage policies with the lowest free space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Volume {
    pub free: u64,
    pub total: u64,
}

impl Volume {
    /// Free space as a part of the disk, 0 to 1; 0 for a disk of no size.
    pub fn free_ratio(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            float(self.free) / float(self.total)
        }
    }
}

// The lint guards against a silent cut; the loss in the last bits of a byte count does not change a ratio.
#[allow(clippy::as_conversions)]
fn float(x: u64) -> f64 {
    x as f64
}

/// `x × n / d` without overflow; a result above `u64::MAX` is `u64::MAX`.
fn scale(x: u64, n: u64, d: u64) -> u64 {
    u64::try_from(u128::from(x) * u128::from(n) / u128::from(d)).unwrap_or(u64::MAX)
}

/// The thresholds as free space in bytes, the fields of `disk` in `bigbrotr.status/1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guards {
    /// `disk_free_min` × 1: below it the engine refuses inserts. It must never fire.
    pub refuse: u64,
    /// × 4/3: below it every live subscription closes.
    pub collection: u64,
    /// × 5/3: below it history stops and the relays above the seen-on-no-other value close.
    pub history: u64,
    /// × 2: below it `DiskLow` fires (v0.3).
    pub alert: u64,
    /// 1/15 of `disk_free_min`: a guard is left only this far above it, so it does not flip at each merge.
    pub resume: u64,
}

/// The thresholds of `disk_free_min` = `value`: × 1, × 4/3, × 5/3 and × 2, resume 1/15 above, in the unit of `value`:
/// bytes, or a part of the volume (`"15%"` gives 15%, 20%, 25% and 30% and resumes 1 point above a guard). The one
/// place of the four factors.
pub fn thresholds(value: u64) -> Guards {
    Guards {
        refuse: value,
        collection: scale(value, 4, 3),
        history: scale(value, 5, 3),
        alert: scale(value, 2, 1),
        resume: value / 15,
    }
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

    /// The `disk` object of `bigbrotr.status/1`. `growth_per_day`: the bytes a day of the last 7 days
    /// (docs/spec/flow.md#growth). The days to the history guard are `None` while it is not known, and while the tables
    /// do not grow: they never reach the guard.
    pub fn status(
        &self,
        used_bytes: u64,
        volume: Volume,
        growth_per_day: Option<u64>,
    ) -> doc::Disk {
        let days = growth_per_day
            .and_then(|growth| volume.free.saturating_sub(self.history).checked_div(growth))
            .map(|days| u32::try_from(days).unwrap_or(u32::MAX));
        doc::Disk {
            used_bytes,
            free_bytes: volume.free,
            volume_bytes: volume.total,
            refuse_bytes: self.refuse,
            collection_guard_bytes: self.collection,
            history_guard_bytes: self.history,
            days_to_history_guard: days,
        }
    }
}

/// The volume now, from `system.disks`, read at each governor tick: a percent follows a disk that grows.
pub async fn volume(store: &Store) -> Result<Volume, Error> {
    let (free, total): (u64, u64) = store
        .clickhouse()
        .query(
            "SELECT min(free_space), argMin(total_space, free_space) FROM system.disks WHERE name IN \
             (SELECT arrayJoin(disks) FROM system.storage_policies WHERE policy_name IN ('record', 'derived'))",
        )
        .fetch_one()
        .await
        .map_err(ch_error("read the disk volume"))?;
    Ok(Volume { free, total })
}

/// The free space that a job which writes `bytes` misses now, so that the disk stays above the history guard; `None` when
/// there is room.
pub async fn missing(store: &Store, min: DiskFreeMin, bytes: u64) -> Result<Option<u64>, Error> {
    missing_above(store, min, bytes, |guards| guards.history).await
}

/// `missing` of the daily statistics, which go on past the history guard: the disk stays above the point at which live
/// comes back after the collection guard.
pub async fn missing_for_days(
    store: &Store,
    min: DiskFreeMin,
    bytes: u64,
) -> Result<Option<u64>, Error> {
    let guard = |guards: Guards| guards.collection.saturating_add(guards.resume);
    missing_above(store, min, bytes, guard).await
}

async fn missing_above(
    store: &Store,
    min: DiskFreeMin,
    bytes: u64,
    guard: impl Fn(Guards) -> u64,
) -> Result<Option<u64>, Error> {
    let volume = volume(store).await?;
    let guard = guard(thresholds(min.value(volume, &partitions(store).await?)));
    let missing = guard.saturating_add(bytes).saturating_sub(volume.free);
    Ok((missing > 0).then_some(missing))
}

/// The active partitions of every table of the database, from `system.parts`, with the parts and the bytes of each.
pub async fn partitions(store: &Store) -> Result<Vec<PartitionSize>, Error> {
    let rows: Vec<(String, String, u64, u64, bool)> = store
        .clickhouse()
        .query(
            "SELECT table, partition, count(), sum(bytes_on_disk), policy AND any(partition_id) != 'all' FROM \
               (SELECT table, partition, bytes_on_disk, partition_id, table IN (SELECT name FROM system.tables \
                  WHERE database = currentDatabase() AND storage_policy = 'record') AS policy \
                FROM system.parts WHERE active AND database = currentDatabase()) \
             GROUP BY table, partition, policy ORDER BY table, partition",
        )
        .fetch_all()
        .await
        .map_err(ch_error("read the partitions"))?;
    Ok(rows
        .into_iter()
        .map(|(table, partition, parts, bytes, record)| PartitionSize {
            table,
            partition,
            parts,
            bytes,
            record,
        })
        .collect())
}

/// The engine refusal of `disk_free_min`: a size or `"auto"` sets `min_free_disk_bytes_to_perform_insert`, a percent
/// `min_free_disk_ratio_to_perform_insert`; the other is 0, because the engine refuses below the larger of the two.
#[derive(Clone, Copy, Debug, PartialEq)]
struct EngineSetting {
    bytes: u64,
    ratio: f64,
}

impl EngineSetting {
    fn of(min: DiskFreeMin, parts: &[PartitionSize]) -> EngineSetting {
        match min {
            DiskFreeMin::Auto => EngineSetting {
                bytes: auto_value(parts),
                ratio: 0.0,
            },
            DiskFreeMin::Bytes(bytes) => EngineSetting { bytes, ratio: 0.0 },
            DiskFreeMin::Percent(p) => EngineSetting {
                bytes: 0,
                ratio: f64::from(p) / 100.0,
            },
        }
    }
}

/// Writes the engine refusal of `min` into each record table whose setting differs, with `ALTER TABLE … MODIFY
/// SETTING` (per table on ClickHouse 26.8), so a new `"auto"` value reaches the engine without a `migrate` run. The
/// store is the admin user. maintain calls it at its tick (docs/spec/flow.md#disk). Returns the tables it changed.
pub async fn apply_engine_setting(store: &Store, min: DiskFreeMin) -> Result<Vec<String>, Error> {
    let want = EngineSetting::of(min, &partitions(store).await?);
    let at = "write the engine refusal";
    // A table setting shows only in `engine_full`; an unset one is the server default 0 (system.merge_tree_settings
    // holds the server defaults, not the table values). The engine writes that text for each table that `name` leaves:
    // with the policy as the only filter that is every one of the database, 75 ms in place of 15.
    let tables: Vec<(String, u64, f64)> = store
        .clickhouse()
        .query(
            "SELECT name, \
               toUInt64OrZero(extract(engine_full, 'min_free_disk_bytes_to_perform_insert = ([0-9]+)')), \
               toFloat64OrZero(extract(engine_full, 'min_free_disk_ratio_to_perform_insert = ([0-9.e+-]+)')) \
             FROM system.tables WHERE database = currentDatabase() AND name IN \
               (SELECT name FROM system.tables WHERE database = currentDatabase() AND storage_policy = 'record') \
             ORDER BY name",
        )
        .fetch_all()
        .await
        .map_err(ch_error(at))?;
    let mut changed = Vec::new();
    for (table, bytes, ratio) in tables {
        if bytes == want.bytes && (ratio - want.ratio).abs() < 1e-9 {
            continue;
        }
        store
            .clickhouse()
            .query(&format!(
                "ALTER TABLE `{table}` MODIFY SETTING min_free_disk_bytes_to_perform_insert = {}, \
                 min_free_disk_ratio_to_perform_insert = {}",
                want.bytes, want.ratio
            ))
            .execute()
            .await
            .map_err(ch_error(at))?;
        changed.push(table);
    }
    Ok(changed)
}
