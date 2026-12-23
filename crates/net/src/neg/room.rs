//! The room for the lists of the running reconciliations (docs/spec/flow.md#neg-lists): the need and the have ids that
//! each keeps until its last round and until collect has read them. One room per process, a share of the memory of
//! collect counted in ids; who waits for it gets it in the order of the waits, so a large take is not passed by small
//! ones for ever.

use std::sync::Arc;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// The bytes of one id: the id, and in the have list its `created_at`.
const ID_BYTES: u64 = 40;
/// The part of the rest of the collector share that the room takes (start value, docs/spec/flow.md#neg-lists).
const PART_OF_REST: u64 = 8;

/// Clones share the room.
#[derive(Clone, Debug)]
pub struct ListRoom {
    free: Arc<Semaphore>,
    ids: u32,
}

/// The room of some kept ids, given back when it drops. The default holds none.
#[derive(Debug, Default)]
#[must_use = "a dropped permit gives its room back at once"]
pub struct ListPermit(Option<OwnedSemaphorePermit>);

impl ListRoom {
    /// The room of a collect role whose pools and open windows have `rest` bytes (docs/spec/flow.md#permits, "How the
    /// collector share is split").
    pub fn of_rest(rest: u64) -> Self {
        Self::new(rest / PART_OF_REST)
    }

    /// A room of `bytes`, at least one id.
    pub fn new(bytes: u64) -> Self {
        let ids = u32::try_from(bytes / ID_BYTES).unwrap_or(u32::MAX).max(1);
        Self {
            free: Arc::new(Semaphore::new(count(ids))),
            ids,
        }
    }

    /// The ids that the whole room holds.
    pub fn ids(&self) -> usize {
        count(self.ids)
    }

    /// The ids of the permits out now, with what the first of the waits has got so far.
    pub fn in_use(&self) -> usize {
        self.ids() - self.free.available_permits()
    }

    /// Room for `ids` ids, at most the whole room, when it is free now and no one waits for it.
    pub(crate) fn try_take(&self, ids: usize) -> Option<ListPermit> {
        let free = Arc::clone(&self.free);
        let permit = free.try_acquire_many_owned(self.at_most(ids)).ok()?;
        Some(ListPermit(Some(permit)))
    }

    /// As `try_take`, waited for behind those that wait already.
    pub(crate) async fn take(self, ids: usize) -> ListPermit {
        let ids = self.at_most(ids);
        // An error would mean a closed semaphore, and nothing closes it.
        ListPermit(self.free.acquire_many_owned(ids).await.ok())
    }

    fn at_most(&self, ids: usize) -> u32 {
        u32::try_from(ids).unwrap_or(u32::MAX).min(self.ids)
    }
}

impl ListPermit {
    /// Moves the room of `ids` ids into a permit of its own; `ids` above what this one holds moves nothing.
    pub(crate) fn split(&mut self, ids: usize) -> ListPermit {
        ListPermit(self.0.as_mut().and_then(|p| p.split(ids)))
    }
}

fn count(ids: u32) -> usize {
    usize::try_from(ids).unwrap_or(usize::MAX)
}
