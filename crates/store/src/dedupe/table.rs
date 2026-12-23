//! The table of the dedupe map: the ids and their entries, at most 64 B per id at any count
//! (docs/spec/collect.md#dedupe-map). A hash table of `(EventId, Entry)` rounds its slots up to a power of two: up to
//! twice the slots of the ids, 130 B per id at the worst count. Here the entries are dense, 56 B each, in chunks of a
//! fixed size, and an open-addressing index of `u32` positions has a slot count of any size, between 1/0.8 and 1/0.55
//! slots per id: at most 7.3 B per id. A chunk never moves, so the entries never have a second copy; a new index is
//! built after the old one is freed, so the index never has one either.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;

use bigbrotr_core::EventId;

use super::Entry;

/// Entries per chunk: 3.7 MB, the most memory that no id uses.
const CHUNK: usize = 1 << 16;
/// The fewest slots of the index.
const MIN_SLOTS: usize = 64;

/// The index grows above 0.8 ids per slot, and shrinks below 0.55; a rebuild gives 0.65. Linear probing at 0.8 finds a
/// stored id in 3 probes on average. Between the two bounds a rebuild comes only after at least 15% of the ids
/// changed, so its cost per insert or remove is constant.
fn over(len: usize, slots: usize) -> bool {
    len * 5 > slots * 4
}

fn under(len: usize, slots: usize) -> bool {
    slots > MIN_SLOTS && len * 20 < slots * 11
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

impl Default for Table {
    fn default() -> Table {
        Table {
            chunks: Vec::new(),
            len: 0,
            slots: vec![0; MIN_SLOTS],
            hasher: RandomState::new(),
        }
    }
}

impl Table {
    pub(super) fn get(&self, id: &EventId) -> Option<&Entry> {
        let slot = self.find(id).ok()?;
        Some(&self.at(self.position(slot)).1)
    }

    pub(super) fn get_mut(&mut self, id: &EventId) -> Option<&mut Entry> {
        let slot = self.find(id).ok()?;
        let pos = self.position(slot);
        Some(&mut self.at_mut(pos).1)
    }

    /// The entry of `id`, with `new` inserted when there is none. `None` only when the table holds 2^32 − 1 ids
    /// (240 GB, beyond any collector share): the id does not enter.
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

    /// Room for `extra` more ids with no growth on the way: the start load knows its count.
    pub(super) fn reserve(&mut self, extra: usize) {
        let len = self.len + extra;
        if over(len, self.slots.len()) {
            self.rebuild(slots_for(len));
        }
    }

    pub(super) fn remove(&mut self, id: &EventId) {
        if let Ok(slot) = self.find(id) {
            self.remove_slot(slot);
        }
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &(EventId, Entry)> {
        self.chunks.iter().flatten()
    }

    /// Keeps the entries for which `keep` is true. A removed entry takes the place of the last one, so the same
    /// position is read again.
    pub(super) fn retain(&mut self, mut keep: impl FnMut(&Entry) -> bool) {
        let mut pos = 0;
        while pos < self.len {
            if keep(&self.at(pos).1) {
                pos += 1;
            } else {
                let slot = self.slot_of(pos);
                self.remove_slot(slot);
            }
        }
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

    /// The slot that holds `pos`: on the probe of its id.
    fn slot_of(&self, pos: usize) -> usize {
        let value = value(pos);
        let mut slot = self.home(&self.at(pos).0);
        while self.slots[slot] != value {
            slot = (slot + 1) % self.slots.len();
        }
        slot
    }

    /// Removes the entry of `slot`. The entries after it on the run of full slots shift back into the hole when the
    /// hole is on their probe, so no probe ends early and no slot is a tombstone. The last entry moves into the freed
    /// position, so the entries stay dense.
    fn remove_slot(&mut self, slot: usize) {
        let pos = self.position(slot);
        let n = self.slots.len();
        let mut hole = slot;
        let mut next = slot;
        loop {
            next = (next + 1) % n;
            if self.slots[next] == 0 {
                break;
            }
            let home = self.home(&self.at(self.position(next)).0);
            if (next + n - home) % n >= (next + n - hole) % n {
                self.slots[hole] = self.slots[next];
                hole = next;
            }
        }
        self.slots[hole] = 0;
        let last = self.len - 1;
        if pos != last {
            let moved = self.slot_of(last);
            self.slots[moved] = value(pos);
        }
        let entry = self.chunks.last_mut().and_then(Vec::pop);
        if self.chunks.last().is_some_and(Vec::is_empty) {
            self.chunks.pop();
        }
        self.len = last;
        if let Some(entry) = entry
            && pos != last
        {
            *self.at_mut(pos) = entry;
        }
        if under(self.len, self.slots.len()) {
            self.rebuild(slots_for(self.len));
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

    use super::{CHUNK, Entry, MIN_SLOTS, Table, over, under};

    fn id(k: u32) -> EventId {
        let mut b = [0; 32];
        b[..4].copy_from_slice(&k.to_le_bytes());
        EventId(b)
    }

    fn entry(k: u32) -> Entry {
        Entry {
            created_at: u64::from(k),
            sig8: None,
            until_s: k,
            kind: 1,
            skipped: false,
        }
    }

    #[derive(Clone, Debug)]
    enum Op {
        Insert(u32),
        Remove(u32),
        /// Keeps the entries whose `until_s` is not a multiple of the value.
        Retain(u32),
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            6 => (0..3_000_u32).prop_map(Op::Insert),
            3 => (0..3_000_u32).prop_map(Op::Remove),
            1 => (2..6_u32).prop_map(Op::Retain),
        ]
    }

    /// The entries are dense in full chunks and the index is between its two loads.
    fn bounds(t: &Table) {
        assert_eq!(t.chunks.len(), t.len.div_ceil(CHUNK));
        assert!(!over(t.len, t.slots.len()));
        assert!(!under(t.len, t.slots.len()));
    }

    /// Every id of the model is found with its entry, and each entry has one slot: with as many entries as the model
    /// has ids, no slot is left for another id.
    fn same(t: &Table, model: &HashMap<u32, Entry>) {
        assert_eq!(t.len, model.len());
        for (k, entry) in model {
            assert_eq!(t.get(&id(*k)), Some(entry));
        }
        assert_eq!(t.slots.iter().filter(|&&s| s != 0).count(), t.len);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        // Property: the table answers as a map at every step: inserts, removes and retains that grow the index past
        // its first size and shrink it back, with probes that wrap around its end. Source of truth: std's HashMap
        // under the same operations.
        #[test]
        fn table_answers_as_a_map(ops in prop::collection::vec(op(), 1..4_000)) {
            let mut t = Table::default();
            let mut model = HashMap::new();
            for o in ops {
                match o {
                    Op::Insert(k) => {
                        let got = *t.get_or_insert(id(k), entry(k)).unwrap();
                        assert_eq!(got, *model.entry(k).or_insert(entry(k)));
                    }
                    Op::Remove(k) => {
                        t.remove(&id(k));
                        model.remove(&k);
                        assert_eq!(t.get(&id(k)), None);
                    }
                    Op::Retain(m) => {
                        t.retain(|e| e.until_s % m != 0);
                        model.retain(|_, e| e.until_s % m != 0);
                        same(&t, &model);
                    }
                }
                bounds(&t);
            }
            same(&t, &model);
            for k in 0..3_000 {
                assert_eq!(t.get(&id(k)), model.get(&k));
            }
        }
    }

    // Property: entries move only by their position; a change made through `get_mut` stays with its id after the
    // entries around it are removed and the index is built again. Source of truth: the values written here.
    #[test]
    fn an_entry_keeps_its_value_across_moves_and_rebuilds() {
        let mut t = Table::default();
        for k in 0..(2 * u32::try_from(CHUNK).unwrap()) {
            t.get_or_insert(id(k), entry(k)).unwrap();
        }
        for k in (0..(2 * u32::try_from(CHUNK).unwrap())).step_by(2) {
            t.get_mut(&id(k)).unwrap().kind = 7;
        }
        let before = t.slots.len();
        t.retain(|e| e.kind == 7);
        assert!(t.slots.len() < before);
        assert_eq!(t.chunks.len(), 1);
        for k in 0..(2 * u32::try_from(CHUNK).unwrap()) {
            let want = (k % 2 == 0).then_some(Entry {
                kind: 7,
                ..entry(k)
            });
            assert_eq!(t.get(&id(k)).copied(), want);
        }
    }

    // Property: the start load sizes the index once for its count, and the ids of that count enter with no rebuild;
    // an empty table has the fewest slots. Source of truth: the slot counts of the load bounds.
    #[test]
    fn reserve_sizes_the_index_once() {
        let mut t = Table::default();
        assert_eq!(t.slots.len(), MIN_SLOTS);
        t.reserve(100_000);
        let slots = t.slots.len();
        for k in 0..100_000 {
            t.get_or_insert(id(k), entry(k)).unwrap();
        }
        assert_eq!(t.slots.len(), slots);
        assert!(!over(t.len, slots) && !under(t.len, slots));
    }
}
