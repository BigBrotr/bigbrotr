//! The verify pool (docs/spec/collect.md#role, docs/spec/flow.md#path, step 4): the checks of every copy (`admit`:
//! the parse, the id, the signature) run here, at most `threads` at a time, never on the tasks of the actors. An actor
//! sends one copy and waits for its verdict before it reads on, so each socket part has at most one copy in the pool,
//! and the pool takes the copies first in, first out: a relay that floods takes one thread per part at most, and a
//! copy waits behind at most one copy of each other part. That wait lies between the receive time of a live copy and
//! collect's channel, so it is bounded by the parts over the threads, times one check: 4,000 parts on 4 threads at
//! 90 µs a signature is 90 ms, well inside the 1 s by which W stays behind (docs/spec/collect.md, W).
//!
//! The pool counts the time its threads worked (`worked`): collect reads it at its tick, over that time of every
//! thread, as the busy share of the verify pool (docs/spec/flow.md#status, the bottleneck rule, step 2: `admission`).
//! A thread works from the moment it takes its first copy until it finds none waiting, the take of each copy and the
//! send of each verdict included, so a pool fed without pause is busy all the time. It is the real time of the
//! threads, not a time of the actor's clock: a check takes CPU, and a paused test clock does not move while it runs.
//!
//! The threads are tasks of tokio's blocking pool: a thread takes copies while some wait and leaves when none does, so
//! an idle pool holds no thread. tokio holds a paused test clock while a blocking task runs, so a test clock never
//! jumps while an actor waits for a verdict.

use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::oneshot;

/// One check, which sends its result to its caller.
type Job = Box<dyn FnOnce() + Send>;

/// The verify pool of the process. A clone is the same pool.
#[derive(Clone)]
pub struct Verify {
    inner: Arc<Inner>,
}

struct Inner {
    threads: usize,
    queue: Mutex<Queue>,
    /// Nanoseconds that the threads worked, since the start of the pool (`Thread::work`).
    worked_ns: AtomicU64,
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    /// The threads that take copies now: one more starts while fewer than `threads` do and a copy waits.
    running: usize,
}

impl Inner {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        // Nothing runs under the lock that can panic: a job runs after it.
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Verify {
    /// A pool of at most `threads` checks at once.
    pub fn new(threads: NonZeroUsize) -> Self {
        Self {
            inner: Arc::new(Inner {
                threads: threads.get(),
                queue: Mutex::new(Queue::default()),
                worked_ns: AtomicU64::new(0),
            }),
        }
    }

    /// The pool of the role: 1 thread per core that the process may use (its CPU quota in a container), 1 when that
    /// is not known (docs/spec/collect.md#role).
    pub fn per_core() -> Self {
        Self::new(std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN))
    }

    /// The most checks at once.
    pub fn threads(&self) -> usize {
        self.inner.threads
    }

    /// The time that the threads worked since the start of the pool, all threads added up, each check counted when
    /// its result is sent. Its growth over a span, divided by the span times `threads`, is the busy share of the pool.
    pub fn worked(&self) -> Duration {
        Duration::from_nanos(self.inner.worked_ns.load(Ordering::Relaxed))
    }

    /// No check waits or runs, for the tests: a test on a paused clock that holds the clock while the actor works
    /// waits for the pool too, as a check takes real time.
    #[cfg(feature = "testkit")]
    pub fn idle(&self) -> bool {
        let queue = self.inner.queue();
        queue.jobs.is_empty() && queue.running == 0
    }

    /// `check` on a thread of the pool, in its turn, and its result: an actor runs `core::verify::admit` of each copy
    /// here, the copy moved in and back out with its verdict. Dropped before its result, the check still runs in its
    /// turn and its result drops there, so the permit of a copy returns to its pool then. A panic of `check` comes
    /// back as a panic of the caller, as if it ran there; a release build aborts first.
    pub async fn run<T: Send + 'static>(&self, check: impl FnOnce() -> T + Send + 'static) -> T {
        let (verdict, answer) = oneshot::channel();
        let job: Job = Box::new(move || {
            // A caller that stopped waiting drops the result here.
            let _ = verdict.send(catch_unwind(AssertUnwindSafe(check)));
        });
        let spawn = {
            let mut queue = self.inner.queue();
            queue.jobs.push_back(job);
            let spawn = queue.running < self.inner.threads;
            queue.running += usize::from(spawn);
            spawn
        };
        if spawn {
            let thread = Thread {
                inner: Arc::clone(&self.inner),
                counted: true,
            };
            // Not kept: the thread ends when no copy waits.
            drop(tokio::task::spawn_blocking(move || thread.work()));
        }
        match answer.await {
            Ok(Ok(out)) => out,
            Ok(Err(panic)) => resume_unwind(panic),
            // A job drops unrun only with the queue, and this pool keeps the queue: never.
            Err(closed) => resume_unwind(Box::new(closed)),
        }
    }
}

/// One thread of the pool, counted in `Queue::running` until it finds no copy waiting. A thread that tokio drops
/// before it ran (the runtime shuts down) gives its place back, so the next copy starts a thread again.
struct Thread {
    inner: Arc<Inner>,
    counted: bool,
}

impl Thread {
    /// Takes the copies that wait, one after the other, and leaves when none does. It never waits for a copy, so
    /// each turn of the loop is work, the take of the copy and the send of its result too, and counts in `worked`
    /// when it ends: a thread fed without pause worked all its time.
    fn work(mut self) {
        let mut since = Instant::now();
        loop {
            let job = {
                let mut queue = self.inner.queue();
                let Some(job) = queue.jobs.pop_front() else {
                    // Under the lock of the push: a copy pushed after this starts a thread of its own.
                    queue.running -= 1;
                    self.counted = false;
                    return;
                };
                job
            };
            job();
            let now = Instant::now();
            let ns = u64::try_from(now.duration_since(since).as_nanos()).unwrap_or(u64::MAX);
            self.inner.worked_ns.fetch_add(ns, Ordering::Relaxed);
            since = now;
        }
    }
}

impl Drop for Thread {
    fn drop(&mut self) {
        if self.counted {
            self.inner.queue().running -= 1;
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::Barrier;
    use std::sync::atomic::AtomicUsize;

    use futures_util::FutureExt;

    use super::*;

    /// Property: a pool of `n` threads runs `n` checks at once when that many wait, and never more; a check dropped
    /// before its verdict still runs in its turn. Source of truth: the count of checks inside at each instant, kept
    /// by the checks themselves; each round of 3 passes only when 3 are inside at once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn at_most_threads_at_once() {
        let pool = Verify::new(NonZeroUsize::new(3).unwrap());
        let (inside, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let round = Arc::new(Barrier::new(3));
        let (done, finished) = std::sync::mpsc::channel();
        for _ in 0..12 {
            let (inside, most, round, done) = (
                Arc::clone(&inside),
                Arc::clone(&most),
                Arc::clone(&round),
                done.clone(),
            );
            let check = pool.run(move || {
                most.fetch_max(inside.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                round.wait();
                inside.fetch_sub(1, Ordering::SeqCst);
                done.send(()).unwrap();
            });
            // Polled once, so the check waits in the pool, then dropped before its verdict.
            let _ = check.now_or_never();
        }
        tokio::task::spawn_blocking(move || {
            for _ in 0..12 {
                finished.recv().unwrap();
            }
        })
        .await
        .unwrap();
        assert_eq!(most.load(Ordering::SeqCst), 3);
    }
}
