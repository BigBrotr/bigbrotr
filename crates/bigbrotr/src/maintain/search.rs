//! The text index of the search (docs/spec/config.md#search): each tick takes the engine to `[search] enabled` with
//! statements that take no time, and the job `text_index` builds the index of the partitions that hold data.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bigbrotr_core::doc::{SearchSurface, TextIndex as Doc};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::governor::{self, Bulk};
use bigbrotr_store::ops::text_index::TextIndex;
use bigbrotr_store::{Error, Store};

/// The time after which a run of the job ends at the next partition, so the other heavy jobs that are due go between two
/// partitions of a long build (start value).
const TURN: Duration = Duration::from_secs(60);

/// How a run of the job ended.
pub(super) enum Built {
    /// Every partition has the index.
    Whole,
    /// Partitions are left.
    Part,
    /// The governor gives no go-ahead for the next partition.
    Held,
}

/// The last partition built and the share of the rows built, 0 to 100. A restart forgets it: the build then starts at
/// the first partition and passes over a part that has the index in about a second (docs/spec/config.md#search).
#[derive(Debug, Default)]
struct Walk {
    done: Option<String>,
    progress: u8,
}

#[derive(Clone, Debug)]
pub(super) struct Search {
    /// `[search] enabled`.
    enabled: bool,
    walk: Arc<Mutex<Walk>>,
}

impl Search {
    pub(super) fn new(enabled: bool) -> Search {
        Search {
            enabled,
            walk: Arc::default(),
        }
    }

    fn walk(&self) -> MutexGuard<'_, Walk> {
        self.walk.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the engine to the key, but for the build, and reads `maintain.text_index` of `bigbrotr.status/1`.
    pub(super) async fn follow(&self, store: &Store) -> Result<Option<Doc>, Error> {
        let index = TextIndex::of(store).await?;
        let reading = if self.enabled {
            index.on().await?
        } else {
            index.off().await?
        };
        let mut walk = self.walk();
        let progress = match reading.state() {
            SearchSurface::Building => walk.progress,
            state => {
                *walk = Walk::default();
                if state == SearchSurface::Disabled {
                    return Ok(None);
                }
                100
            }
        };
        Ok(Some(Doc {
            state: reading.state(),
            progress,
            stop: None,
        }))
    }

    /// Builds the index of the next partitions, one at a time, each after a go-ahead of the governor.
    pub(super) async fn build(&self, store: &Store, min: DiskFreeMin) -> Result<Built, Error> {
        let index = TextIndex::of(store).await?;
        let began = Instant::now();
        loop {
            let done = self.walk().done.clone();
            let (left, all) = index.left(done.as_deref()).await?;
            let Some((id, rows)) = left.first() else {
                index.built().await?;
                return Ok(Built::Whole);
            };
            if began.elapsed() > TURN {
                return Ok(Built::Part);
            }
            if governor::go_ahead(store, min).await != Bulk::MayStart {
                return Ok(Built::Held);
            }
            if let Err(e) = index.build(id).await {
                // The engine would try it again for ever, and hold back the other mutations of the table.
                index.end().await?;
                return Err(e);
            }
            let after: u64 = left.iter().map(|(_, rows)| rows).sum::<u64>() - rows;
            let share = (all.saturating_sub(after) * 100).checked_div(all);
            let mut walk = self.walk();
            walk.done = Some(id.clone());
            walk.progress = share.and_then(|s| u8::try_from(s).ok()).unwrap_or(100);
        }
    }
}
