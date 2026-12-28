//! Byte permits (docs/spec/flow.md#permits): every byte between a socket and a confirmed epoch holds a permit from a
//! pool, and a dropped permit gives its bytes back. Three pools: live (reserved, history never takes from it), history
//! (its level is the credit, between 0 and its cap) and the shared message pool for live frames above the socket
//! reserve. No I/O and no async runtime: a waiting caller registers a `std::task::Waker`. A pool built with the
//! handle of `metrics::register` keeps `bb_permits_bytes{pool}` equal to its bytes in use
//! (docs/spec/flow.md#metrics).

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

use crate::metrics::{BytesGauge, PermitMetrics, PoolLabel};

/// The pool a permit comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PoolKind {
    Live,
    History,
    Message,
}

/// The three pools of one process. Clones share the same pools.
#[derive(Clone, Debug)]
pub struct Pool {
    state: Arc<Mutex<State>>,
}

#[derive(Debug)]
struct State {
    live: Room,
    history: Room,
    message: Room,
    /// The level of the history pool, at most `history.size`. 0 after every start; only the governor raises it.
    credit: u64,
}

#[derive(Debug)]
struct Room {
    size: u64,
    /// Changed only by `set_used`, which sets `gauge` with it.
    used: u64,
    /// `bb_permits_bytes` of this pool. Set under the lock of the pool, so a scrape reads a count that the pool
    /// held, and no second counter can drift from `used`.
    gauge: BytesGauge,
    /// `bb_permits_capacity_bytes` of this pool: `size`.
    capacity: BytesGauge,
    /// The tasks that wait for bytes of this pool. All are woken when bytes come back: each polls again and takes
    /// what fits, so no waiter depends on the order of the others.
    waiters: Vec<Waker>,
}

impl Room {
    fn new(kind: PoolKind, size: u64, metrics: &PermitMetrics) -> Self {
        let label = PoolLabel { pool: kind };
        let capacity = metrics.permits_capacity_bytes.get_or_create(&label).clone();
        capacity.set(size);
        let gauge = metrics.permits_bytes.get_or_create(&label).clone();
        gauge.set(0);
        Self {
            size,
            used: 0,
            gauge,
            capacity,
            waiters: Vec::new(),
        }
    }

    fn set_used(&mut self, used: u64) {
        self.used = used;
        self.gauge.set(used);
    }

    fn resize(&mut self, size: u64) {
        self.size = size;
        self.capacity.set(size);
    }
}

impl State {
    fn room(&mut self, kind: PoolKind) -> &mut Room {
        match kind {
            PoolKind::Live => &mut self.live,
            PoolKind::History => &mut self.history,
            PoolKind::Message => &mut self.message,
        }
    }

    /// The most bytes in use after a take: the credit for history, the size for the others.
    fn limit(&self, kind: PoolKind) -> u64 {
        match kind {
            PoolKind::Live => self.live.size,
            PoolKind::History => self.credit,
            PoolKind::Message => self.message.size,
        }
    }

    fn try_add(&mut self, kind: PoolKind, bytes: u64) -> bool {
        let limit = self.limit(kind);
        let room = self.room(kind);
        match room.used.checked_add(bytes) {
            Some(used) if used <= limit => {
                room.set_used(used);
                true
            }
            _ => false,
        }
    }

    /// Returns the bytes and hands back the waiters to wake once the lock is released.
    fn give_back(&mut self, kind: PoolKind, bytes: u64) -> Vec<Waker> {
        let room = self.room(kind);
        // A permit gives back at most what it took, so `used` never goes below zero.
        room.set_used(room.used.saturating_sub(bytes));
        if bytes == 0 {
            return Vec::new();
        }
        std::mem::take(&mut room.waiters)
    }
}

fn wake(waiters: Vec<Waker>) {
    for waker in waiters {
        waker.wake();
    }
}

impl Pool {
    /// The three pools, in bytes, with gauges that no registry serves. The history credit starts at 0
    /// (docs/spec/flow.md#permits).
    pub fn new(live: u64, history_cap: u64, message: u64) -> Self {
        Self::with_metrics(live, history_cap, message, &PermitMetrics::default())
    }

    /// As `new`, with the gauges of `metrics`: the capacity of each pool (for history: its cap), and the bytes of each
    /// pool at each change of its count.
    pub fn with_metrics(
        live: u64,
        history_cap: u64,
        message: u64,
        metrics: &PermitMetrics,
    ) -> Self {
        let state = State {
            live: Room::new(PoolKind::Live, live, metrics),
            history: Room::new(PoolKind::History, history_cap, metrics),
            message: Room::new(PoolKind::Message, message, metrics),
            credit: 0,
        };
        Self {
            state: Arc::new(Mutex::new(state)),
        }
    }

    /// From now on the live pool has `live` bytes and the history pool the cap `history_cap`; the credit stays, at most at
    /// the cap. A permit that is out stays: under a smaller size a pool gives nothing until its bytes in use fit. Each
    /// waiter of the two polls again, as its bytes may fit now, or never.
    pub fn resize(&self, live: u64, history_cap: u64) {
        let mut state = self.lock();
        if (state.live.size, state.history.size) == (live, history_cap) {
            return;
        }
        state.live.resize(live);
        state.history.resize(history_cap);
        state.credit = state.credit.min(history_cap);
        let mut waiters = std::mem::take(&mut state.live.waiters);
        waiters.append(&mut state.history.waiters);
        drop(state);
        wake(waiters);
    }

    // No code path panics while it holds the lock, so a poisoned lock still holds consistent numbers.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A permit for `bytes` from `kind`, or `None` when the pool (for history: the credit) has no room now.
    pub fn try_take(&self, kind: PoolKind, bytes: u64) -> Option<Permit> {
        self.lock().try_add(kind, bytes).then(|| Permit {
            pool: self.clone(),
            kind,
            bytes,
        })
    }

    /// A permit for `bytes` from the room of the history pool, whatever its credit: for what a walk still asks once the
    /// credit stopped it, a small page and its spot check (docs/spec/collect.md#check-permit). The cap of the pool holds
    /// for it, so the credit moves no byte of the memory. `None` when the pool has no room now: no one waits for such a
    /// permit.
    pub fn try_take_past_credit(&self, bytes: u64) -> Option<Permit> {
        let kind = PoolKind::History;
        let mut state = self.lock();
        let room = state.room(kind);
        let used = room.used.checked_add(bytes).filter(|u| *u <= room.size)?;
        room.set_used(used);
        Some(Permit {
            pool: self.clone(),
            kind,
            bytes,
        })
    }

    /// As `try_take`, but a caller without room registers its waker and is woken when bytes come back or the
    /// credit changes. `Ready(None)`: the request is larger than the whole pool (for history: its cap) and never fits.
    pub fn poll_take(
        &self,
        kind: PoolKind,
        bytes: u64,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Permit>> {
        let mut state = self.lock();
        if bytes > state.room(kind).size {
            return Poll::Ready(None);
        }
        if state.try_add(kind, bytes) {
            return Poll::Ready(Some(Permit {
                pool: self.clone(),
                kind,
                bytes,
            }));
        }
        let waiters = &mut state.room(kind).waiters;
        if !waiters.iter().any(|w| w.will_wake(cx.waker())) {
            waiters.push(cx.waker().clone());
        }
        Poll::Pending
    }

    /// The bytes held by the permits of `kind`.
    pub fn in_use(&self, kind: PoolKind) -> u64 {
        self.lock().room(kind).used
    }

    /// The size of `kind`; for history, its cap.
    pub fn size(&self, kind: PoolKind) -> u64 {
        self.lock().room(kind).size
    }

    /// The handle of the governor on the history credit.
    pub fn credit(&self) -> Credit {
        Credit { pool: self.clone() }
    }
}

/// Bytes taken from one pool. Dropping it gives them back and wakes the waiters of that pool.
#[derive(Debug)]
#[must_use = "a dropped permit gives its bytes back at once"]
pub struct Permit {
    pool: Pool,
    kind: PoolKind,
    bytes: u64,
}

impl Permit {
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub fn kind(&self) -> PoolKind {
        self.kind
    }

    /// After admission: keep only `bytes` (the kept row) and give the rest back. A larger value changes nothing.
    pub fn shrink_to(&mut self, bytes: u64) {
        if bytes >= self.bytes {
            return;
        }
        let extra = self.bytes - bytes;
        self.bytes = bytes;
        let waiters = self.pool.lock().give_back(self.kind, extra);
        wake(waiters);
    }

    /// Moves `bytes` of this permit into a new permit of the same pool; the pool counts no byte more or less, so the
    /// move never fails for want of room or credit. A history request holds its worst case, and each message of the
    /// answer moves its received size out of it, so a spot check answer is read at credit 0 from that reservation
    /// (docs/spec/flow.md#permits, item 3). `None` leaves the permit as it was: `bytes` is more than it holds, and the
    /// caller takes a new permit of the whole size.
    pub fn split(&mut self, bytes: u64) -> Option<Permit> {
        self.bytes = self.bytes.checked_sub(bytes)?;
        Some(Permit {
            pool: self.pool.clone(),
            kind: self.kind,
            bytes,
        })
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let waiters = self.pool.lock().give_back(self.kind, self.bytes);
        wake(waiters);
    }
}

/// The level of the history pool. The governor sets it every 10 s (docs/spec/flow.md#governor).
#[derive(Clone, Debug)]
pub struct Credit {
    pool: Pool,
}

impl Credit {
    /// Sets the credit, clamped to the history cap, and returns the value set. A credit below the bytes in flight
    /// blocks new history takes; it never revokes a permit. A change wakes the waiting history takes: a
    /// rise so that they take, a drop so that a waiter that ends at credit 0 sees it without a give-back of bytes.
    pub fn set(&self, bytes: u64) -> u64 {
        let mut state = self.pool.lock();
        let credit = bytes.min(state.history.size);
        let changed = credit != state.credit;
        state.credit = credit;
        let waiters = if changed {
            std::mem::take(&mut state.history.waiters)
        } else {
            Vec::new()
        };
        drop(state);
        wake(waiters);
        credit
    }

    pub fn get(&self) -> u64 {
        self.pool.lock().credit
    }

    /// The most that the credit can be: the history cap.
    pub fn cap(&self) -> u64 {
        self.pool.size(PoolKind::History)
    }
}
