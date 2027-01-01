//! What the callers of one class share in a process that answers many of them: for a minute the windows of the history, and until
//! the next night what is read of the counts. Nothing else is given a second time.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bigbrotr_store::coverage::CoverageAt;
use tokio::time::Instant;

use crate::counted::Night;

/// The most bytes of the windows (start value): about 9,000 relays.
const WINDOWS: usize = 4 << 20;
/// How long the windows are given again (start value).
const MINUTE: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(crate) struct Shared {
    windows: tokio::sync::Mutex<Option<Windows>>,
    /// The newest state of the counts, and what was read of it.
    pub(crate) night: Mutex<Option<Arc<Night>>>,
}

struct Windows {
    /// The state of the record before the read.
    state: u64,
    since: Instant,
    /// `None`: they are more than `WINDOWS`.
    at: Option<Arc<CoverageAt>>,
}

impl Shared {
    /// The windows of the whole history while the record is in `state`, from `read`, which gets the most bytes that they may
    /// take. Whoever comes while they are read waits for them; a read that fails is kept for nobody. `None`: they take more.
    pub(crate) async fn windows<E>(
        &self,
        state: u64,
        read: impl AsyncFnOnce(usize) -> Result<Option<CoverageAt>, E>,
    ) -> Result<Option<Arc<CoverageAt>>, E> {
        let mut held = self.windows.lock().await;
        let good = held.as_ref();
        if let Some(good) = good.filter(|of| of.state == state && of.since.elapsed() < MINUTE) {
            return Ok(good.at.clone());
        }
        let since = Instant::now();
        let at = read(WINDOWS).await?.map(Arc::new);
        *held = Some(Windows {
            state,
            since,
            at: at.clone(),
        });
        Ok(at)
    }
}

#[cfg(test)]
mod tests;
