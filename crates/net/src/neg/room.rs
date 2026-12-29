//! The room for the lists of the running reconciliations (docs/spec/flow.md#neg-lists): the need and the have ids that
//! each keeps until its last round and until collect has read them. One room per process, a share of the memory of
//! collect counted in ids; who waits for it gets it in the order of the waits, so a large take is not passed by small
//! ones for ever.

use std::sync::Arc;

use tokio::sync::{Mutex, watch};

/// The bytes of one id: the id, and in the have list its `created_at`.
const ID_BYTES: u64 = 40;
/// The part of the rest of the collector share that the room takes (start value, docs/spec/flow.md#neg-lists).
const PART_OF_REST: u64 = 8;

/// Clones share the room.
#[derive(Clone, Debug)]
pub struct ListRoom {
    count: watch::Sender<Count>,
    /// Held by the first of the waits: the others stand behind it, in their order.
    turn: Arc<Mutex<()>>,
}

#[derive(Clone, Copy, Debug)]
struct Count {
    /// The ids of the whole room.
    size: usize,
    /// The ids of the permits out: above `size` after the room got smaller, until they come back.
    used: usize,
}

/// The room of some kept ids, given back when it drops. The default holds none.
#[derive(Debug, Default)]
#[must_use = "a dropped permit gives its room back at once"]
pub struct ListPermit(Option<(usize, watch::Sender<Count>)>);

impl ListRoom {
    /// The room of a collect role whose pools and open windows have `rest` bytes (docs/spec/flow.md#permits, "How the
    /// collector share is split").
    pub fn of_rest(rest: u64) -> Self {
        Self::new(rest / PART_OF_REST)
    }

    /// A room of `bytes`, at least one id.
    pub fn new(bytes: u64) -> Self {
        Self {
            count: watch::Sender::new(Count {
                size: ids_of(bytes),
                used: 0,
            }),
            turn: Arc::default(),
        }
    }

    /// From now on the room is that of `rest` (`of_rest`). The permits that are out stay: a smaller room gives nothing
    /// until they fit in it.
    pub fn resize(&self, rest: u64) {
        let size = ids_of(rest / PART_OF_REST);
        self.count.send_modify(|count| count.size = size);
    }

    /// The ids that the whole room holds.
    pub fn ids(&self) -> usize {
        self.count.borrow().size
    }

    /// The ids of the permits out now.
    pub fn in_use(&self) -> usize {
        self.count.borrow().used
    }

    /// The bytes of the permits out above the size of now.
    pub fn above(&self) -> u64 {
        let count = *self.count.borrow();
        let ids = count.used.saturating_sub(count.size);
        u64::try_from(ids)
            .unwrap_or(u64::MAX)
            .saturating_mul(ID_BYTES)
    }

    /// Room for `ids` ids, at most the whole room, when it is free now and no one waits for it.
    pub(crate) fn try_take(&self, ids: usize) -> Option<ListPermit> {
        let _first = self.turn.try_lock().ok()?;
        self.free(ids)
    }

    /// As `try_take`, waited for behind those that wait already.
    pub(crate) async fn take(self, ids: usize) -> ListPermit {
        let _first = self.turn.lock().await;
        let mut changed = self.count.subscribe();
        loop {
            if let Some(permit) = self.free(ids) {
                return permit;
            }
            // An error would mean that no room is left to change, and this one is.
            let _ = changed.changed().await;
        }
    }

    /// Room for `ids` ids, at most the whole room of now, when it is free now.
    fn free(&self, ids: usize) -> Option<ListPermit> {
        let mut taken = None;
        self.count.send_if_modified(|count| {
            let ids = ids.min(count.size);
            if count.used + ids <= count.size {
                count.used += ids;
                taken = Some(ids);
            }
            // A take frees nothing for the one that waits.
            false
        });
        taken.map(|ids| ListPermit(Some((ids, self.count.clone()))))
    }
}

impl ListPermit {
    /// The ids that it has room for: fewer than the wait asked when the room got smaller meanwhile.
    pub(crate) fn ids(&self) -> usize {
        self.0.as_ref().map_or(0, |(ids, _)| *ids)
    }

    /// Moves the room of `ids` ids into a permit of its own; `ids` above what this one holds moves nothing.
    pub(crate) fn split(&mut self, ids: usize) -> ListPermit {
        ListPermit(self.0.as_mut().and_then(|(held, count)| {
            *held = held.checked_sub(ids)?;
            Some((ids, count.clone()))
        }))
    }
}

impl Drop for ListPermit {
    fn drop(&mut self) {
        if let Some((ids, count)) = self.0.take() {
            count.send_modify(|count| count.used -= ids);
        }
    }
}

fn ids_of(bytes: u64) -> usize {
    usize::try_from(bytes / ID_BYTES)
        .unwrap_or(usize::MAX)
        .max(1)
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
