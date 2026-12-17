//! The bandwidth budget of one process (docs/spec/flow.md#governor, "Bandwidth"): the bytes received for history and
//! audit, at most `bandwidth` a second. It fills at that rate, holds at most 1 s of it, and is empty at the start.
//! Every take waits in one queue, first in, first out, so small takes cannot keep a large one waiting for ever.
//!
//! The budget counts whole KiB: a tokio `Semaphore`, which is first in, first out also for `acquire_many`, holds one
//! permit per KiB, so a budget of any `bandwidth` fits its `u32` takes. A take rounds up; the refill and the budget
//! size round down, and the refill carries the fraction of a KiB to its next step; a return rounds down. So the KiB
//! given never pass `bandwidth` × the time since the start.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use tokio::sync::{Notify, Semaphore};

use crate::addr::Clock;

/// The unit of the budget.
pub const KIB: u64 = 1024;
const NANOS: u128 = 1_000_000_000;

/// The budget; a clone takes from the same budget. `None` of `Bandwidth::new` is `bandwidth = "0"`: no budget.
#[derive(Clone)]
pub struct Bandwidth {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Bandwidth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bandwidth")
            .field("rate", &self.inner.rate)
            .field("size_kib", &self.inner.size)
            .finish_non_exhaustive()
    }
}

struct Inner {
    /// One permit per KiB in the budget or handed to a waiter that has not all of its take yet.
    queue: Arc<Semaphore>,
    /// Bytes a second.
    rate: u64,
    /// The KiB that 1 s of `rate` holds, rounded down, at least 1.
    size: u32,
    clock: Arc<dyn Clock>,
    level: Mutex<Level>,
    /// Wakes the refill when a take comes to the queue or leaves it.
    wake: Arc<Notify>,
}

/// What the budget holds, kept beside the semaphore: a permit that the semaphore gave to the first waiter before it
/// has its whole take is still in the budget here, so the 1 s bound counts it.
struct Level {
    kib: u64,
    /// The clock time of the last refill step.
    last: Duration,
    /// Bytes × nanoseconds not yet a whole KiB.
    carry: u128,
    /// The takes that wait, first in first: an id and the KiB of each. The refill wakes when the first can be given,
    /// not at each KiB.
    waiting: VecDeque<(u64, u32)>,
    next_id: u64,
}

impl Bandwidth {
    /// A budget of `bytes_per_s`, empty now. `None` for 0: no budget. It starts its refill on the tokio runtime of the
    /// caller, which it needs; the refill ends after the last clone.
    pub fn new(bytes_per_s: u64, clock: Arc<dyn Clock>) -> Option<Self> {
        if bytes_per_s == 0 {
            return None;
        }
        let size = u32::try_from(bytes_per_s / KIB).unwrap_or(u32::MAX).max(1);
        let now = clock.now();
        let inner = Arc::new(Inner {
            queue: Arc::new(Semaphore::new(0)),
            rate: bytes_per_s,
            size,
            clock,
            level: Mutex::new(Level {
                kib: 0,
                last: now,
                carry: 0,
                waiting: VecDeque::new(),
                next_id: 0,
            }),
            wake: Arc::new(Notify::new()),
        });
        tokio::spawn(refill(Arc::downgrade(&inner), Arc::clone(&inner.wake)));
        Some(Self { inner })
    }

    /// The bytes of a full budget: 1 s of `bandwidth`, in whole KiB.
    pub fn size(&self) -> u64 {
        u64::from(self.inner.size) * KIB
    }

    /// Waits in the queue for `bytes`, rounded up to a whole KiB, at most the budget size: a first take of a request
    /// is at most 1 s of `bandwidth`, so that it can ever be given. A take of 0 bytes waits for nothing. Dropped
    /// while it waits, it leaves the queue and gives back what it holds.
    pub fn take(&self, bytes: u64) -> impl Future<Output = Take> + Send + 'static {
        let inner = Arc::clone(&self.inner);
        let kib = u32::try_from(bytes.div_ceil(KIB))
            .unwrap_or(u32::MAX)
            .min(inner.size);
        async move {
            if kib > 0 {
                // In the list of the refill before the semaphore queues it, with no wait between: the same order.
                let queued = Queued::new(&inner, kib);
                // The semaphore is never closed.
                if let Ok(permit) = Arc::clone(&inner.queue).acquire_many_owned(kib).await {
                    permit.forget();
                }
                inner.taken(kib);
                drop(queued);
            }
            Take {
                bytes: u64::from(kib) * KIB,
                of: inner,
            }
        }
    }
}

impl Inner {
    fn level(&self) -> std::sync::MutexGuard<'_, Level> {
        self.level.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `kib` left the budget for a take. A take that empties a full budget restarts its refill from now: the time
    /// in which the budget was full gave nothing.
    fn taken(&self, kib: u32) {
        let mut level = self.level();
        if level.kib >= u64::from(self.size) {
            level.last = self.clock.now();
            level.carry = 0;
        }
        level.kib = level.kib.saturating_sub(u64::from(kib));
        drop(level);
        self.wake.notify_one();
    }

    /// `kib` into the budget, up to its size; the rest is lost.
    fn put(&self, level: &mut Level, kib: u64) {
        let room = u64::from(self.size).saturating_sub(level.kib);
        let add = kib.min(room);
        level.kib += add;
        self.queue
            .add_permits(usize::try_from(add).unwrap_or(usize::MAX));
    }

    /// One refill step at the clock time now. `None`: the budget is full, and only a take starts the refill again;
    /// else the wait until the first take that waits can be given, or until the budget is full when none waits.
    fn refill(&self) -> Option<Duration> {
        let mut level = self.level();
        let now = self.clock.now();
        let elapsed = now.saturating_sub(level.last);
        level.last = now;
        let size = u64::from(self.size);
        if level.kib >= size {
            level.carry = 0;
            return None;
        }
        let unit = u128::from(KIB) * NANOS;
        level.carry = level
            .carry
            .saturating_add(u128::from(self.rate) * elapsed.as_nanos());
        let kib = level.carry / unit;
        level.carry -= kib * unit;
        self.put(&mut level, u64::try_from(kib).unwrap_or(u64::MAX));
        if level.kib >= size {
            level.carry = 0;
            return None;
        }
        // A first take that the semaphore has given but that has not left the list yet: the next KiB.
        let target = match level.waiting.front() {
            Some((_, kib)) => u64::from(*kib).max(level.kib + 1),
            None => size,
        };
        let left = u128::from(target - level.kib) * unit - level.carry;
        Some(Duration::from_nanos(
            u64::try_from(left.div_ceil(u128::from(self.rate))).unwrap_or(u64::MAX),
        ))
    }
}

/// The refill: a step when the first take that waits can be given, and when the queue changes; a wait for a take
/// while the budget is full.
async fn refill(inner: Weak<Inner>, wake: Arc<Notify>) {
    loop {
        let sleep = {
            let Some(inner) = inner.upgrade() else {
                return;
            };
            inner.refill().map(|w| inner.clock.sleep(w))
        };
        match sleep {
            Some(sleep) => {
                tokio::select! {
                    () = sleep => {}
                    () = wake.notified() => {}
                }
            }
            None => wake.notified().await,
        }
    }
}

/// A take in the list of the refill while it waits; the drop takes it out, also of a take dropped while it waits.
struct Queued {
    of: Arc<Inner>,
    id: u64,
}

impl Queued {
    fn new(of: &Arc<Inner>, kib: u32) -> Self {
        let mut level = of.level();
        let id = level.next_id;
        level.next_id += 1;
        level.waiting.push_back((id, kib));
        drop(level);
        of.wake.notify_one();
        Self {
            of: Arc::clone(of),
            id,
        }
    }
}

impl Drop for Queued {
    fn drop(&mut self) {
        let mut level = self.of.level();
        level.waiting.retain(|(id, _)| *id != self.id);
        drop(level);
        self.of.wake.notify_one();
    }
}

/// Bytes taken from the budget, to spend on reads (`spend`). What a drop finds in it goes back to the budget, in
/// whole KiB: a fraction of a KiB is lost.
pub struct Take {
    bytes: u64,
    of: Arc<Inner>,
}

impl std::fmt::Debug for Take {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Take").field("bytes", &self.bytes).finish()
    }
}

impl Take {
    /// The bytes not spent yet.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// `n` bytes were read: they leave the take.
    pub fn spend(&mut self, n: u64) {
        self.bytes = self.bytes.saturating_sub(n);
    }

    /// The bytes of `other` join this take.
    pub(crate) fn join(&mut self, mut other: Take) {
        self.bytes = self.bytes.saturating_add(std::mem::take(&mut other.bytes));
    }
}

impl Drop for Take {
    fn drop(&mut self) {
        let kib = self.bytes / KIB;
        if kib > 0 {
            let mut level = self.of.level();
            self.of.put(&mut level, kib);
        }
    }
}

#[cfg(test)]
mod tests {
    // Test code: clippy.toml allows these in #[test] functions only.
    #![allow(clippy::unwrap_used)]

    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use tokio::task::JoinHandle;

    use super::{Bandwidth, KIB, Take};
    use crate::addr::TokioClock;

    fn budget(rate: u64) -> Bandwidth {
        Bandwidth::new(rate, Arc::new(TokioClock::default())).unwrap()
    }

    /// A take on its own task, polled until it waits in the queue.
    async fn queued(b: &Bandwidth, bytes: u64) -> JoinHandle<Take> {
        let task = tokio::spawn(b.take(bytes));
        settle().await;
        task
    }

    /// Lets every task run without moving the paused clock.
    async fn settle() {
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
    }

    /// Property: `bandwidth = "0"` sets no budget. Source of truth: docs/spec/flow.md#governor, "Bandwidth".
    #[tokio::test]
    async fn zero_is_no_budget() {
        assert!(Bandwidth::new(0, Arc::new(TokioClock::default())).is_none());
    }

    /// Property: the budget is empty at the start and fills at the rate: 1 KiB at 10 KiB/s comes after 100 ms, not
    /// before. Source of truth: the rate, by hand.
    #[tokio::test(start_paused = true)]
    async fn starts_empty_and_fills_at_the_rate() {
        let b = budget(10 * KIB);
        let take = queued(&b, KIB).await;
        tokio::time::advance(Duration::from_millis(99)).await;
        settle().await;
        assert!(!take.is_finished(), "1 KiB came before 100 ms of 10 KiB/s");
        tokio::time::advance(Duration::from_millis(1)).await;
        settle().await;
        assert!(take.is_finished());
        assert_eq!(take.await.unwrap().bytes(), KIB);
    }

    /// Property: the budget holds at most 1 s of the rate, in whole KiB, and a first take is at most that: after 10 s
    /// idle a take of 10 budgets gets one budget at once, and then 1 KiB waits. Source of truth: the size, by hand
    /// (2,500 B/s holds 2 KiB).
    #[tokio::test(start_paused = true)]
    async fn holds_at_most_one_second() {
        let b = budget(2_500);
        assert_eq!(b.size(), 2 * KIB);
        tokio::time::advance(Duration::from_secs(10)).await;
        settle().await;
        let mut all = queued(&b, 10 * b.size()).await.await.unwrap();
        assert_eq!(all.bytes(), 2 * KIB);
        all.spend(all.bytes());
        let more = queued(&b, KIB).await;
        assert!(!more.is_finished(), "the budget held more than 1 s");
    }

    /// Property: takes are given first in, first out: a small take queued after a large one waits for it, so small
    /// takes never starve a large one. Source of truth: the order of the calls.
    #[tokio::test(start_paused = true)]
    async fn first_in_first_out() {
        let b = budget(10 * KIB);
        let large = queued(&b, 10 * KIB).await;
        let small = queued(&b, KIB).await;
        tokio::time::advance(Duration::from_millis(500)).await;
        settle().await;
        assert!(
            !large.is_finished() && !small.is_finished(),
            "the small take passed the large one"
        );
        tokio::time::advance(Duration::from_millis(500)).await;
        settle().await;
        assert!(large.is_finished() && !small.is_finished());
        tokio::time::advance(Duration::from_millis(100)).await;
        settle().await;
        assert!(small.is_finished());
    }

    /// Property: the KiB given never pass the rate times the time, with a rate that is no whole KiB: takes of 1 KiB
    /// spent at once for 100 s of 1,500 B/s get 146 KiB, the floor of 150,000 B. Source of truth: the rate, by hand.
    #[tokio::test(start_paused = true)]
    async fn given_never_passes_rate_times_time() {
        let b = budget(1_500);
        let given = Arc::new(AtomicU64::new(0));
        let count = Arc::clone(&given);
        let taker = b.clone();
        let task = tokio::spawn(async move {
            loop {
                let mut t = taker.take(KIB).await;
                count.fetch_add(t.bytes(), Ordering::SeqCst);
                t.spend(t.bytes());
            }
        });
        tokio::time::sleep(Duration::from_secs(100)).await;
        settle().await;
        task.abort();
        assert_eq!(given.load(Ordering::SeqCst), 146 * KIB);
    }

    /// Property: what a take did not spend goes back in whole KiB, the fraction lost, and never above the size.
    /// Source of truth: the rounding of the spec, by hand.
    #[tokio::test(start_paused = true)]
    async fn returns_round_down() {
        let b = budget(4 * KIB);
        tokio::time::advance(Duration::from_secs(1)).await;
        settle().await;
        let mut t = queued(&b, 3 * KIB).await.await.unwrap();
        t.spend(1_500);
        drop(t);
        // 1 KiB left in the budget and 1 KiB of the 1,572 B back: 2 KiB at once, not 3.
        let two = queued(&b, 2 * KIB).await;
        assert!(two.is_finished());
        let one = queued(&b, KIB).await;
        assert!(!one.is_finished(), "a fraction of a KiB came back");
    }
}
