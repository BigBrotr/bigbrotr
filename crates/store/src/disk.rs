//! The disk thresholds of `disk_free_min` (docs/spec/flow.md#disk): the engine refusal, the collection guard, the
//! history guard and the alert floor, and the guard that holds at a free space. The governor reads the volume and the
//! partition sizes and computes the guards at each tick; maintain writes the engine refusal into the record tables.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use bigbrotr_core::doc;

use crate::partition::OF_STANDING;
use crate::pg::rows::governor::Guard as Disk;
use crate::{Error, Store, ch_error};

/// The key `disk_free_min` of `[resources]`: `"auto"`, a size, or a percent of the volume
/// (docs/spec/config.md#resources). The configuration accepts a percent from 10 to 50.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskFreeMin {
    Auto,
    Bytes(u64),
    Percent(u8),
    /// The engine refusal, which a prune has in place of the key: it can be up to a step (`step_up`) above its value.
    Refusal(u64),
}

impl DiskFreeMin {
    /// `disk_free_min` in bytes on `volume`, with the partition sizes `parts` for `"auto"`.
    pub fn value(self, volume: Volume, parts: &[PartitionSize]) -> u64 {
        match self {
            DiskFreeMin::Auto => auto_value(parts),
            DiskFreeMin::Bytes(b) | DiskFreeMin::Refusal(b) => b,
            DiskFreeMin::Percent(p) => scale(volume.total, u64::from(p), 100),
        }
    }

    /// The partition that `"auto"` follows; `None` before the first, and for a size or a percent, which follow none.
    pub fn follows(self, parts: &[PartitionSize]) -> Option<&PartitionSize> {
        match self {
            DiskFreeMin::Auto => largest_month(parts),
            _ => None,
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
    /// The rows of its active parts: a row that a merge will take away still counts.
    pub rows: u64,
    /// `bytes_on_disk` of its active parts.
    pub bytes: u64,
    /// A partition of a record table: storage policy `record`, and a partition key (an unpartitioned table, as
    /// `sessions` or `relays`, has the one partition `all`, which is no month).
    pub record: bool,
}

/// The ends of the names of the tables that a step of a statistics job fills and then drops or puts in place
/// (docs/spec/statistics.md#in-place, #parts).
pub(crate) const OF_A_STEP: [&str; 6] = ["_next", "_part", "_slice", "_was", "_now", "_whole"];

/// The working tables: each run of a job of the statistics or of the ranking makes its own new before it fills them, and
/// the rows of the last run can stay in them until then (docs/spec/statistics.md#working-new).
pub const WORKING: [&str; 10] = [
    "day_bodies",
    "day_events",
    "day_new",
    "day_faults",
    "list_versions",
    "rank_seeds",
    "rank_targets",
    "rank_follows",
    "rank_nodes",
    "rank_scores",
];

/// The partitions of the tables that stay: every one but those of a step and the working tables. These can be the largest
/// for some hours, and are no growth.
fn staying(parts: &[PartitionSize]) -> impl Iterator<Item = &PartitionSize> {
    let stays = |p: &&PartitionSize| {
        !WORKING.contains(&p.table.as_str()) && !OF_A_STEP.iter().any(|end| p.table.ends_with(end))
    };
    parts.iter().filter(stays)
}

/// The bytes of the tables that stay.
pub fn table_bytes(parts: &[PartitionSize]) -> u64 {
    staying(parts).fold(0, |all, p| all.saturating_add(p.bytes))
}

/// The name, the rows and the bytes of a table.
pub type TableSize = (String, u64, u64);

/// Each table that stays, the largest first; together they have the bytes of `table_bytes`.
pub fn tables(parts: &[PartitionSize]) -> Vec<TableSize> {
    let mut sizes = BTreeMap::<&str, (u64, u64)>::new();
    for p in staying(parts) {
        let (rows, bytes) = sizes.entry(&p.table).or_default();
        *rows = rows.saturating_add(p.rows);
        *bytes = bytes.saturating_add(p.bytes);
    }
    let sizes = sizes.into_iter();
    let mut sizes: Vec<TableSize> = sizes
        .map(|(table, (rows, bytes))| (table.to_owned(), rows, bytes))
        .collect();
    sizes.sort_by_key(|(.., bytes)| Reverse(*bytes));
    sizes
}

/// `disk_free_min = "auto"`: max(10 GB, 1.2 × the largest month of a record table). What needs room is a merge: the last
/// one of a month that has ended writes all of it again, whatever the size of the disk.
pub fn auto_value(parts: &[PartitionSize]) -> u64 {
    scale(largest_month(parts).map_or(0, |p| p.bytes), 6, 5).max(AUTO_FLOOR)
}

/// The largest month of a record table; `None` before the first. Not the partition of `STANDING`: it never ends, so the
/// engine merges what fits, and it grows with the record, so a guard that follows it would stop history on a disk with
/// room for years. What writes it again whole looks for its room first, as for any partition.
fn largest_month(parts: &[PartitionSize]) -> Option<&PartitionSize> {
    let of_month = |p: &&PartitionSize| p.record && p.partition != OF_STANDING.to_string();
    parts.iter().filter(of_month).max_by_key(|p| p.bytes)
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

// The part under one byte is no free space.
#[allow(clippy::as_conversions)]
fn whole(x: f64) -> u64 {
    x as u64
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
    /// × 5/3: below it history stops.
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
    let rows: Vec<(String, String, u64, u64, u64, bool)> = store
        .clickhouse()
        .query(
            "SELECT table, partition, count(), sum(rows), sum(bytes_on_disk), policy AND any(partition_id) != 'all' FROM \
               (SELECT table, partition, rows, bytes_on_disk, partition_id, table IN (SELECT name FROM system.tables \
                  WHERE database = currentDatabase() AND storage_policy = 'record') AS policy \
                FROM system.parts WHERE active AND database = currentDatabase()) \
             GROUP BY table, partition, policy ORDER BY table, partition",
        )
        .fetch_all()
        .await
        .map_err(ch_error("read the partitions"))?;
    Ok(rows
        .into_iter()
        .map(
            |(table, partition, parts, rows, bytes, record)| PartitionSize {
                table,
                partition,
                parts,
                rows,
                bytes,
                record,
            },
        )
        .collect())
}

/// The bytes of the tables that are built from the record: no backup has them, and a restore builds them again. Without
/// those of a step (`table_bytes`).
pub(crate) async fn rebuilt_bytes(store: &Store) -> Result<u64, Error> {
    store
        .clickhouse()
        .query(
            "SELECT sum(bytes_on_disk) FROM system.parts WHERE active AND database = currentDatabase() AND table IN \
               (SELECT name FROM system.tables WHERE database = currentDatabase() AND storage_policy = 'derived' \
                AND NOT arrayExists(e -> endsWith(name, e), ?))",
        )
        .bind(OF_A_STEP.as_slice())
        .fetch_one()
        .await
        .map_err(ch_error("read the size of the tables that a restore builds again"))
}

/// The engine refusal of `disk_free_min`: a size or `"auto"` sets `min_free_disk_bytes_to_perform_insert`, a percent
/// `min_free_disk_ratio_to_perform_insert`; the other is 0, because the engine refuses below the larger of the two.
#[derive(Clone, Copy, Debug, PartialEq)]
struct EngineSetting {
    bytes: u64,
    ratio: f64,
}

impl EngineSetting {
    const OFF: EngineSetting = EngineSetting {
        bytes: 0,
        ratio: 0.0,
    };

    fn of(min: DiskFreeMin, parts: &[PartitionSize]) -> EngineSetting {
        match min {
            DiskFreeMin::Auto => EngineSetting {
                bytes: match auto_value(parts) {
                    AUTO_FLOOR => AUTO_FLOOR,
                    value => step_up(value),
                },
                ratio: 0.0,
            },
            DiskFreeMin::Bytes(bytes) | DiskFreeMin::Refusal(bytes) => {
                EngineSetting { bytes, ratio: 0.0 }
            }
            DiskFreeMin::Percent(p) => EngineSetting {
                bytes: 0,
                ratio: f64::from(p) / 100.0,
            },
        }
    }

    /// The free space under which the engine refuses, on a disk of `total` bytes.
    fn under(&self, total: u64) -> u64 {
        self.bytes.max(whole(self.ratio * float(total)))
    }

    /// Whether a table with `has` keeps it. The value of `"auto"` falls when a merge removes rows of the largest
    /// partition, so one step above it stays: a partition at the edge of a step would else be written at each merge.
    fn is_kept_by(&self, has: &EngineSetting, min: DiskFreeMin) -> bool {
        let most = match min {
            DiskFreeMin::Auto => step_up(self.bytes.saturating_add(1)),
            _ => self.bytes,
        };
        (self.bytes..=most).contains(&has.bytes) && (has.ratio - self.ratio).abs() < 1e-9
    }
}

/// `bytes` rounded up to a step of a sixteenth of the highest power of two in it, so at most 1/16 above it: a partition
/// that doubles passes 16 steps, and no more `ALTER`s of each record table follow from it.
fn step_up(bytes: u64) -> u64 {
    let step = (1_u64 << bytes.max(16).ilog2()) / 16;
    bytes.div_ceil(step).saturating_mul(step)
}

/// The names of the record tables, for `refusals`.
const RECORD: &str = "SELECT name FROM system.tables \
                      WHERE database = currentDatabase() AND storage_policy = 'record'";

/// The engine refusal of each table that the query `tables` names.
async fn refusals(store: &Store, tables: &str) -> Result<Vec<(String, EngineSetting)>, Error> {
    // A table setting shows only in `engine_full`; an unset one is the server default 0 (system.merge_tree_settings
    // holds the server defaults, not the table values). The engine writes that text for each table that `name` leaves:
    // with the policy as the only filter that is every one of the database, 75 ms in place of 15.
    let rows: Vec<(String, u64, f64)> = store
        .clickhouse()
        .query(&format!(
            "SELECT name, \
               toUInt64OrZero(extract(engine_full, 'min_free_disk_bytes_to_perform_insert = ([0-9]+)')), \
               toFloat64OrZero(extract(engine_full, 'min_free_disk_ratio_to_perform_insert = ([0-9.e+-]+)')) \
             FROM system.tables WHERE database = currentDatabase() AND name IN ({tables}) ORDER BY name"
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the engine refusal"))?;
    let of = |(table, bytes, ratio)| (table, EngineSetting { bytes, ratio });
    Ok(rows.into_iter().map(of).collect())
}

/// The free space under which the engine refuses inserts into `table`, on a disk of `total` bytes; 0: never.
pub(crate) async fn refusal(store: &Store, table: &str, total: u64) -> Result<u64, Error> {
    let refusals = refusals(store, &format!("'{table}'")).await?;
    Ok(refusals.first().map_or(0, |(_, has)| has.under(total)))
}

/// Writes `want` into `table`, with `ALTER TABLE … MODIFY SETTING`: per table on ClickHouse 26.8.
async fn refuse(store: &Store, table: &str, want: EngineSetting) -> Result<(), Error> {
    store
        .clickhouse()
        .query(&format!(
            "ALTER TABLE `{table}` MODIFY SETTING min_free_disk_bytes_to_perform_insert = {}, \
             min_free_disk_ratio_to_perform_insert = {}",
            want.bytes, want.ratio
        ))
        .execute()
        .await
        .map_err(ch_error("write the engine refusal"))
}

/// Writes the engine refusal of `min` into each record table that does not hold it (`is_kept_by`), so a new `"auto"`
/// value reaches the engine without a `migrate` run. While the free space is under it nothing is written: a refusal that
/// comes on then stops the removal too that would make room (`take_refusal_off`). The store is the admin user. maintain
/// calls it at its tick (docs/spec/flow.md#disk). Returns the tables it changed.
pub async fn apply_engine_setting(store: &Store, min: DiskFreeMin) -> Result<Vec<String>, Error> {
    let want = EngineSetting::of(min, &partitions(store).await?);
    let volume = volume(store).await?;
    let mut changed = Vec::new();
    if volume.free < want.under(volume.total) {
        return Ok(changed);
    }
    for (table, has) in refusals(store, RECORD).await? {
        if !want.is_kept_by(&has, min) {
            refuse(store, &table, want).await?;
            changed.push(table);
        }
    }
    Ok(changed)
}

/// Takes the engine refusal off every record table when the free space is under it: a removal of whole months writes some
/// rows before it frees anything, and waits for collect, which holds the epoch that the engine refused.
/// `apply_engine_setting` puts it on again once there is room.
pub(crate) async fn take_refusal_off(store: &Store) -> Result<(), Error> {
    let volume = volume(store).await?;
    let refusals = refusals(store, RECORD).await?;
    if refusals
        .iter()
        .any(|(_, has)| volume.free < has.under(volume.total))
    {
        for (table, _) in refusals
            .iter()
            .filter(|(_, has)| *has != EngineSetting::OFF)
        {
            refuse(store, table, EngineSetting::OFF).await?;
        }
        tracing::warn!(
            free = volume.free,
            "the disk is under disk_free_min: the engine refusal is off until there is room again"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;

    fn wanted(bytes: u64) -> EngineSetting {
        let month = PartitionSize {
            table: "events".to_owned(),
            partition: "202612".to_owned(),
            parts: 1,
            rows: 1,
            bytes,
            record: true,
        };
        EngineSetting::of(DiskFreeMin::Auto, &[month])
    }

    // Property (docs/spec/flow.md#disk): while the largest month grows from 1 to 100 GB by 5 MB a tick, and a merge
    // takes 40 MB of it at every tenth, the refusal of `"auto"` is written 59 times in 20,000 ticks, and at each tick it
    // is from 1.2 × the partition, and from 10 GB, to 1/8 above that: under the collection guard, 4/3. When the partition
    // goes, the refusal follows it down to 10 GB, once. A size and a percent are written as they are, each once. Source of
    // truth: 10 GB, then the steps of 1/16 from there to 120 GB, counted by hand: 14 of 0.5 GiB up to 16 GiB, 16 up to
    // 32 GiB, 16 up to 64 GiB, and 12 of 4 GiB up to 112 GiB (120.3 GB).
    #[test]
    fn auto_is_written_in_steps() {
        let auto = DiskFreeMin::Auto;
        let mut has = EngineSetting {
            bytes: 0,
            ratio: 0.0,
        };
        let (mut bytes, mut writes, mut ticks) = (GB, 0, 0);
        while bytes < 100 * GB {
            ticks += 1;
            bytes += if ticks % 10 == 0 {
                5_000_000
            } else {
                9_000_000
            };
            if ticks % 10 == 0 {
                bytes -= 40_000_000;
            }
            let want = wanted(bytes);
            if !want.is_kept_by(&has, auto) {
                (has, writes) = (want, writes + 1);
                assert!(want.is_kept_by(&has, auto), "{want:?}");
            }
            let least = (bytes * 6 / 5).max(10 * GB);
            assert!(has.bytes >= least, "{bytes}: {has:?}");
            assert!(has.bytes <= least + least / 8, "{bytes}: {has:?}");
        }
        assert!(ticks > 20_000, "{ticks}");
        assert_eq!(writes, 1 + 14 + 16 + 16 + 12);

        let small = wanted(GB);
        assert_eq!(small.bytes, 10 * GB);
        assert!(!small.is_kept_by(&has, auto));

        let (size, percent) = (DiskFreeMin::Bytes(33 * GB + 1), DiskFreeMin::Percent(15));
        for min in [size, percent] {
            let want = EngineSetting::of(min, &[]);
            assert!(want.is_kept_by(&want, min), "{want:?}");
            assert!(!want.is_kept_by(&has, min), "{want:?}");
        }
        assert_eq!(EngineSetting::of(size, &[]).bytes, 33 * GB + 1);
        assert_eq!(EngineSetting::of(percent, &[]).ratio, 0.15);
        for bytes in [0, 1, 15, 16, 17, u64::MAX] {
            assert!(step_up(bytes) >= bytes, "{bytes}");
        }
    }
}
