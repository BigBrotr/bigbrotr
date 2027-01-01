//! What may run at this free disk, and beside this live: one rule for every act that can wait.

use crate::disk::{self, DiskFreeMin};
use crate::governor::{self, Bulk};
use crate::upkeep::Waits;
use crate::{Error, Store};

/// What an act does to the disk of the record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Writes {
    /// It takes whole partitions away: the way out of a full disk.
    Frees,
    /// It only reads: a day or a month that is saved.
    Nothing,
    /// So many bytes, few beside a month: the mark on deleted rows, the numbers of a day.
    Little(u64),
    /// A table or a month again, which needs so many bytes free until the old one is gone.
    Much(u64),
}

/// What an act looks at before it starts.
#[derive(Clone, Copy, Debug)]
pub struct Machine {
    pub free: u64,
    /// The free space at which live stops, and with the step back to it: what takes little stays above it.
    pub collection: u64,
    /// The same of history: what writes a month again stays above it.
    pub history: u64,
    pub is_live_late: bool,
    /// The merges of the engine do not keep up.
    pub is_engine_behind: bool,
}

impl Machine {
    pub async fn read(store: &Store, min: DiskFreeMin) -> Result<Machine, Error> {
        let told = governor::go_ahead(store, min).await;
        let volume = disk::volume(store).await?;
        let guards = disk::thresholds(min.value(volume, &disk::partitions(store).await?));
        Ok(Machine {
            free: volume.free,
            collection: guards.collection.saturating_add(guards.resume),
            history: guards.history.saturating_add(guards.resume),
            is_live_late: governor::gives_way(store).await,
            is_engine_behind: told == Bulk::Pause,
        })
    }

    /// What an act that does `writes` waits for; `None`: it may start.
    pub fn holds(&self, writes: Writes) -> Option<Waits> {
        let (above, bytes) = match writes {
            Writes::Frees => return None,
            Writes::Nothing => (0, 0),
            Writes::Little(bytes) => (self.collection, bytes),
            Writes::Much(bytes) => (self.history, bytes),
        };
        // The disk first: live in time again would not start it.
        match above.saturating_add(bytes).saturating_sub(self.free) {
            0 if self.is_live_late => Some(Waits::Live),
            0 if self.is_engine_behind => Some(Waits::Engine),
            0 => None,
            missing => Some(Waits::Room(missing)),
        }
    }
}

#[cfg(test)]
mod tests;
