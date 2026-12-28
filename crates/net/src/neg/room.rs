//! The room for the lists of the running reconciliations (docs/spec/flow.md#neg-lists): the need and the have ids that
//! each keeps until its last round and until collect has read them. One room per process, a share of the memory of
//! collect counted in ids; who waits for it gets it in the order of the waits, so a large take is not passed by small
//! ones for ever.

use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};

/// The bytes of one id: the id, and in the have list its `created_at`.
const ID_BYTES: u64 = 40;
/// The part of the rest of the collector share that the room takes (start value, docs/spec/flow.md#neg-lists).
const PART_OF_REST: u64 = 8;

/// Clones share the room.
#[derive(Clone, Debug)]
pub struct ListRoom {
    free: Arc<Semaphore>,
    /// The ids of the whole room.
    size: watch::Sender<u32>,
    over: Over,
}

/// The ids that are out above the size of a room that got smaller: they leave it as they come back.
type Over = Arc<Mutex<u32>>;

/// The room of some kept ids, given back when it drops. The default holds none.
#[derive(Debug, Default)]
#[must_use = "a dropped permit gives its room back at once"]
pub struct ListPermit(Option<(OwnedSemaphorePermit, Over)>);

impl ListRoom {
    /// The room of a collect role whose pools and open windows have `rest` bytes (docs/spec/flow.md#permits, "How the
    /// collector share is split").
    pub fn of_rest(rest: u64) -> Self {
        Self::new(rest / PART_OF_REST)
    }

    /// A room of `bytes`, at least one id.
    pub fn new(bytes: u64) -> Self {
        let ids = ids_of(bytes);
        Self {
            free: Arc::new(Semaphore::new(count(ids))),
            size: watch::Sender::new(ids),
            over: Over::default(),
        }
    }

    /// From now on the room is that of `rest` (`of_rest`). The permits that are out stay: a smaller room gives nothing
    /// until they fit in it.
    pub fn resize(&self, rest: u64) {
        let ids = ids_of(rest / PART_OF_REST);
        let mut over = lock(&self.over);
        let before = self.size.send_replace(ids);
        if let Some(more) = ids.checked_sub(before) {
            let back = more.min(*over);
            *over -= back;
            self.free.add_permits(count(more - back));
        } else {
            let less = before - ids;
            let gone = self.free.forget_permits(count(less));
            *over += less - u32::try_from(gone).unwrap_or(less);
        }
    }

    /// The ids that the whole room holds.
    pub fn ids(&self) -> usize {
        count(*self.size.borrow())
    }

    /// The ids of the permits out now, with what the first of the waits has got so far.
    pub fn in_use(&self) -> usize {
        let over = lock(&self.over);
        self.ids() + count(*over) - self.free.available_permits()
    }

    /// Room for `ids` ids, at most the whole room, when it is free now and no one waits for it.
    pub(crate) fn try_take(&self, ids: usize) -> Option<ListPermit> {
        let free = Arc::clone(&self.free);
        let permit = free.try_acquire_many_owned(self.at_most(ids)).ok()?;
        Some(self.permit(permit))
    }

    /// As `try_take`, waited for behind those that wait already. A take that a smaller room can never hold asks again
    /// for all of that room.
    pub(crate) async fn take(self, ids: usize) -> ListPermit {
        let mut size = self.size.subscribe();
        loop {
            let most = self.at_most(ids);
            tokio::select! {
                biased;
                permit = Arc::clone(&self.free).acquire_many_owned(most) => {
                    // An error would mean a closed semaphore, and nothing closes it.
                    return permit.map_or_else(|_| ListPermit::default(), |p| self.permit(p));
                }
                Ok(_) = size.wait_for(|size| *size < most) => {}
            }
        }
    }

    fn permit(&self, permit: OwnedSemaphorePermit) -> ListPermit {
        ListPermit(Some((permit, Arc::clone(&self.over))))
    }

    fn at_most(&self, ids: usize) -> u32 {
        let size = *self.size.borrow();
        u32::try_from(ids).unwrap_or(u32::MAX).min(size)
    }
}

impl ListPermit {
    /// Moves the room of `ids` ids into a permit of its own; `ids` above what this one holds moves nothing.
    pub(crate) fn split(&mut self, ids: usize) -> ListPermit {
        ListPermit(self.0.as_mut().and_then(|(permit, over)| {
            let part = permit.split(ids)?;
            Some((part, Arc::clone(over)))
        }))
    }
}

impl Drop for ListPermit {
    fn drop(&mut self) {
        let Some((mut permit, over)) = self.0.take() else {
            return;
        };
        // Under the lock to its end, so no resize counts these ids a second time.
        let mut over = lock(&over);
        let held = u32::try_from(permit.num_permits()).unwrap_or(u32::MAX);
        let gone = held.min(*over);
        if let Some(gone) = permit.split(count(gone)) {
            gone.forget();
        }
        *over -= gone;
        drop(permit);
    }
}

fn lock(over: &Mutex<u32>) -> std::sync::MutexGuard<'_, u32> {
    over.lock().unwrap_or_else(PoisonError::into_inner)
}

fn ids_of(bytes: u64) -> u32 {
    u32::try_from(bytes / ID_BYTES).unwrap_or(u32::MAX).max(1)
}

fn count(ids: u32) -> usize {
    usize::try_from(ids).unwrap_or(usize::MAX)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::time::Duration;

    use super::*;

    /// A room of `ids` ids.
    fn room(ids: u64) -> ListRoom {
        ListRoom::new(ids * ID_BYTES)
    }

    fn resize(room: &ListRoom, ids: u64) {
        room.resize(ids * ID_BYTES * PART_OF_REST);
    }

    // Property: a room that gets smaller takes nothing from the permits that are out, and gives nothing until they fit in
    // it; what comes back above its size is gone; one that gets larger again gives the rest at once. Source of truth:
    // docs/spec/flow.md#neg-lists, the counts by hand.
    #[test]
    fn a_smaller_room_waits_for_its_permits() {
        let room = room(100);
        let (mut a, b) = (room.try_take(60).unwrap(), room.try_take(30).unwrap());
        resize(&room, 50);
        assert_eq!((room.ids(), room.in_use()), (50, 90));
        assert!(room.try_take(1).is_none());
        let part = a.split(50);
        drop(part);
        assert_eq!(room.in_use(), 40);
        assert!(room.try_take(11).is_none());
        let c = room.try_take(10).unwrap();
        resize(&room, 20);
        resize(&room, 80);
        assert_eq!((room.ids(), room.in_use()), (80, 50));
        let d = room.try_take(30).unwrap();
        assert!(room.try_take(1).is_none());
        drop((a, b, c, d));
        assert_eq!(room.in_use(), 0);
        drop(room.try_take(80).unwrap());
        resize(&room, 0);
        assert_eq!((room.ids(), room.in_use()), (1, 0));
    }

    // Property: a wait for more than a smaller room can ever hold gets all of that room, and stops nobody behind it.
    // Source of truth: docs/spec/flow.md#neg-lists, rule 4 (one session may have the whole room).
    #[tokio::test(start_paused = true)]
    async fn a_wait_above_the_smaller_room_ends() {
        let room = room(100);
        let held = room.try_take(40).unwrap();
        let all = tokio::spawn(room.clone().take(1_000));
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!all.is_finished());
        resize(&room, 50);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!all.is_finished());
        drop(held);
        let all = all.await.unwrap();
        assert_eq!(room.in_use(), 50);
        let behind = tokio::spawn(room.clone().take(10));
        drop(all);
        drop(behind.await.unwrap());
        assert_eq!(room.in_use(), 0);
    }
}
