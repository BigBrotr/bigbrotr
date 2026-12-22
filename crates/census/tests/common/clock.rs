//! The clock that a test gives the dialers of its census.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bigbrotr_net::addr::Clock;
use bigbrotr_store::testkit::Manual;

use crate::wait::LongWait;

/// The time of the rounds plus each wait of the table and of the checks, which ends at once.
#[derive(Clone)]
pub(crate) struct Virtual {
    rounds: Manual,
    start_ms: i64,
    waited_ms: Arc<AtomicU64>,
    longest: Duration,
}

impl Virtual {
    /// A clock that starts at the time of `rounds`, on which a wait longer than `longest` is a `LongWait`.
    pub(crate) fn new(rounds: &Manual, longest: Duration) -> Virtual {
        Virtual {
            rounds: rounds.clone(),
            start_ms: rounds.now(),
            waited_ms: Arc::default(),
            longest,
        }
    }

    /// The same time, with `longest` as its longest wait.
    #[allow(dead_code, reason = "not every binary has two dialers on one time")]
    pub(crate) fn with_longest(&self, longest: Duration) -> Virtual {
        Virtual {
            longest,
            ..self.clone()
        }
    }
}

impl Clock for Virtual {
    fn now(&self) -> Duration {
        let ms = u64::try_from(self.rounds.now() - self.start_ms).unwrap();
        Duration::from_millis(ms + self.waited_ms.load(Ordering::SeqCst))
    }

    fn unix_ms(&self) -> i64 {
        self.rounds.now() + i64::try_from(self.waited_ms.load(Ordering::SeqCst)).unwrap()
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
