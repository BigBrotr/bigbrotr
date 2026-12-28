//! The clock that a test gives the dialers of its census.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use bigbrotr_census::installation::Installation;
use bigbrotr_net::addr::Clock;
use bigbrotr_store::chain;
use bigbrotr_store::testkit::Manual;

/// The installation of the tests: its canary probe starts at the boundary, with no delay.
#[allow(dead_code, reason = "not every binary has a run")]
pub(crate) const STILL: Installation = Installation::new(22886);

/// Takes `clock` on to each check of the open round of a loop, until the loop waits for the end `end` of the round: its
/// checks have ended.
#[allow(dead_code, reason = "not every binary has a loop")]
pub(crate) async fn each_check(clock: &Manual, end: i64) {
    let mut asked = clock.deadline();
    loop {
        let ahead = |d: &Option<i64>| d.is_some_and(|d| clock.now() < d && d <= end);
        let at = asked.wait_for(ahead).await.unwrap().unwrap();
        if at == end {
            return;
        }
        clock.set(at);
    }
}

/// The census clock of a round with no loop: it goes on to each check at once.
#[allow(dead_code, reason = "not every binary has a round with no loop")]
pub(crate) struct Going<'a>(pub(crate) &'a Manual);

impl chain::Clock for Going<'_> {
    fn now_ms(&self) -> i64 {
        self.0.now()
    }

    fn until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        self.0.set(self.0.now().max(at_ms));
        Box::pin(std::future::ready(()))
    }
}

/// The time of the census clock plus each wait of the table and of the checks, which ends at once. So the waits of a
/// round (the opens of an address in a second, the gap between two starts on a host, the minute of the requests) pass
/// with no sleep, and the budgets and the pauses follow the census clock.
#[derive(Clone)]
pub(crate) struct Virtual {
    census: Manual,
    /// The time of `census` at the last look, and the milliseconds that it went on until then: a clock that is set back
    /// takes none away.
    seen: Arc<Mutex<(i64, u64)>>,
    waited_ms: Arc<AtomicU64>,
    longest: Duration,
}

impl Virtual {
    /// A clock that starts at the time of `census`.
    pub(crate) fn new(census: &Manual) -> Virtual {
        Virtual {
            census: census.clone(),
            seen: Arc::new(Mutex::new((census.now(), 0))),
            waited_ms: Arc::default(),
            longest: Duration::MAX,
        }
    }

    /// The same time for a dialer that waits for no more than the minute of the requests: a longer wait is a
    /// `LongWait`. The next longer one is the 5 min until a relay has a new connection, and no dial of the census waits for
    /// it (docs/spec/census.md#pace).
    #[allow(dead_code, reason = "not every binary has a run of rounds")]
    pub(crate) fn a_minute_at_most(&self) -> Virtual {
        Virtual {
            longest: Duration::from_secs(60),
            ..self.clone()
        }
    }
}

impl Virtual {
    /// Goes on by `wait`.
    #[allow(dead_code, reason = "not every binary measures a pace")]
    pub(crate) fn pass(&self, wait: Duration) {
        let ms = u64::try_from(wait.as_millis()).unwrap();
        self.waited_ms.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for Virtual {
    fn now(&self) -> Duration {
        let mut seen = self.seen.lock().unwrap();
        let now = self.census.now();
        *seen = (now, seen.1 + u64::try_from(now - seen.0).unwrap_or(0));
        Duration::from_millis(seen.1 + self.waited_ms.load(Ordering::SeqCst))
    }

    fn unix_ms(&self) -> i64 {
        self.census.now() + i64::try_from(self.waited_ms.load(Ordering::SeqCst)).unwrap()
    }

    fn sleep(&self, wait: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        if wait > self.longest {
            return Box::pin(LongWait::default());
        }
        let ms = u64::try_from(wait.as_millis()).unwrap().max(1);
        self.waited_ms.fetch_add(ms, Ordering::SeqCst);
        Box::pin(async {})
    }
}

/// A wait that is pending at its first poll, as a real one, and fails the test at its second: the wait went on. It
/// asks for that second poll itself, so a test whose dial waits fails at once, with no time limit.
#[derive(Default)]
pub(crate) struct LongWait {
    polled: bool,
}

impl Future for LongWait {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        assert!(!self.polled, "a dial waits for a new connection");
        self.polled = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}
