//! The table of one half of the dedupe map: the ids and their entries, about 64 B per id (docs/spec/collect.md#dedupe-map).
//! A hash table of `(EventId, Entry)` rounds its slots up to a power of two: up to twice the slots of the ids, 130 B per
//! id at the worst count. Here the entries are dense, 56 B each, in chunks of a fixed size, and an open-addressing index
//! of `u32` positions has a slot count of any size: 6.2 B per id of a full half. Nothing leaves a table: it goes whole.
//! The index has its size from the start, so an insert builds no new one; it grows only when a half passes its size, and
//! the old one is freed first.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;

use bigbrotr_core::EventId;

use super::Entry;

/// Entries per chunk: 3.7 MB, the most memory that no id uses.
const CHUNK: usize = 1 << 16;
/// The fewest slots of the index.
const MIN_SLOTS: usize = 64;

/// The index grows above 0.8 ids per slot; a new one has 0.65. Linear probing at 0.8 finds a stored id in 3 probes on
/// average.
fn over(len: usize, slots: usize) -> bool {
    len * 5 > slots * 4
}

fn slots_for(len: usize) -> usize {
    (len * 20).div_ceil(13).max(MIN_SLOTS)
}

pub(super) struct Table {
    chunks: Vec<Vec<(EventId, Entry)>>,
    len: usize,
    /// 0 for an empty slot, else the position of an entry plus 1.
    slots: Vec<u32>,
    /// A key per process: a relay that grinds ids into one run of slots cannot know where they fall.
    hasher: RandomState,
}

impl Table {
    /// An empty table with an index for `ids`.
    pub(super) fn sized(ids: usize) -> Table {
        Table {
            chunks: Vec::new(),
            len: 0,
            // The kernel gives the pages of the zeros as the ids come.
            slots: vec![0; slots_for(ids)],
            hasher: RandomState::new(),
        }
    }

    pub(super) fn get(&self, id: &EventId) -> Option<&Entry> {
        let slot = self.find(id).ok()?;
        Some(&self.at(self.position(slot)).1)
    }

    /// The entry of `id`, with `new` inserted when there is none. `None` only when the table holds 2^32 − 1 ids
    /// (275 GB, beyond any part of the collector share): the id does not enter.
    pub(super) fn get_or_insert(&mut self, id: EventId, new: Entry) -> Option<&mut Entry> {
        let pos = match self.find(&id) {
            Ok(slot) => self.position(slot),
            Err(mut slot) => {
                let value = u32::try_from(self.len + 1).ok()?;
                if over(self.len + 1, self.slots.len()) {
                    self.rebuild(slots_for(self.len + 1));
                    slot = self.empty_slot(&id);
                }
                match self.chunks.last_mut() {
                    Some(chunk) if chunk.len() < CHUNK => chunk.push((id, new)),
                    _ => {
                        let mut chunk = Vec::with_capacity(CHUNK);
                        chunk.push((id, new));
                        self.chunks.push(chunk);
                    }
                }
                self.slots[slot] = value;
                self.len += 1;
                self.len - 1
            }
        };
        Some(&mut self.at_mut(pos).1)
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    fn at(&self, pos: usize) -> &(EventId, Entry) {
        &self.chunks[pos / CHUNK][pos % CHUNK]
    }

    fn at_mut(&mut self, pos: usize) -> &mut (EventId, Entry) {
        &mut self.chunks[pos / CHUNK][pos % CHUNK]
    }

    fn position(&self, slot: usize) -> usize {
        // A u32 always fits a usize on the 64-bit targets of the build.
        usize::try_from(self.slots[slot]).unwrap_or(usize::MAX) - 1
    }

    /// The first slot that the probe of `id` reads.
    fn home(&self, id: &EventId) -> usize {
        let slots = u64::try_from(self.slots.len()).unwrap_or(u64::MAX);
        usize::try_from(self.hasher.hash_one(id) % slots).unwrap_or(0)
    }

    /// `Ok` with the slot of `id`, or `Err` with the empty slot that ends its probe. The index is never full, so a
    /// probe always ends.
    fn find(&self, id: &EventId) -> Result<usize, usize> {
        let mut slot = self.home(id);
        loop {
            if self.slots[slot] == 0 {
                return Err(slot);
            }
            if self.at(self.position(slot)).0 == *id {
                return Ok(slot);
            }
            slot = (slot + 1) % self.slots.len();
        }
    }

    /// A new index of `slots` slots. The old one is freed first, so the two never exist at once.
    fn rebuild(&mut self, slots: usize) {
        self.slots = Vec::new();
        self.slots = vec![0; slots];
        for pos in 0..self.len {
            let slot = self.empty_slot(&self.at(pos).0);
            self.slots[slot] = value(pos);
        }
    }

    /// The empty slot that ends the probe of an id that the index does not hold, with no key to compare.
    fn empty_slot(&self, id: &EventId) -> usize {
        let mut slot = self.home(id);
        while self.slots[slot] != 0 {
            slot = (slot + 1) % self.slots.len();
        }
        slot
    }
}

/// The slot value of a position. Only positions below the `len` of a table, which `get_or_insert` keeps below
/// 2^32 − 1, come here.
fn value(pos: usize) -> u32 {
    u32::try_from(pos + 1).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use bigbrotr_core::EventId;
    use proptest::prelude::*;

    use super::{CHUNK, Entry, MIN_SLOTS, Table, over, slots_for};

    fn id(k: u32) -> EventId {
        let mut b = [0; 32];
        b[..4].copy_from_slice(&k.to_le_bytes());
        EventId(b)
    }

    fn entry(k: u32) -> Entry {
        Entry {
            created_at: u64::from(k),
            sig8: None,
            kind: 1,
            skipped: false,
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        // Property: the table answers as a map after inserts that grow the index past its first size, with probes that
        // wrap around its end: every id is found with the entry it came with first, no other id is, the entries are
        // dense, and each has one slot. Source of truth: std's HashMap under the same inserts.
        #[test]
        fn table_answers_as_a_map(ids in prop::collection::vec(0..6_000_u32, 1..4_000)) {
            let mut t = Table::sized(0);
            let mut model = HashMap::new();
            for (n, k) in (0..).zip(ids) {
                let got = *t.get_or_insert(id(k), entry(n)).unwrap();
                assert_eq!(got, *model.entry(k).or_insert(entry(n)));
                assert!(!over(t.len, t.slots.len()));
            }
            assert_eq!(t.len(), model.len());
            assert_eq!(t.chunks.len(), t.len.div_ceil(CHUNK));
            assert_eq!(t.slots.iter().filter(|&&s| s != 0).count(), t.len);
            for k in 0..6_000 {
                assert_eq!(t.get(&id(k)), model.get(&k));
            }
        }
    }

    // Property: a table made for a count takes it with its first index; an empty one has the fewest slots. Source of
    // truth: the slot counts of the load bounds.
    #[test]
    fn the_index_has_its_size_from_the_start() {
        assert_eq!(Table::sized(0).slots.len(), MIN_SLOTS);
        let mut t = Table::sized(100_000);
        let slots = t.slots.len();
        assert_eq!(slots, slots_for(100_000));
        for k in 0..100_000 {
            t.get_or_insert(id(k), entry(k)).unwrap();
        }
        assert_eq!(t.slots.len(), slots);
        assert!(!over(t.len, slots));
    }
}
