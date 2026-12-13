//! The disk thresholds of `disk_free_min` (docs/spec/flow.md#disk): the engine refusal, the collection guard, the
//! history guard and the alert floor, and the guard that holds at a free space. The governor reads the volume and
//! computes the guards at each tick.

use bigbrotr_core::doc;

use crate::pg::rows::governor::Guard as Disk;
use crate::{Error, Store, ch_error};

/// The key `disk_free_min` of `[resources]` as a size or a percent of the volume (docs/spec/config.md#resources). The
/// configuration accepts a percent from 10 to 50; `"auto"` is v0.3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskFreeMin {
    Bytes(u64),
    Percent(u8),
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
    /// × 5/3: below it history stops and the relays above the sole-source value close.
    pub history: u64,
    /// × 2: below it `DiskLow` fires (v0.3).
    pub alert: u64,
    /// 1/15 of `disk_free_min`: a guard is left only this far above it, so it does not flip at each merge.
    pub resume: u64,
}

impl Guards {
    /// The thresholds of `min` on `volume`: a percent is of the total of the volume, so `"15%"` gives 15%, 20%, 25%
    /// and 30% and resumes 1 point above a guard.
    pub fn from(min: DiskFreeMin, volume: Volume) -> Guards {
        let m = match min {
            DiskFreeMin::Bytes(b) => b,
            DiskFreeMin::Percent(p) => scale(volume.total, u64::from(p), 100),
        };
        Guards {
            refuse: m,
            collection: scale(m, 4, 3),
            history: scale(m, 5, 3),
            alert: scale(m, 2, 1),
            resume: m / 15,
        }
    }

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

    /// The `disk` object of `bigbrotr.status/1` on `volume`. The days to the history guard need the 7-day growth
    /// (v0.3): null until then.
    pub fn status(&self, volume: Volume) -> doc::Disk {
        doc::Disk {
            used_bytes: volume.total.saturating_sub(volume.free),
            free_bytes: volume.free,
            refuse_bytes: self.refuse,
            collection_stop_bytes: self.collection,
            history_stop_bytes: self.history,
            days_to_history_stop: None,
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
