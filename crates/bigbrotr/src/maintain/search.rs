//! The text index of the search (docs/spec/config.md#search): each tick takes the engine to the keys of `[search]` with
//! statements that take no time, and the job `text_index` builds the index of the partitions that hold data.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use bigbrotr_core::KindRuns;
use bigbrotr_core::clock;
use bigbrotr_core::doc::{SearchSurface, TextIndex as Doc, TextIndexStop};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::governor::{self, Bulk};
use bigbrotr_store::ops::text_index::{MemoryErrors, TextIndex, from, place};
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
    /// The disk has no room for the next partition.
    NoRoom,
}

#[derive(Debug, Default)]
struct Walk {
    /// The place down to which each partition is built (`text_index::place`), and the share of the rows built, 0 to 100. A
    /// restart takes them from the last status row.
    built: Option<u64>,
    progress: u8,
    /// A write of the index failed on memory: the index is out until `enabled` goes off and on or `kinds` changes
    /// (docs/spec/config.md#search-guard). The status row keeps it over a restart.
    stop: Option<TextIndexStop>,
    /// The memory errors of the engine before the last look at its logs.
    looked: Option<MemoryErrors>,
}

#[derive(Clone, Debug)]
pub(super) struct Search {
    /// The kinds of the index; `None` with `[search] enabled = false`.
    kinds: Option<KindRuns>,
    /// The start of this maintain: a write that failed before it is no reason to stop, for the key can have gone off and
    /// on since; one that fails for want of memory fails again.
    since: SystemTime,
    walk: Arc<Mutex<Walk>>,
}

impl Search {
    pub(super) fn new(kinds: Option<KindRuns>) -> Search {
        Search {
            kinds,
            since: clock::now(),
            walk: Arc::default(),
        }
    }

    /// Takes the stop or the build of the last status row. With the key off, or with other kinds, there is none any more.
    pub(super) fn restore(&self, last: Option<&Doc>) {
        let last = last.filter(|last| self.kinds.as_ref() == Some(&last.kinds));
        let mut walk = self.walk();
        walk.stop = last.and_then(|last| last.stop.clone());
        (walk.built, walk.progress) = last.map_or((None, 0), |last| (last.from, last.progress));
    }

    /// The stop of an earlier tick, or the first write of the index that failed on memory.
    async fn stopped(&self, index: &TextIndex<'_>) -> Result<Option<TextIndexStop>, Error> {
        let (known, mut looked) = {
            let walk = self.walk();
            (walk.stop.clone(), walk.looked)
        };
        if known.is_some() {
            return Ok(known);
        }
        let stop = index.failed(self.since, &mut looked).await?;
        if let Some(stop) = &stop {
            tracing::warn!(step = ?stop.step, "a write of the text index failed on memory: the index goes");
        }
        let mut walk = self.walk();
        walk.looked = looked;
        walk.stop.clone_from(&stop);
        Ok(stop)
    }

    fn walk(&self) -> MutexGuard<'_, Walk> {
        self.walk.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the engine to the key, but for the build, and reads `maintain.text_index` of `bigbrotr.status/1`.
    pub(super) async fn follow(&self, store: &Store) -> Result<Option<Doc>, Error> {
        let index = TextIndex::of(store).await?;
        let Some(kinds) = &self.kinds else {
            index.off().await?;
            return Ok(None);
        };
        if let Some(stop) = self.stopped(&index).await? {
            index.off().await?;
            return Ok(Some(Doc {
                state: SearchSurface::Disabled,
                progress: 0,
                from: None,
                kinds: kinds.clone(),
                stop: Some(stop),
            }));
        }
        // A restore, or a switch that wrote no row, leaves the row of a build whose index is gone.
        let has_built = self.walk().built.is_some();
        if has_built && !index.read().await?.is_on(kinds) {
            let mut walk = self.walk();
            (walk.built, walk.progress) = (None, 0);
        }
        let reading = index.on(kinds).await?;
        let mut walk = self.walk();
        let progress = match reading.state() {
            SearchSurface::Building => walk.progress,
            SearchSurface::Disabled | SearchSurface::Ready => {
                *walk = Walk {
                    looked: walk.looked,
                    ..Walk::default()
                };
                100
            }
        };
        Ok(Some(Doc {
            state: reading.state(),
            progress,
            from: from(walk.built),
            kinds: kinds.clone(),
            stop: None,
        }))
    }

    /// Builds the index of the next partitions, one at a time, each after a go-ahead of the governor.
    pub(super) async fn build(&self, store: &Store, min: DiskFreeMin) -> Result<Built, Error> {
        let index = TextIndex::of(store).await?;
        let began = Instant::now();
        loop {
            let built = {
                let walk = self.walk();
                if walk.stop.is_some() {
                    return Ok(Built::Part);
                }
                walk.built
            };
            let (left, all) = index.left(built).await?;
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
            if let Some(missing) = index.missing(id).await? {
                tracing::warn!(partition = %id, missing, "no room for the text index of a partition");
                return Ok(Built::NoRoom);
            }
            if let Err(e) = index.build(id).await {
                // The engine would try it again for ever, and hold back the other mutations of the table.
                index.end().await?;
                return Err(e);
            }
            let after: u64 = left.iter().map(|(_, rows)| rows).sum::<u64>() - rows;
            let share = (all.saturating_sub(after) * 100).checked_div(all);
            let mut walk = self.walk();
            walk.built = Some(place(id));
            walk.progress = share.and_then(|s| u8::try_from(s).ok()).unwrap_or(100);
        }
    }
}
