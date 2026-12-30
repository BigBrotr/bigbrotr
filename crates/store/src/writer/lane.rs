//! The two lanes of the writer of collect (docs/spec/flow.md#lanes): live and history each have an open epoch, a chain,
//! a PostgreSQL session and epoch numbers of their own, so none waits for the other. What they share is here: the
//! bodies that a lane has not acknowledged, as a sighting never goes out before its body.

use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bigbrotr_core::EventId;
use bigbrotr_core::permit::PoolKind;
use tokio::sync::watch;

use super::Stream;

/// The live lane has 1/8 of the memory of the two (start value): its epoch of 2 s holds a few thousand rows, and the
/// recoveries of a long gap go out in more epochs.
const LIVE_PART: u64 = 8;

/// What the rows that wait for a chain may take (start values, docs/spec/flow.md#epoch). A relay, a cold month and a gap of
/// live each bring any number of rows, so the bound is of the epoch and not of who brings them.
#[derive(Clone, Copy, Debug)]
pub struct Most {
    /// The bytes of `events` rows at which the epochs of the two lanes are full together (`Lane::part`).
    pub bytes: u64,
    /// The rows of one table at which they are. 1,000,000 sightings take 110 MB (computed: slots of 105 B, 7 in 8 full).
    pub rows: u64,
    /// The rows at which a cold month goes out also when its epoch has its cold parts, and those that may wait with
    /// neither a permit nor a place in the cold quota.
    pub cold: usize,
}

impl Default for Most {
    fn default() -> Most {
        Most {
            bytes: 128_000_000,
            rows: 1_000_000,
            cold: 65_536,
        }
    }
}

/// A lane of the writer of collect. The lane of a row is that of its session (`Stream::lane`). Only live has a cursor,
/// so one lane moves it, and the order of its moves holds (docs/spec/flow.md#move-order).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Lane {
    /// The live subscriptions and the recoveries of their gaps.
    Live,
    /// History: walks, NIP-77 sessions, body fetches, spot checks.
    Bulk,
}

impl Lane {
    pub const ALL: [Lane; 2] = [Lane::Live, Lane::Bulk];

    pub fn as_str(self) -> &'static str {
        match self {
            Lane::Live => "live",
            Lane::Bulk => "bulk",
        }
    }

    /// The length of an epoch (docs/spec/flow.md#epoch-length; start values). An epoch takes longer only when the chain
    /// before it does.
    pub const fn epoch(self) -> Duration {
        match self {
            Lane::Live => Duration::from_secs(2),
            Lane::Bulk => Duration::from_secs(10),
        }
    }

    /// The cold parts of an epoch: 2 a second in each lane (start value), so a longer epoch does not keep the old
    /// months waiting (docs/spec/flow.md#epoch, "Hot and cold months").
    pub(super) const fn cold_parts(self) -> usize {
        match self {
            Lane::Live => 4,
            Lane::Bulk => 20,
        }
    }

    /// The buffers of old months that an epoch takes before they are due, the longest waiting first, so that a history
    /// of few months waits for one epoch and not for 300 s (start value). None in the lane of live, whose old months
    /// get a row now and then.
    pub(super) const fn early_parts(self) -> usize {
        match self {
            Lane::Live => 0,
            Lane::Bulk => 4,
        }
    }

    /// The part of this lane of `total` bytes or rows that the two share.
    pub fn part(self, total: u64) -> u64 {
        let live = total / LIVE_PART;
        match self {
            Lane::Live => live,
            Lane::Bulk => total - live,
        }
    }

    /// The lane of a copy whose bytes are in a permit of `pool`.
    pub fn of_pool(pool: PoolKind) -> Lane {
        match pool {
            PoolKind::Live => Lane::Live,
            PoolKind::History | PoolKind::Message => Lane::Bulk,
        }
    }

    pub(super) fn other(self) -> Lane {
        match self {
            Lane::Live => Lane::Bulk,
            Lane::Bulk => Lane::Live,
        }
    }
}

/// One value for each lane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lanes<T> {
    pub live: T,
    pub bulk: T,
}

impl<T> Lanes<T> {
    pub fn each(mut of: impl FnMut(Lane) -> T) -> Lanes<T> {
        Lanes {
            live: of(Lane::Live),
            bulk: of(Lane::Bulk),
        }
    }

    /// Both, the live lane first.
    pub fn both(&self) -> [&T; 2] {
        [&self.live, &self.bulk]
    }

    pub fn of_mut(&mut self, lane: Lane) -> &mut T {
        match lane {
            Lane::Live => &mut self.live,
            Lane::Bulk => &mut self.bulk,
        }
    }

    pub fn of(&self, lane: Lane) -> &T {
        match lane {
            Lane::Live => &self.live,
            Lane::Bulk => &self.bulk,
        }
    }

    pub fn map<U>(self, mut f: impl FnMut(T) -> U) -> Lanes<U> {
        Lanes {
            live: f(self.live),
            bulk: f(self.bulk),
        }
    }
}

impl Stream {
    /// The lane of the rows of a session that moves this cursor.
    pub fn lane(self) -> Lane {
        match self {
            Stream::Live => Lane::Live,
            Stream::History => Lane::Bulk,
        }
    }
}

/// The bodies sent to a lane whose epoch is not acknowledged: in its queue, in its open epoch or a cold buffer, or in
/// the epoch in flight.
#[derive(Default)]
struct Sent {
    open: HashSet<u64>,
    flight: HashSet<u64>,
}

struct Shared {
    /// An id is held by 8 bytes of a hash under a key of this process, not by its own first bytes, which a relay can
    /// choose. Two ids with one hash make a sighting wait that need not.
    key: RandomState,
    sent: Lanes<Mutex<Sent>>,
    /// Changes at each acknowledgement of a lane.
    acks: Lanes<watch::Sender<()>>,
}

/// The bodies that each lane has not acknowledged, as the producer and both chains see them. A body enters before it is
/// sent (`Rows::send`) and leaves with the acknowledgement of its epoch, so a lane that receives a sighting later finds
/// the body here, or it is stored.
#[derive(Clone)]
pub(crate) struct Bodies(Arc<Shared>);

impl Bodies {
    pub(crate) fn new() -> Bodies {
        Bodies(Arc::new(Shared {
            key: RandomState::new(),
            sent: Lanes::default(),
            acks: Lanes::default(),
        }))
    }

    fn hash(&self, id: &[u8; 32]) -> u64 {
        self.0.key.hash_one(id)
    }

    fn sent(&self, lane: Lane) -> MutexGuard<'_, Sent> {
        // Each change is one insert or remove, so a set of a thread that panicked is whole.
        self.0
            .sent
            .of(lane)
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The body of `id` goes to `lane`.
    pub(crate) fn enter(&self, lane: Lane, id: &EventId) {
        let hash = self.hash(&id.0);
        self.sent(lane).open.insert(hash);
    }

    /// The epoch of `lane` with the bodies `ids` is sealed: they are in flight until `acknowledged`.
    pub(crate) fn sealed<'a>(&self, lane: Lane, ids: impl Iterator<Item = &'a [u8; 32]>) {
        let hashes: Vec<u64> = ids.map(|id| self.hash(id)).collect();
        // Not all under one lock: the producer and the other lane wait for it, 0.2 s for a full epoch of history.
        for part in hashes.chunks(4_096) {
            let mut sent = self.sent(lane);
            for &hash in part {
                sent.open.remove(&hash);
                sent.flight.insert(hash);
            }
        }
    }

    /// The epoch in flight of `lane` is acknowledged: its bodies are stored.
    pub(crate) fn acknowledged(&self, lane: Lane) {
        // A new set, so that the room of a large epoch goes back.
        self.sent(lane).flight = HashSet::new();
        self.0.acks.of(lane).send_replace(());
    }

    /// Whether a sighting of `id` in `lane` must wait: the other lane has the body and has not acknowledged it.
    pub(crate) fn elsewhere(&self, lane: Lane, id: &[u8; 32]) -> bool {
        let sent = self.sent(lane.other());
        let hash = self.hash(id);
        sent.open.contains(&hash) || sent.flight.contains(&hash)
    }

    /// Changes at each acknowledgement of the lane beside `lane`.
    pub(crate) fn acks_beside(&self, lane: Lane) -> watch::Receiver<()> {
        self.0.acks.of(lane.other()).subscribe()
    }
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::EventId;

    use super::{Bodies, Lane};

    // Property: a sighting waits from the send of its body to the acknowledgement of the epoch that holds it, only in
    // the lane beside, and an epoch of other bodies ends no wait. Source of truth: docs/spec/flow.md#lanes, by hand.
    #[test]
    fn body_is_elsewhere_until_its_epoch_is_acknowledged() {
        let bodies = Bodies::new();
        let (a, b) = (EventId([1; 32]), EventId([2; 32]));
        let waits = |id: &EventId| Lane::ALL.map(|l| bodies.elsewhere(l, &id.0));
        assert_eq!(waits(&a), [false, false]);
        bodies.enter(Lane::Bulk, &a);
        bodies.enter(Lane::Bulk, &b);
        assert_eq!((waits(&a), waits(&b)), ([true, false], [true, false]));
        // The epoch of `b` goes first: `a` waits in a cold buffer.
        bodies.sealed(Lane::Bulk, [b.0].iter());
        assert_eq!((waits(&a), waits(&b)), ([true, false], [true, false]));
        bodies.acknowledged(Lane::Bulk);
        assert_eq!((waits(&a), waits(&b)), ([true, false], [false, false]));
        bodies.sealed(Lane::Bulk, [a.0].iter());
        bodies.acknowledged(Lane::Live);
        assert_eq!(waits(&a), [true, false]);
        bodies.acknowledged(Lane::Bulk);
        assert_eq!(waits(&a), [false, false]);
    }
}
