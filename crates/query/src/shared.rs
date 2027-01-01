//! What the callers of one class share in a process that answers many of them: the count of the relays while it is read, which
//! reads the whole registry, for a minute the windows of the history, and until the next night what
//! is read of the counts. Nothing else is given a second time.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use bigbrotr_core::doc::RelayCountsDoc;
use bigbrotr_store::coverage::CoverageAt;
use tokio::sync::OnceCell;
use tokio::time::Instant;

use crate::counted::Night;

/// The most bytes of the windows (start value): about 9,000 relays.
const WINDOWS: usize = 4 << 20;
/// How long the windows are given again (start value).
const MINUTE: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(crate) struct Shared {
    pub(crate) relay_counts: Running<RelayCountsDoc>,
    windows: tokio::sync::Mutex<Option<Windows>>,
    /// The newest state of the counts, and what was read of it.
    pub(crate) night: Mutex<Option<Arc<Night>>>,
}

/// The answers that are being read, by question. A place is there while somebody waits for it.
pub(crate) struct Running<T>(Mutex<HashMap<String, Weak<OnceCell<T>>>>);

impl<T> Default for Running<T> {
    fn default() -> Running<T> {
        Running(Mutex::default())
    }
}

struct Windows {
    /// The state of the record before the read.
    state: u64,
    since: Instant,
    /// `None`: they are more than `WINDOWS`.
    at: Option<Arc<CoverageAt>>,
}

impl<T> Running<T> {
    /// The place of the answer to `question`: the one that somebody reads now, or a new one.
    pub(crate) fn place(&self, question: &str) -> Arc<OnceCell<T>> {
        let mut places = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let running = places.get(question).and_then(Weak::upgrade);
        if let Some(place) = running.filter(|place| !place.initialized()) {
            return place;
        }
        places.retain(|_, place| place.strong_count() > 0);
        let place = Arc::new(OnceCell::new());
        places.insert(question.to_owned(), Arc::downgrade(&place));
        place
    }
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
