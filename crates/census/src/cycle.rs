//! The loop of rounds (docs/spec/census.md#canary, "Round" and "Gaps"). A round is a slice of 5 min of the clock,
//! from `started` to `finished` of its `rounds` row; the loop closes the open round at each slice boundary and opens
//! the next, so the rounds of a run tile its time. A time with no `rounds` row judges nothing: the open round at a
//! stop is never stored, and a loop that wakes a whole slice late starts its next round at that time, not at the
//! boundary it missed, so no round claims a time in which the census did nothing.
//!
//! The rows go to the census chain of the store (`chain::census`), which writes them in its 10 s epochs; when the
//! chain is held, the send waits and the loop with it (docs/spec/flow.md#path, step 12). Until the canary exists,
//! each round is stored `ok`; the checks, the life cycle and the canary of later issues fill the round.
//!
//! A run holds the census lock from `start` to its end (docs/spec/census.md#life-cycle, "Census not running"): its
//! rounds are numbered on from the last round of the database, and a lost lock ends it at once, whatever the run
//! waits for.

use std::future::Future;
use std::time::Duration;

use bigbrotr_store::Store;
use bigbrotr_store::census::CensusLock;
use bigbrotr_store::chain::{self, Clock};
use bigbrotr_store::writer::{CensusEpoch, Round, RoundRow};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::Error;
use crate::metrics::CensusMetrics;

/// The length of a round: one slice of the clock (start value, docs/spec/census.md#canary).
pub const SLICE_MS: i64 = 300_000;
/// The vantage id of this census: one census per database (docs/spec/data.md#census-tables, `rounds.monitor`).
pub const MONITOR: u16 = 1;

/// The end of the slice that holds `at_ms`: the next multiple of `SLICE_MS` after it.
pub fn slice_end(at_ms: i64) -> i64 {
    (at_ms.div_euclid(SLICE_MS) + 1) * SLICE_MS
}

/// The start of the round after one that `finished`, when the loop is ready for it at `now_ms`: `finished` while the
/// clock is still in the slice that `finished` opens; else `now_ms`, and the time between holds no round.
pub fn next_start(finished: i64, now_ms: i64) -> i64 {
    if now_ms < slice_end(finished) {
        finished
    } else {
        now_ms
    }
}

/// Runs rounds numbered from `first` until `stop` resolves, and sends the row of each closed round to the census
/// chain on `rows`. The first round starts at the time of the call. The round open at the stop is not stored, nor a
/// closed round whose send the stop ends. `Err(ChainEnded)` when the chain no longer takes rows.
pub async fn rounds(
    clock: &dyn Clock,
    first: u32,
    rows: &mpsc::Sender<CensusEpoch>,
    metrics: &CensusMetrics,
    stop: impl Future<Output = ()>,
) -> Result<(), Error> {
    tokio::pin!(stop);
    let mut number = first;
    let mut started = clock.now_ms();
    loop {
        let round = Round::open(number, MONITOR);
        let finished = slice_end(started);
        tokio::select! {
            () = &mut stop => return Ok(()),
            () = clock.until(finished) => {}
        }
        let mut epoch = CensusEpoch::new();
        epoch.push_round(
            round,
            RoundRow {
                started_ms: started,
                finished_ms: finished,
                canary_ok: true,
                unknown: false,
                subjects: 0,
                families: None,
                vantage: String::new(),
                vantage_asn: None,
            },
        );
        tokio::select! {
            () = &mut stop => return Ok(()),
            sent = rows.send(epoch) => sent.map_err(|_| Error::ChainEnded)?,
        }
        metrics.round_closed(finished, true);
        // u32 rounds of 5 min last 40,000 years.
        number = number.saturating_add(1);
        started = next_start(finished, clock.now_ms());
    }
}

/// A read of the registry counts for `bb_census_relays` that takes longer is dropped: the loop of rounds waits for
/// it.
const COUNTS_WAIT: Duration = Duration::from_secs(5);

/// The census lock of a database and the number of the first round of the run that holds it.
pub struct Held {
    lock: CensusLock,
    first: u32,
}

impl Held {
    /// The number of the first round of the run: one above the last round of the database.
    pub fn first(&self) -> u32 {
        self.first
    }
}

/// Takes the census lock of the database of `store`, then reads the number of its last round. `Err(CensusLocked)`
/// when another census holds the lock: the census exits 1.
pub async fn start(store: &Store) -> Result<Held, bigbrotr_store::Error> {
    let lock = store.census_lock().await?;
    // After the take: no other census of this database holds the lock. That does not end an insert of an earlier
    // census: ClickHouse finishes an INSERT that it took, also after its client was killed or lost the lock
    // (docs/spec/data.md#writer-stopped). So a start right after a crash or a lost lock, also of the same Compose
    // service, can read the last round before that row lands and use its number again. The store has no wait for
    // such an insert yet (#1912).
    let last = store.last_round().await?;
    Ok(Held {
        lock,
        // u32 rounds of 5 min last 40,000 years.
        first: last.saturating_add(1),
    })
}

/// Runs the rounds of `held` on `clock` until `stop` resolves, through a census chain on the writer of `store`, and
/// sets the census metrics: the registry counts at the start and after each stored epoch. After the stop the chain
/// commits the last closed round, then the run ends. `Err(LockLost)` as soon as the session of the lock ends,
/// whatever the run waits for then: an open round, a held chain, a read of the registry counts, or the chain that
/// sends an epoch again. The chain is stopped first, so the run sends no insert after the loss; an insert that the
/// server took before it still lands (docs/spec/data.md#writer-stopped).
pub async fn run(
    store: &Store,
    held: Held,
    clock: &dyn Clock,
    metrics: &CensusMetrics,
    stop: impl Future<Output = ()>,
) -> Result<(), Error> {
    let Held { lock, first } = held;
    let writer = store.writer().await.map_err(Error::Store)?;
    let (acks, mut acked) = watch::channel(None);
    let (rows, rows_rx) = mpsc::channel(1);
    let mut chain = Chain(tokio::spawn(chain::census::run(rows_rx, writer, acks)));
    let until_stop = async {
        counts(store, metrics).await;
        let looped = rounds(clock, first, &rows, metrics, stop);
        tokio::pin!(looped);
        loop {
            tokio::select! {
                ended = &mut looped => return ended,
                Ok(()) = acked.changed() => counts(store, metrics).await,
            }
        }
    };
    tokio::select! {
        ended = until_stop => ended?,
        () = lock.lost() => return Err(chain.lost().await),
    }
    // The clean stop: the chain commits what it holds once the sender is gone.
    drop(rows);
    let committed = tokio::select! {
        ended = &mut chain.0 => ended,
        () = lock.lost() => return Err(chain.lost().await),
    };
    committed.map_err(|_| Error::ChainEnded)
}

/// The task of the census chain of a run. It never outlives the run: a run that ends another way stops it.
struct Chain(JoinHandle<()>);

impl Chain {
    /// Stops the chain and waits until it has stopped, so it sends no insert after the lock is lost. This does not
    /// stop an insert that the server already took.
    async fn lost(&mut self) -> Error {
        self.0.abort();
        let _ = (&mut self.0).await;
        Error::LockLost
    }
}

impl Drop for Chain {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Reads the registry counts into `bb_census_relays`. A read that fails or takes over `COUNTS_WAIT` keeps the last
/// counts: the metric waits for the next stored round, and the rounds never wait for it.
async fn counts(store: &Store, metrics: &CensusMetrics) {
    match tokio::time::timeout(COUNTS_WAIT, store.census_status()).await {
        Ok(Ok(status)) => metrics.set_relays(&status.relays),
        Ok(Err(e)) => tracing::warn!(error = %e, "the registry counts are not read"),
        Err(_) => tracing::warn!(
            wait_s = COUNTS_WAIT.as_secs(),
            "the registry counts are not read in time"
        ),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use bigbrotr_store::testkit::Manual;
    use tokio::sync::oneshot;

    use super::*;

    /// The loop of `rounds` from round 1 on a task of its own, with the sender of its stop.
    fn spawn(
        clock: &Manual,
        rows: &mpsc::Sender<CensusEpoch>,
        metrics: &CensusMetrics,
    ) -> (
        oneshot::Sender<()>,
        tokio::task::JoinHandle<Result<(), Error>>,
    ) {
        let (stop, stopped) = oneshot::channel();
        let (clock, rows, metrics) = (clock.clone(), rows.clone(), metrics.clone());
        let task = tokio::spawn(async move {
            rounds(&clock, 1, &rows, &metrics, async {
                let _ = stopped.await;
            })
            .await
        });
        (stop, task)
    }

    // Property: a stop ends the loop at once also while the chain holds the send of a closed round, and that round is
    // not sent; a chain that ended is `ChainEnded` at the first closed round, never a loop that runs on with no
    // writer. Source of truth: docs/spec/census.md#canary ("Gaps": a round that is not stored judges nothing);
    // docs/spec/flow.md#path step 12 (a held chain holds the round). The runtime has one thread, so the loop, woken by
    // the clock, runs into the send before the test sends the stop.
    #[tokio::test]
    async fn stop_and_chain_end() {
        let clock = Manual::new(0);
        let metrics = CensusMetrics::default();
        let (rows, mut held) = mpsc::channel(1);
        rows.send(CensusEpoch::new()).await.unwrap();
        let (stop, task) = spawn(&clock, &rows, &metrics);
        clock
            .deadline()
            .wait_for(|d| *d == Some(SLICE_MS))
            .await
            .unwrap();
        clock.set(SLICE_MS);
        tokio::task::yield_now().await;
        stop.send(()).unwrap();
        assert!(task.await.unwrap().is_ok());
        assert!(held.try_recv().unwrap().is_empty());
        assert!(held.try_recv().is_err());
        assert_eq!(metrics.last_round_timestamp_seconds.get(), 0);

        let clock = Manual::new(0);
        drop(held);
        let (_stop, task) = spawn(&clock, &rows, &metrics);
        clock
            .deadline()
            .wait_for(|d| *d == Some(SLICE_MS))
            .await
            .unwrap();
        clock.set(SLICE_MS);
        assert!(matches!(task.await.unwrap(), Err(Error::ChainEnded)));
    }

    // Property: a slice end is the next multiple of 5 min after a time, also for a time on a boundary and before
    // 1970; the next round starts at the end of the last one while the clock is in the next slice, else at the
    // clock. Source of truth: docs/spec/census.md#canary ("Round", "Gaps"), the cases worked out here by hand.
    #[test]
    fn slices() {
        assert_eq!(slice_end(0), 300_000);
        assert_eq!(slice_end(299_999), 300_000);
        assert_eq!(slice_end(300_000), 600_000);
        assert_eq!(slice_end(-1), 0);
        assert_eq!(slice_end(1_796_854_512_345), 1_796_854_800_000);
        assert_eq!(next_start(300_000, 300_000), 300_000);
        assert_eq!(next_start(300_000, 599_999), 300_000);
        assert_eq!(next_start(300_000, 600_000), 600_000);
        assert_eq!(next_start(300_000, 1_500_001), 1_500_001);
        // A clock set back keeps the tile: the next round starts at the end of the last one.
        assert_eq!(next_start(300_000, 100_000), 300_000);
    }
}
