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
//! (docs/spec/flow.md#path, step 12). Its `subjects` are the relays whose `open` check it ran (`Held::epoch`). Until
//! the canary exists, each round is stored `ok`; the life cycle and the canary of later issues fill the round.
//!
//! A run holds the census lock from `start` to its end (docs/spec/census.md#life-cycle, "Census not running"): its
//! rounds are numbered on from the last round of the database, and a lost lock ends it at once, whatever the run
//! waits for. With `relays = "discovered"` it validates the due candidates beside the rounds (`validate::pass`), then
//! runs step 1 of the alias test on the due endpoints (`catch_all`): at its start and after each stored epoch, so one
//! pass of each a round, each one after the passes before have ended. The two passes run one after the other, so with
//! a round the census holds at most 2 connections to one host (docs/spec/census.md#pace, rule 2). With a list the run
//! first enters its URLs into the registry (`enter`); its rounds check only the listed relays, the candidates wait, and
//! no endpoint is tested: a random path is no listed relay (docs/spec/census.md#scope).
//!
//! Two versions never write at the same time (docs/spec/deploy.md#upgrade): a run holds the schema lock in shared mode
//! on a connection named `bigbrotr census`, and reads the announcement of a `migrate` on it at each governor tick. A
//! live announcement pauses the run: it stops as at a stop, the chain commits the last closed round, the lock goes,
//! and the census stores nothing until the announcement is gone; then it takes the lock again as at its start and
//! goes on with its rounds.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::CheckStatus;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_net::dial::Resolve;
use bigbrotr_store::Store;
use bigbrotr_store::census::CensusLock;
use bigbrotr_store::chain::{self, Clock};
use bigbrotr_store::governor;
use bigbrotr_store::migrations::{self, Mode, SchemaLock};
use bigbrotr_store::writer::{CensusEpoch, CheckKind, CheckRow, Round, RoundRow};
use serde_json::{Map, Value};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::Error;
use crate::catch_all::Tester;
use crate::checks::{Checked, Checks, Net, system_time};
use crate::metrics::CensusMetrics;
use crate::{status, validate};

/// The length of a round: one slice of the clock (start value, docs/spec/census.md#canary).
pub const SLICE_MS: i64 = 300_000;
/// The vantage id of this census: one census per database (docs/spec/data.md#census-tables, `rounds.monitor`).
pub const MONITOR: u16 = 1;
/// The census on the connection of its schema lock: `bigbrotr census`, the name a `migrate` that gives up prints.
const ROLE: &str = "census";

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
/// round takes its number, and the relays it checked stay due as before it (`Checks::stored`). `Err(ChainEnded)` when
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
                Ok(Checked { rows, seen }) => held.epoch(&round, rows).await.map(|e| (e, seen)),
                Err(e) => Err(e),
            };
            clock.until(finished).await;
            epoch
        };
        let closed = tokio::select! {
            () = &mut stop => return Ok(()),
            epoch = closed => epoch,
        };
        let ((mut epoch, subjects), seen) = match closed {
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
                subjects,
                families: None,
                vantage: String::new(),
                vantage_asn: None,
            },
        );
        tokio::select! {
            () = &mut stop => return Ok(()),
            sent = rows.send(epoch) => sent.map_err(|_| Error::ChainEnded)?,
        }
        // The chain holds the round: it commits it, or the run ends. Only now are its checks done.
        checks.stored(seen);
        metrics.round_closed(finished, true);
        // u32 rounds of 5 min last 40,000 years.
        number = number.saturating_add(1);
        started = next_start(finished, clock.now_ms());
    }
}

/// The census lock of a database, the schema lock in shared mode, and of the run that holds them the number of its
/// first round and the counts that it read last.
pub struct Held {
    lock: CensusLock,
    schema: SchemaLock,
    first: u32,
    fields: watch::Sender<Map<String, Value>>,
}

impl Held {
    /// The number of the first round of the run: one above the last round of the database.
    pub fn first(&self) -> u32 {
        self.first
    }

    /// The `fields` of the `role_status` row of the census (`status::role_fields`) as the run read them last: at its
    /// start and after each stored epoch, with `bb_census_relays`. Empty until the first read of the run has ended.
    pub fn fields(&self) -> watch::Receiver<Map<String, Value>> {
        self.fields.subscribe()
    }

    /// The census epoch of `rows`, the checks of `round`: the copies of each relay that they cite and of its host,
    /// read on the session of the lock (`CensusLock::copies`), then the rows; and the `subjects` of the round
    /// (docs/spec/data.md#census-tables): the relays of its `open` rows that the epoch took, each once, but for a
    /// `skip`, a check that did not run (docs/spec/census.md#check-result). A row that the epoch refuses would be a
    /// fault of the census: it is not stored, and the log names its relay.
    pub async fn epoch(
        &self,
        round: &Round,
        rows: Vec<CheckRow>,
    ) -> Result<(CensusEpoch, u32), Error> {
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
        let mut subjects = HashSet::new();
        for row in rows {
            let id = row.relay;
            let ran = row.kind == CheckKind::Open && row.status != CheckStatus::Skip;
            match epoch.push_check(round, row) {
                Ok(_) if ran => {
                    subjects.insert(id);
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(relay = id, error = %e, "a check of the census is refused: it is not stored");
                }
            }
        }
        Ok((epoch, u32::try_from(subjects.len()).unwrap_or(u32::MAX)))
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

/// Takes the census lock of the database of `store`, which stops every insert of an earlier census
/// (`Store::census_lock`), then the schema lock in shared mode (`schema`, which waits on `clock` for `migrate`), then
/// reads the number of its last round. `Err(CensusLocked)` when another census holds the lock: the census exits 1, and
/// it waits for no `migrate`. `Err(Newer)` or `Err(Changed)` on a schema that this binary does not know: exit 2.
pub async fn start(store: &Store, clock: &dyn Clock) -> Result<Held, bigbrotr_store::Error> {
    let lock = store.census_lock().await?;
    let schema = schema(store, clock).await?;
    let last = store.last_round().await?;
    Ok(Held {
        lock,
        schema,
        // u32 rounds of 5 min last 40,000 years.
        first: last.saturating_add(1),
        fields: watch::Sender::new(Map::new()),
    })
}

/// The start step of every role (docs/spec/deploy.md#upgrade, the start table), also at the end of a pause: the schema
/// lock in shared mode, taken once no migration is announced and kept when both ledgers are those of this binary. The
/// announcement is read first on a connection with no lock, so a census that waits holds nothing that a `migrate`
/// waits for or names. The ledgers are read under the lock, so no `migrate` applies between the read and the run. A
/// migration announced, an announcement that cannot be read, or an older database: the census waits for `migrate` and
/// tries again one governor tick later on `clock`. A newer database or a changed migration is the error (exit 2).
async fn schema(store: &Store, clock: &dyn Clock) -> Result<SchemaLock, bigbrotr_store::Error> {
    let tick = i64::try_from(governor::TICK.as_millis()).unwrap_or(i64::MAX);
    let mut said = None;
    loop {
        let why = match migrations::announcement(store).await {
            Ok(Some(_)) => "a migration is announced",
            Err(e) => {
                tracing::warn!(error = %e, "the announcement of migrate is not read; read again at the next tick");
                "the announcement of migrate is not read"
            }
            Ok(None) => match SchemaLock::shared(store, ROLE).await? {
                None => "a migration is announced",
                Some(lock) => {
                    if migrations::migrate(store, Mode::Check).await?.is_empty() {
                        return Ok(lock);
                    }
                    lock.release().await?;
                    "the schema is older than this binary"
                }
            },
        };
        if said != Some(why) {
            tracing::warn!(why, "the census waits for migrate");
            said = Some(why);
        }
        clock.until(clock.now_ms().saturating_add(tick)).await;
    }
}

/// Runs the rounds of `held` on `clock` until `stop` resolves, with the checks of each round on `net`, through a census
/// chain on the writer of `store`, and sets the census metrics and `Held::fields`: the registry counts from a read at
/// the start and one after each stored epoch. A read runs beside the rounds, which never wait for it, and it has no
/// timer: an epoch stored while a read still runs drops that read for a new one. `listed` is the list of `[collect]
/// relays`, read at the start of the run (docs/spec/census.md#scope): the run enters its URLs into the registry before
/// the first round (`enter`; `Err(Store)` when one is not entered), the rounds check only its relays, and the
/// candidates wait. With
/// `None` (`relays = "discovered"`) the rounds check every relay of the registry, and a validation pass, then a pass
/// of step 1 of the alias test (`catch_all::Tester::pass`), on `net` run beside them, at the start and after each
/// stored epoch once the passes before have ended. After the stop the chain commits the last closed round, then the run
/// ends. `Err(LockLost)` as soon as the session of the lock ends, whatever the run waits for then: an open round or its
/// checks, a held chain, a read of the registry counts, a validation pass or a pass of step 1, the chain that sends an
/// epoch again, or a pause. The chain is stopped first, so the run sends no insert after the loss; an insert that the
/// server took before it still lands (docs/spec/data.md#writer-stopped).
///
/// At each tick of `ticks` (`governor::Every` in the role: every 10 s) the run reads the announcement of a `migrate`
/// on the connection of its schema lock. A live one pauses it (docs/spec/deploy.md#upgrade, step 2): the run stops as
/// at a stop (the open round is not stored, the chain commits the last closed round), releases the schema lock and
/// writes nothing until the announcement is gone (`schema`, on `clock`); then its rounds go on, numbered on from the
/// last stored round. `Err(SchemaLost)` when the hold cannot be read: the run ends at once with no clean stop, as at a
/// lost lock. A schema that this binary does not know after the pause is `Err(Store)`. A source of ticks that ends
/// ends the run as `stop` does.
#[allow(
    clippy::too_many_arguments,
    reason = "what the role injects: its store, locks, dialer, list, clocks and stop"
)]
pub async fn run<R: Resolve + Sync>(
    store: &Store,
    held: Held,
    net: &Net<R>,
    listed: Option<&[RelayUrl]>,
    clock: &dyn Clock,
    metrics: &CensusMetrics,
    mut ticks: impl governor::Clock,
    stop: impl Future<Output = ()>,
) -> Result<(), Error> {
    tokio::pin!(stop);
    let validate = listed.is_none();
    let mut checks = Checks::new(net, listed);
    // Kept over a pause, as the checks are: the waits of the endpoints with no result.
    let tester = Tester::new(net);
    let mut held = held;
    if let Some(urls) = listed {
        tokio::select! {
            entered = enter(store, urls) => entered?,
            () = &mut stop => return Ok(()),
            () = held.lock.lost() => return Err(Error::LockLost),
            () = held.schema.lost() => return Err(Error::SchemaLost),
        }
    }
    loop {
        let paused = stretch(
            store,
            &held,
            &tester,
            &mut checks,
            (validate, clock, metrics),
            &mut ticks,
            stop.as_mut(),
        )
        .await?;
        if !paused {
            return Ok(());
        }
        let Held {
            lock,
            schema: hold,
            fields,
            ..
        } = held;
        if let Err(e) = hold.release().await {
            tracing::warn!(error = %e, "the schema lock ended with its connection");
        }
        tracing::warn!(
            "the census pauses for a migration: its last closed round is committed, and it stores nothing until the \
             announcement is gone"
        );
        let hold = tokio::select! {
            () = &mut stop => return Ok(()),
            () = lock.lost() => return Err(Error::LockLost),
            hold = schema(store, clock) => hold.map_err(Error::Store)?,
        };
        // The chain committed every round it took: the last one stored is the last of the database.
        let last = store.last_round().await.map_err(Error::Store)?;
        held = Held {
            lock,
            schema: hold,
            first: last.saturating_add(1),
            fields,
        };
        tracing::info!(
            round = held.first,
            "the census goes on after the migration announcement"
        );
    }
}

/// Enters the URLs of the list of `[collect] relays` into the registry, as the start of collect does: the list is the
/// user's permission (docs/spec/census.md#scope). A URL with no relay row becomes an `active` relay; a row that exists
/// keeps its state. It waits for another writer of the same URL (`Store::relay_id`), and stops at the first URL that is
/// not entered.
async fn enter(store: &Store, urls: &[RelayUrl]) -> Result<(), Error> {
    for url in urls {
        store
            .relay_id(url, "operator")
            .await
            .map_err(Error::Store)?;
    }
    Ok(())
}

/// The run of `held` from its start, or from the end of a pause, to a stop or a pause (`run`), on a census chain of its
/// own. Returns whether a live announcement ended it, once the chain has committed what it took.
async fn stretch<R: Resolve + Sync>(
    store: &Store,
    held: &Held,
    tester: &Tester<'_, R>,
    checks: &mut Checks<'_, R>,
    (validate, clock, metrics): (bool, &dyn Clock, &CensusMetrics),
    ticks: &mut impl governor::Clock,
    stop: Pin<&mut impl Future<Output = ()>>,
) -> Result<bool, Error> {
    let schema = &held.schema;
    let writer = store.writer().await.map_err(Error::Store)?;
    let (acks, mut acked) = watch::channel(None);
    let (rows, rows_rx) = mpsc::channel(1);
    let mut chain = Chain(tokio::spawn(chain::census::run(rows_rx, writer, acks)));
    let until_end = async {
        let looped = rounds(store, held, checks, clock, &rows, metrics, stop);
        let read = counts(store, clock, metrics, &held.fields);
        let pass = passes(store, &held.lock, tester, clock);
        tokio::pin!(looped, read, pass);
        let mut reading = true;
        let mut passing = validate;
        loop {
            tokio::select! {
                ended = &mut looped => return ended.map(|()| false),
                () = &mut read, if reading => reading = false,
                () = &mut pass, if passing => passing = false,
                Ok(()) = acked.changed() => {
                    read.set(counts(store, clock, metrics, &held.fields));
                    reading = true;
                    if validate && !passing {
                        pass.set(passes(store, &held.lock, tester, clock));
                        passing = true;
                    }
                }
                tick = ticks.tick() => match tick {
                    None => return Ok(false),
                    Some(_) => match schema.announced().await {
                        Ok(None) => {}
                        Ok(Some(_)) => return Ok(true),
                        Err(e) => {
                            tracing::error!(
                                error = %e,
                                "the schema lock is not read: the census ends with no clean stop"
                            );
                            return Err(Error::SchemaLost);
                        }
                    },
                },
                () = schema.lost() => return Err(Error::SchemaLost),
            }
        }
    };
    let paused = tokio::select! {
        ended = until_end => match ended {
            Ok(paused) => paused,
            Err(e) => {
                chain.stop().await;
                return Err(e);
            }
        },
        () = held.lock.lost() => return Err(chain.lost().await),
    };
    // The clean stop, and the pause: the chain commits what it holds once the sender is gone.
    drop(rows);
    let committed = tokio::select! {
        ended = &mut chain.0 => ended,
        () = held.lock.lost() => return Err(chain.lost().await),
        () = schema.lost() => {
            chain.stop().await;
            return Err(Error::SchemaLost);
        }
    };
    committed.map_err(|_| Error::ChainEnded)?;
    Ok(paused)
}

/// The task of the census chain of a run. It never outlives the run: a run that ends another way stops it.
struct Chain(JoinHandle<()>);

impl Chain {
    /// Stops the chain and waits until it has stopped, so it sends no insert after the lock is lost. This does not
    /// stop an insert that the server already took.
    async fn lost(&mut self) -> Error {
        self.stop().await;
        Error::LockLost
    }

    /// Stops the chain and waits until it has stopped: the run ends with no clean stop.
    async fn stop(&mut self) {
        self.0.abort();
        let _ = (&mut self.0).await;
    }
}

impl Drop for Chain {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// One validation pass, then one pass of step 1 of the alias test. One after the other: each pass keeps one
/// connection to a host at a time, and a round another, so the census holds at most 2 connections to one host at the
/// same time (docs/spec/census.md#pace, rule 2). A pass that fails is said in the log: the next one comes after the
/// next stored epoch.
async fn passes<R: Resolve + Sync>(
    store: &Store,
    lock: &CensusLock,
    tester: &Tester<'_, R>,
    clock: &dyn Clock,
) {
    if let Err(e) = validate::pass(tester.net, store, lock, clock).await {
        tracing::warn!(error = %e, "a validation pass ended early");
    }
    if let Err(e) = tester.pass(store, clock).await {
        tracing::warn!(error = %e, "a pass of step 1 of the alias test ended early");
    }
}

/// Reads the registry counts into `bb_census_relays` and the fields of the `role_status` row into `fields`. A read
/// that fails keeps the last ones: both wait for the read after the next stored epoch.
async fn counts(
    store: &Store,
    clock: &dyn Clock,
    metrics: &CensusMetrics,
    fields: &watch::Sender<Map<String, Value>>,
) {
    let read = async {
        let read = store.census_status().await?;
        metrics.set_relays(&read.relays);
        status::role_fields(store, read.last_check_ms, clock.now_ms()).await
    };
    match read.await {
        Ok(read) => {
            fields.send_replace(read);
        }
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
