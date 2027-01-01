//! Byte permits: every byte between a socket and a confirmed epoch holds a permit from a pool, and a dropped permit gives
//! its bytes back. So a slow writer slows what is read, with no other rule. Live and history have a pool each, and another
//! one each for the rows of old months, which wait for minutes: no one takes from the pool of the other. The message pool is
//! for live frames above the socket reserve. While history waits its pool gives nothing, and what it gave stays out. No I/O
//! and no async runtime: a waiting caller registers a `std::task::Waker`. A pool built with the handle of
//! `metrics::register` keeps `bb_permits_bytes{pool}` equal to its bytes in use.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

use crate::metrics::{BytesGauge, PermitMetrics, PoolLabel};

/// The pool a permit comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PoolKind {
    Live,
    History,
    /// The rows of old months that live brought.
    OldLive,
    /// Those that history brought.
    OldHistory,
    Message,
}

/// The pools of one process. Clones share them.
#[derive(Clone, Debug)]
pub struct Pool {
    state: Arc<Mutex<State>>,
}

#[derive(Debug)]
struct State {
    live: Room,
    history: Room,
    old_live: Room,
    old_history: Room,
    message: Room,
    /// Whether the history pool gives permits. Not before the governor has looked once.
    history_goes: bool,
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
            PoolKind::OldLive => &mut self.old_live,
            PoolKind::OldHistory => &mut self.old_history,
            PoolKind::Message => &mut self.message,
        }
    }

    fn try_add(&mut self, kind: PoolKind, bytes: u64) -> bool {
        if kind == PoolKind::History && !self.history_goes {
            return false;
        }
        let room = self.room(kind);
        match room.used.checked_add(bytes) {
            Some(used) if used <= room.size => {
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
    /// The pools, in bytes, with gauges that no registry serves. Those of old months have no room before `resize`, and history
    /// waits (`let_history`).
    pub fn new(live: u64, history: u64, message: u64) -> Self {
        Self::with_metrics(live, history, message, &PermitMetrics::default())
    }

    /// As `new`, with the gauges of `metrics`: the capacity of each pool, and its bytes at each change of its count.
    pub fn with_metrics(live: u64, history: u64, message: u64, metrics: &PermitMetrics) -> Self {
        let state = State {
            live: Room::new(PoolKind::Live, live, metrics),
            history: Room::new(PoolKind::History, history, metrics),
            old_live: Room::new(PoolKind::OldLive, 0, metrics),
            old_history: Room::new(PoolKind::OldHistory, 0, metrics),
            message: Room::new(PoolKind::Message, message, metrics),
            history_goes: false,
        };
        Self {
            state: Arc::new(Mutex::new(state)),
        }
    }

    /// From now on the live pool has `live` bytes, the history pool `history`, and each of the two of old months `old`. A
    /// permit that is out stays: under a smaller size a pool gives nothing until its bytes in use fit. Each waiter polls again,
    /// as its bytes may fit now, or never.
    pub fn resize(&self, live: u64, history: u64, old: u64) {
        let mut state = self.lock();
        let mut waiters = Vec::new();
        for (kind, size) in [
            (PoolKind::Live, live),
            (PoolKind::History, history),
            (PoolKind::OldLive, old),
            (PoolKind::OldHistory, old),
        ] {
            let room = state.room(kind);
            if room.size != size {
                room.resize(size);
                waiters.append(&mut room.waiters);
            }
        }
        drop(state);
        wake(waiters);
    }

    /// Whether the history pool gives permits from now on. Its waiters poll again at each change: to take, or to see that
    /// history waits.
    pub fn let_history(&self, goes: bool) {
        let mut state = self.lock();
        if state.history_goes == goes {
            return;
        }
        state.history_goes = goes;
        let waiters = std::mem::take(&mut state.history.waiters);
        drop(state);
        wake(waiters);
    }

    pub fn history_goes(&self) -> bool {
        self.lock().history_goes
    }

    // No code path panics while it holds the lock, so a poisoned lock still holds consistent numbers.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A permit for `bytes` from `kind`; `None`: it has no room now, or history waits.
    pub fn try_take(&self, kind: PoolKind, bytes: u64) -> Option<Permit> {
        self.lock().try_add(kind, bytes).then(|| Permit {
            pool: self.clone(),
            kind,
            bytes,
        })
    }

    /// A permit of no bytes, for one who takes more as it goes (`Permit::grow`).
    pub fn empty(&self, kind: PoolKind) -> Permit {
        Permit {
            pool: self.clone(),
            kind,
            bytes: 0,
        }
    }

    /// As `try_take`, but a caller without room registers its waker and is woken when bytes come back.
    pub fn poll_take(
        &self,
        kind: PoolKind,
        bytes: u64,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Permit, NoPermit>> {
        let mut state = self.lock();
        if bytes > state.room(kind).size {
            return Poll::Ready(Err(NoPermit::TooLarge));
        }
        if state.try_add(kind, bytes) {
            return Poll::Ready(Ok(Permit {
                pool: self.clone(),
                kind,
                bytes,
            }));
        }
        if kind == PoolKind::History && !state.history_goes {
            return Poll::Ready(Err(NoPermit::HistoryWaits));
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

    pub fn size(&self, kind: PoolKind) -> u64 {
        self.lock().room(kind).size
    }
}

/// Why no wait gives a permit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoPermit {
    /// More than the whole pool.
    TooLarge,
    /// `Pool::let_history`.
    HistoryWaits,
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

    /// Takes `bytes` more; `false`: they do not fit, and the permit stays as it was.
    pub fn grow(&mut self, bytes: u64) -> bool {
        let fits = self.pool.lock().try_add(self.kind, bytes);
        if fits {
            self.bytes += bytes;
        }
        fits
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
    /// move never fails for want of room. A history request holds its worst case, and each message of the answer moves its
    /// received size out of it, so an answer in flight is read to its end also when history waits. `None` leaves the permit as
    /// it was: `bytes` is more than it holds, and the caller takes a new permit of the whole size.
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
