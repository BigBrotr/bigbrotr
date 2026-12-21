//! The loop of rounds (docs/spec/census.md#canary, "Round" and "Gaps"). A round is a slice of 5 min of the clock,
//! from `started` to `finished` of its `rounds` row; the loop closes the open round at each slice boundary and opens
//! the next, so the rounds of a run tile its time. A time with no `rounds` row judges nothing: the open round at a
//! stop is never stored, and a loop that wakes a whole slice late starts its next round at that time, not at the
//! boundary it missed, so no round claims a time in which the census did nothing.
//!
//! Each round runs the `open` + `read` checks of its due relays from its start (`checks`), and its rows wait until it
//! ends: the round is sent as one epoch, its checks before its `rounds` row, so a round row never comes without its
//! checks and a stopped round stores none. The rows go to the census chain of the store (`chain::census`), which
//! writes them in its 10 s epochs; when the chain is held, the send waits and the loop with it
//! (docs/spec/flow.md#path, step 12). Until the canary exists, each round is stored `ok`; the life cycle and the
//! canary of later issues fill the round.
//!
//! A run holds the census lock from `start` to its end (docs/spec/census.md#life-cycle, "Census not running"): its
//! rounds are numbered on from the last round of the database, and a lost lock ends it at once, whatever the run
//! waits for. With `relays = "discovered"` it validates the due candidates beside the rounds (`validate::pass`), and
//! runs step 1 of the alias test on the due endpoints (`catch_all`): each at its start and after each stored epoch,
//! so one pass a round, each one after its pass before has ended. With a list its rounds check only the listed
//! relays, the candidates wait, and no endpoint is tested: a random path is no listed relay
//! (docs/spec/census.md#scope).

use std::future::Future;

use bigbrotr_core::RelayId;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_net::dial::Resolve;
use bigbrotr_store::Store;
use bigbrotr_store::census::CensusLock;
use bigbrotr_store::chain::{self, Clock};
use bigbrotr_store::writer::{CensusEpoch, CheckRow, Round, RoundRow};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::Error;
use crate::catch_all::Tester;
use crate::checks::{Checked, Checks, Net, system_time};
use crate::metrics::CensusMetrics;
use crate::validate;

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

/// Runs the rounds of `held`, numbered from its first, until `stop` resolves, and sends each closed round to the census
/// chain on `rows`: the rows of its checks with the copies they cite (`Held::epoch`), then its `rounds` row. A round
/// runs the checks of its due relays (`Checks::round`) from its start, then waits for its end, so the deadline of
/// `clock` is set once the checks of the open round have ended. The first round starts at the time of the call. The
/// round open at the stop is not stored, nor any of its checks, nor a closed round whose send the stop ends. A round
/// whose registry, statuses or copies cannot be read is not stored either: its time is a gap, as at a stop, the next
/// round takes its number, and the `dormant` relays it checked stay due (`Checks::stored`). `Err(ChainEnded)` when
/// the chain no longer takes rows.
pub async fn rounds<R: Resolve + Sync>(
    store: &Store,
    held: &Held,
    checks: &mut Checks<'_, R>,
    clock: &dyn Clock,
    rows: &mpsc::Sender<CensusEpoch>,
    metrics: &CensusMetrics,
    stop: impl Future<Output = ()>,
) -> Result<(), Error> {
    tokio::pin!(stop);
    let mut number = held.first;
    let mut started = clock.now_ms();
    loop {
        let round = Round::open(number, MONITOR);
        let finished = slice_end(started);
        let closed = async {
            let epoch = match checks.round(store, clock, started, finished).await {
                Ok(Checked { rows, dormant }) => {
                    held.epoch(&round, rows).await.map(|e| (e, dormant))
                }
                Err(e) => Err(e),
            };
            clock.until(finished).await;
            epoch
        };
        let closed = tokio::select! {
            () = &mut stop => return Ok(()),
            epoch = closed => epoch,
        };
        let (mut epoch, dormant) = match closed {
            Ok(closed) => closed,
            Err(e) => {
                tracing::warn!(round = number, error = %e, "a round whose checks are not read is not stored");
                started = next_start(finished, clock.now_ms());
                continue;
            }
        };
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
        // The chain holds the round: it commits it, or the run ends. Only now are its dormant checks done.
        checks.stored(dormant);
        metrics.round_closed(finished, true);
        // u32 rounds of 5 min last 40,000 years.
        number = number.saturating_add(1);
        started = next_start(finished, clock.now_ms());
    }
}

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

    /// The census epoch of `rows`, the checks of `round`: the copies of each relay that they cite and of its host,
    /// read on the session of the lock (`CensusLock::copies`), then the rows. A row that the epoch refuses would be a
    /// fault of the census: it is not stored, and the log names its relay.
    pub async fn epoch(&self, round: &Round, rows: Vec<CheckRow>) -> Result<CensusEpoch, Error> {
        let relays: Vec<RelayId> = rows.iter().map(|r| RelayId(r.relay)).collect();
        let copies = self.lock.copies(&relays).await.map_err(Error::Store)?;
        let mut epoch = CensusEpoch::new();
        for (relay, host) in copies {
            let id = relay.id.0;
            if let Err(e) = epoch
                .push_host_copy(host)
                .and_then(|()| epoch.push_relay_copy(relay))
            {
                tracing::warn!(relay = id, error = %e, "a copy is refused: the checks of its relay are not stored");
            }
        }
        for row in rows {
            let id = row.relay;
            if let Err(e) = epoch.push_check(round, row) {
                tracing::warn!(relay = id, error = %e, "a check of the census is refused: it is not stored");
            }
        }
        Ok(epoch)
    }

    /// Enters the seed list `urls` of `release` at `at_ms`, once per release (docs/spec/census.md#sources): each URL
    /// that has no row in `relay` or `candidate` becomes a candidate of source `seed`, due at once
    /// (`CensusLock::seed`). Returns the candidates entered: 0 at a later start of the same release.
    pub async fn seed(&self, urls: &[RelayUrl], release: &str, at_ms: i64) -> Result<u64, Error> {
        self.lock
            .seed(&validate::seeds(urls, at_ms), release, system_time(at_ms))
            .await
            .map_err(Error::Store)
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

/// Runs the rounds of `held` on `clock` until `stop` resolves, with the checks of each round on `net`, through a census
/// chain on the writer of `store`, and sets the census metrics: the registry counts from a read at the start and one
/// after each stored epoch. A read runs beside the rounds, which never wait for it, and it has no timer: an epoch
/// stored while a read still runs drops that read for a new one. `listed` is the list of `[collect] relays`, read at
/// the start of the run (docs/spec/census.md#scope): the rounds check only its relays, and the candidates wait. With
/// `None` (`relays = "discovered"`) the rounds check every relay of the registry, and a validation pass and a pass of
/// step 1 of the alias test (`catch_all::Tester::pass`) on `net` run beside them, each at the start and after each
/// stored epoch once its pass before has ended. After the stop the chain commits the last closed round, then the run
/// ends. `Err(LockLost)` as soon as the session of the lock ends, whatever the run waits for then: an open round or its
/// checks, a held chain, a read of the registry counts, a validation pass or a pass of step 1, or the chain that sends
/// an epoch again. The chain is stopped first, so the run sends no insert after the loss; an insert that the server
/// took before it still lands (docs/spec/data.md#writer-stopped).
pub async fn run<R: Resolve + Sync>(
    store: &Store,
    held: Held,
    net: &Net<R>,
    listed: Option<&[RelayUrl]>,
    clock: &dyn Clock,
    metrics: &CensusMetrics,
    stop: impl Future<Output = ()>,
) -> Result<(), Error> {
    let validate = listed.is_none();
    let writer = store.writer().await.map_err(Error::Store)?;
    let (acks, mut acked) = watch::channel(None);
    let (rows, rows_rx) = mpsc::channel(1);
    let mut chain = Chain(tokio::spawn(chain::census::run(rows_rx, writer, acks)));
    let until_stop = async {
        let mut checks = Checks::new(net, listed);
        let looped = rounds(store, &held, &mut checks, clock, &rows, metrics, stop);
        let read = counts(store, metrics);
        let pass = validated(net, store, &held.lock, clock);
        let tester = Tester::new(net);
        let step1 = tested(&tester, store, clock);
        tokio::pin!(looped, read, pass, step1);
        let mut reading = true;
        let mut passing = validate;
        let mut testing = validate;
        loop {
            tokio::select! {
                ended = &mut looped => return ended,
                () = &mut read, if reading => reading = false,
                () = &mut pass, if passing => passing = false,
                () = &mut step1, if testing => testing = false,
                Ok(()) = acked.changed() => {
                    read.set(counts(store, metrics));
                    reading = true;
                    if validate && !passing {
                        pass.set(validated(net, store, &held.lock, clock));
                        passing = true;
                    }
                    if validate && !testing {
                        step1.set(tested(&tester, store, clock));
                        testing = true;
                    }
                }
            }
        }
    };
    tokio::select! {
        ended = until_stop => ended?,
        () = held.lock.lost() => return Err(chain.lost().await),
    }
    // The clean stop: the chain commits what it holds once the sender is gone.
    drop(rows);
    let committed = tokio::select! {
        ended = &mut chain.0 => ended,
        () = held.lock.lost() => return Err(chain.lost().await),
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

/// One validation pass. A pass that fails is said in the log: the next one comes after the next stored epoch.
async fn validated<R: Resolve + Sync>(
    net: &Net<R>,
    store: &Store,
    lock: &CensusLock,
    clock: &dyn Clock,
) {
    if let Err(e) = validate::pass(net, store, lock, clock).await {
        tracing::warn!(error = %e, "a validation pass ended early");
    }
}

/// One pass of step 1 of the alias test. A pass that fails is said in the log: the next one comes after the next stored
/// epoch.
async fn tested<R: Resolve + Sync>(tester: &Tester<'_, R>, store: &Store, clock: &dyn Clock) {
    if let Err(e) = tester.pass(store, clock).await {
        tracing::warn!(error = %e, "a pass of step 1 of the alias test ended early");
    }
}

/// Reads the registry counts into `bb_census_relays`. A read that fails keeps the last counts: the metric waits for
/// the read after the next stored epoch.
async fn counts(store: &Store, metrics: &CensusMetrics) {
    match store.census_status().await {
        Ok(status) => metrics.set_relays(&status.relays),
        Err(e) => tracing::warn!(error = %e, "the registry counts are not read"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
