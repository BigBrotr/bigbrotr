#![allow(clippy::unwrap_used)]

//! The clock of the tests that count the opens of a paced table: tokio's paused clock, moved by the test from one turn
//! to the next.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use bigbrotr_net::addr::Clock;
use bigbrotr_store::chain;
use tokio::time::Instant as Tick;

/// The time of the table and of the writes: tokio's paused clock from `start`, at `base_ms` of the wall clock. Each
/// sleep of the table keeps its deadline in `waits` until it ends or drops, so the driver knows the next turn.
pub(crate) struct Turns {
    start: Tick,
    base_ms: i64,
    waits: Arc<Mutex<BTreeMap<Tick, usize>>>,
}

impl Turns {
    /// From now, `base_ms` of the wall clock.
    pub(crate) fn new(base_ms: i64) -> Turns {
        Turns {
            start: Tick::now(),
            base_ms,
            waits: Arc::default(),
        }
    }

    /// Moves the paused clock to `deadline`. tokio fires a timer at the end of the ms of its deadline: a deadline
    /// reached that has not fired yet takes one ms more.
    pub(crate) async fn reach(deadline: Tick) {
        let wait = deadline.saturating_duration_since(Tick::now());
        tokio::time::advance(wait.max(Duration::from_millis(1))).await;
    }

    pub(crate) fn ms(&self) -> i64 {
        self.base_ms + i64::try_from(self.start.elapsed().as_millis()).unwrap()
    }

    /// The wall time of a tokio instant of the run, in Unix ms.
    pub(crate) fn unix_ms(&self, at: Tick) -> i64 {
        self.base_ms + i64::try_from((at - self.start).as_millis()).unwrap()
    }

    /// The sleeps that run now and the earliest deadline among them.
    pub(crate) fn waiting(&self) -> (usize, Option<Tick>) {
        let waits = self.waits.lock().unwrap();
        (waits.values().sum(), waits.keys().next().copied())
    }
}

/// A sleep of the table, counted in `waits` while it runs.
struct Wait {
    sleep: Pin<Box<tokio::time::Sleep>>,
    deadline: Tick,
    waits: Arc<Mutex<BTreeMap<Tick, usize>>>,
}

impl Future for Wait {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        self.sleep.as_mut().poll(cx)
    }
}

impl Drop for Wait {
    fn drop(&mut self) {
        let mut waits = self.waits.lock().unwrap();
        if let Some(n) = waits.get_mut(&self.deadline) {
            *n -= 1;
            if *n == 0 {
                waits.remove(&self.deadline);
            }
        }
    }
}

impl Clock for Turns {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn unix_ms(&self) -> i64 {
        self.ms()
    }

    fn sleep(&self, wait: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let deadline = Tick::now() + wait;
        *self.waits.lock().unwrap().entry(deadline).or_default() += 1;
        Box::pin(Wait {
            sleep: Box::pin(tokio::time::sleep_until(deadline)),
            deadline,
            waits: Arc::clone(&self.waits),
        })
    }
}

impl chain::Clock for Turns {
    fn now_ms(&self) -> i64 {
        self.ms()
    }

    fn until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let after = Duration::from_millis(u64::try_from(at_ms - self.base_ms).unwrap_or(0));
        Box::pin(tokio::time::sleep_until(self.start + after))
    }
}
