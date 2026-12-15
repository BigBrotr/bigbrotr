//! The coordination rows in PostgreSQL (docs/spec/data.md#postgresql): the collect lock, the registry row of a
//! relay, the session ids, the cursors and the transaction of an epoch. `rows` holds the row functions of lane
//! store-schema.

pub mod rows;

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{EventId, RelayId, SessionId};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_postgres::Client;

use crate::writer::{Ack, Epoch, Pinned, Stream};
use crate::{Error, Store, pg_error};
use rows::marked_day::{self, Locator};
use rows::wanted;

/// "bbcollec": the advisory lock of the one collect of a database (docs/spec/data.md#postgresql). Public: `doctor`
/// reads its holder in `pg_locks`.
pub const COLLECT_LOCK: i64 = 0x6262_636f_6c6c_6563;
/// A collect lock whose connection ended is taken again on a new connection, tried every `RETAKE_RETRY` for this
/// long; then it is lost (docs/spec/collect.md#role). The start waits as long for an engine that does not answer.
const RETAKE_WAIT: Duration = Duration::from_secs(60);
const RETAKE_RETRY: Duration = Duration::from_secs(1);
/// The session ids of one `nextval('session_id')` (docs/spec/collect.md#sessions).
const SESSION_BLOCK: u64 = 1_000;
/// The need ids of one INSERT of `Store::want`: 360 kB of parameters. A session brings up to 1,000,000
/// (`net::neg::SET_MAX`), and one statement of them would hold the one connection of the store for seconds.
const WANT_STATEMENT_IDS: usize = 10_000;

impl Store {
    /// Takes the collect lock on a PostgreSQL connection of its own, which holds it until the `CollectLock` drops.
    /// When that connection ends (a PostgreSQL restart, a terminated backend), a new one takes the lock again at once.
    /// `Err(CollectLocked)` when another process holds it: collect exits 1 (docs/spec/collect.md#role).
    pub async fn collect_lock(&self) -> Result<CollectLock, Error> {
        let (client, holder) = match take(&self.pg_config).await? {
            Take::Held(client, holder) => (client, holder),
            Take::By(_) => return Err(Error::CollectLocked),
        };
        let (tx, held) = watch::channel(Some(client));
        let task = tokio::spawn(hold(self.pg_config.clone(), holder, Clear(tx)));
        Ok(CollectLock { held, task })
    }

    /// The registry id of `url`: the `host` and `relay` rows are inserted when missing, with `source` as the
    /// discovery source (docs/spec/data.md#postgresql). The writer copies the row into `relays` in the first step of
    /// the first epoch that cites the id, so the copy is in ClickHouse before any row of the relay.
    pub async fn relay_id(&self, url: &RelayUrl, source: &str) -> Result<RelayId, Error> {
        let pg = self.postgres();
        let network = url.network().as_str();
        pg.execute(
            "INSERT INTO host (name, network) VALUES ($1, $2) ON CONFLICT (name) DO NOTHING",
            &[&url.host(), &network],
        )
        .await
        .map_err(pg_error("insert the host row"))?;
        // norm_version 1: the URL rules v1 of core::url (docs/spec/census.md#url-rules).
        let id: i32 = pg
            .query_one(
                "WITH new AS (\
                   INSERT INTO relay (url, norm_version, host, network, state, state_at, secret_path, \
                                      discovered_at, discovered_source) \
                   SELECT $1, 1, h.id, $2, 'active', now(), $3, now(), $4 FROM host h WHERE h.name = $5 \
                   ON CONFLICT (url) DO NOTHING RETURNING id) \
                 SELECT id FROM new UNION ALL SELECT id FROM relay WHERE url = $1",
                &[
                    &url.as_str(),
                    &network,
                    &url.secret_path(),
                    &source,
                    &url.host(),
                ],
            )
            .await
            .map_err(pg_error("insert the relay row"))?
            .get(0);
        u32::try_from(id)
            .map(RelayId)
            .map_err(|_| Error::NoRelay { relay: 0 })
    }

    /// The position of a cursor; `None` before its first move.
    pub async fn cursor(&self, relay: RelayId, stream: Stream) -> Result<Option<i64>, Error> {
        let relay = relay_key(relay)?;
        let row = self
            .postgres()
            .query_opt(
                "SELECT pos FROM cursor WHERE relay = $1 AND stream = $2",
                &[&relay, &stream.as_str()],
            )
            .await
            .map_err(pg_error("read a cursor"))?;
        Ok(row.and_then(|r| r.get::<_, Option<i64>>(0)))
    }

    /// W, in Unix milliseconds: the receive time up to which every live row of every relay is in a confirmed epoch
    /// (docs/spec/collect.md, W). `None` before the first epoch of collect.
    pub async fn w_ms(&self) -> Result<Option<i64>, Error> {
        w_ms(self.postgres()).await.map_err(pg_error("read W"))
    }

    /// Writes a `wanted` row, with time `at` and no attempt, for each id of `ids` that `relay` announced in a NIP-77
    /// `need` and whose body is not in hand (docs/spec/collect.md#nip77): the pending sighting, on disk. A pair (id,
    /// relay) that has a row keeps it, its time and its attempts, so an id named twice, or again after a restart, is
    /// one row. Returns the rows added. The ids go in statements of `WANT_STATEMENT_IDS`, each one committed alone: on
    /// an error the earlier statements are kept, and the same call again adds only the rest. Every new pair is kept,
    /// also above 1,000,000 rows of the relay: that cap acts through the NIP-77 credit (docs/spec/collect.md#limits).
    pub async fn want(
        &self,
        relay: RelayId,
        at: SystemTime,
        ids: &[EventId],
    ) -> Result<u64, Error> {
        let relay = relay_key(relay)?;
        let mut added = 0;
        for part in ids.chunks(WANT_STATEMENT_IDS) {
            let part: Vec<[u8; 32]> = part.iter().map(|id| id.0).collect();
            added += wanted::insert(self.postgres(), relay, at, &part).await?;
        }
        Ok(added)
    }
}

/// The highest `w` of the `batch` rows of collect, not the `w` of its newest row: the first epoch after a restart
/// is sealed with W 0 when the producer has sent no watermark yet (`chain::run`).
pub(crate) async fn w_ms(
    pg: &tokio_postgres::Client,
) -> Result<Option<i64>, tokio_postgres::Error> {
    pg.query_one(
        "SELECT (extract(epoch FROM max(w)) * 1000)::bigint FROM batch WHERE writer = 'collect'",
        &[],
    )
    .await
    .map(|r| r.get(0))
}

/// The collect lock of this process (`Store::collect_lock`), held by a task that takes it again after its connection
/// ends. Dropped, it is released.
#[must_use = "the collect lock is released when it drops"]
pub struct CollectLock {
    /// The connection that holds the lock; `None` while the lock is taken again, and after it is lost.
    held: watch::Receiver<Option<Arc<Client>>>,
    task: JoinHandle<Error>,
}

impl CollectLock {
    /// The session ids of this process, taken through the connection of the lock: no block of ids is taken while
    /// the lock is not held.
    pub fn ids(&self) -> LockIds {
        LockIds {
            held: self.held.clone(),
            block: SessionIds::default(),
        }
    }

    /// Ends when the lock is lost, with the cause: another process holds it (`CollectLocked`), or PostgreSQL gave no
    /// connection that holds it for 60 s. The process then exits 1 (docs/spec/collect.md#role). Once it has ended,
    /// it is not called again.
    pub async fn lost(&mut self) -> Error {
        match (&mut self.task).await {
            Ok(cause) => cause,
            Err(e) => match e.try_into_panic() {
                Ok(panic) => std::panic::resume_unwind(panic),
                // Cancelled: only `drop` aborts the task, and it cannot run while this borrow lives.
                Err(_) => Error::CollectLocked,
            },
        }
    }
}

impl Drop for CollectLock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The connection of a new holder of the lock: the task that drives it, which ends when the connection ends, and the
/// pid of its backend.
struct Holder {
    driver: JoinHandle<()>,
    pid: i32,
}

enum Take {
    Held(Arc<Client>, Holder),
    /// Another backend holds the lock: its pid, `None` when it was released between the two reads.
    By(Option<i32>),
}

/// Opens a connection and tries the collect lock on it.
async fn take(config: &tokio_postgres::Config) -> Result<Take, Error> {
    let at = "take the collect lock";
    let (client, connection) = config
        .connect(tokio_postgres::NoTls)
        .await
        .map_err(pg_error(at))?;
    let driver = tokio::spawn(async move {
        if let Err(e) = connection.await {
            tracing::warn!(error = %e, "collect lock connection ended");
        }
    });
    let row = client
        .query_one(
            "SELECT pg_try_advisory_lock($1), pg_backend_pid()",
            &[&COLLECT_LOCK],
        )
        .await
        .map_err(pg_error(at))?;
    if row.get(0) {
        return Ok(Take::Held(
            Arc::new(client),
            Holder {
                driver,
                pid: row.get(1),
            },
        ));
    }
    // A bigint advisory key is in `pg_locks` as two halves: `classid` the high one, `objid` the low one.
    let by = client
        .query_opt(
            "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
             AND ((classid::bigint << 32) | objid::bigint) = $1",
            &[&COLLECT_LOCK],
        )
        .await
        .map_err(pg_error(at))?;
    Ok(Take::By(by.map(|r| r.get(0))))
}

/// Sets the connection of the lock to `None` when the holding task ends or is aborted, so no `LockIds` keeps the
/// connection, and so the lock, open after that.
struct Clear(watch::Sender<Option<Arc<Client>>>);

impl Drop for Clear {
    fn drop(&mut self) {
        self.0.send_replace(None);
    }
}

/// Holds the lock: each time its connection ends, takes it again on a new one. Returns the cause when it cannot.
async fn hold(config: tokio_postgres::Config, mut holder: Holder, held: Clear) -> Error {
    loop {
        // An `Err` is a panic of the driver: the connection is gone all the same.
        let _ = (&mut holder.driver).await;
        held.0.send_replace(None);
        let (client, next) = match retake(&config, holder.pid).await {
            Ok(new) => new,
            Err(cause) => return cause,
        };
        holder = next;
        held.0.send_replace(Some(client));
        tracing::info!("the collect lock is held again, on a new connection");
    }
}

/// Takes the lock again, as soon as PostgreSQL lets it, for `RETAKE_WAIT`. `own` is the backend of the ended
/// connection: it can still hold the lock while it exits, so its hold is waited out, never read as another collect.
async fn retake(config: &tokio_postgres::Config, own: i32) -> Result<(Arc<Client>, Holder), Error> {
    let first = Instant::now();
    loop {
        let failed = match take(config).await {
            Ok(Take::Held(client, holder)) => return Ok((client, holder)),
            Ok(Take::By(Some(pid))) if pid != own => return Err(Error::CollectLocked),
            Ok(Take::By(_)) => None,
            Err(e) => Some(e),
        };
        if first.elapsed() >= RETAKE_WAIT {
            return Err(failed.unwrap_or(Error::CollectLocked));
        }
        if let Some(e) = failed {
            tracing::warn!(error = %e, "the collect lock is not held; collect takes it again");
        }
        tokio::time::sleep(RETAKE_RETRY).await;
    }
}

/// The session ids of the holder of the collect lock (`CollectLock::ids`).
pub struct LockIds {
    held: watch::Receiver<Option<Arc<Client>>>,
    block: SessionIds,
}

impl LockIds {
    /// The next id. A new block waits while the lock is taken again. `Err(CollectLocked)` once the lock is lost:
    /// `CollectLock::lost` gives the cause.
    pub async fn next(&mut self) -> Result<SessionId, Error> {
        // A connection that ended under a request: the block comes through the next one.
        let mut ended: Option<Arc<Client>> = None;
        while self.block.used() {
            let client = self
                .held
                .wait_for(|c| {
                    c.as_ref().is_some_and(|c| {
                        !c.is_closed() && !ended.as_ref().is_some_and(|e| Arc::ptr_eq(e, c))
                    })
                })
                .await
                .map_err(|_| Error::CollectLocked)?
                .clone();
            let Some(client) = client else { continue };
            match self.block.fill(&client).await {
                Ok(()) => {}
                Err(e) if client.is_closed() || session_ended(&e) => ended = Some(client),
                Err(e) => return Err(e),
            }
        }
        Ok(self.block.take())
    }
}

/// The error ends the session: the connection is closed, or PostgreSQL sent a FATAL error, which it sends before it
/// closes the connection (a terminated backend, a shutdown).
fn session_ended(e: &Error) -> bool {
    match e {
        Error::Postgres { source, .. } => {
            source.is_closed()
                || source
                    .as_db_error()
                    .is_some_and(|db| matches!(db.severity(), "FATAL" | "PANIC"))
        }
        _ => false,
    }
}

/// The session ids of one process: blocks of 1,000 from the sequence `session_id`. The value `n` of the sequence
/// gives the ids `1000 n` to `1000 n + 999`, so ids are never reused while the sequence only grows.
#[derive(Debug, Default)]
pub struct SessionIds {
    next: u64,
    end: u64,
}

impl SessionIds {
    pub async fn next(&mut self, store: &Store) -> Result<SessionId, Error> {
        if self.used() {
            self.fill(store.postgres()).await?;
        }
        Ok(self.take())
    }

    fn used(&self) -> bool {
        self.next == self.end
    }

    async fn fill(&mut self, pg: &Client) -> Result<(), Error> {
        let n: i64 = pg
            .query_one("SELECT nextval('session_id')", &[])
            .await
            .map_err(pg_error("take a block of session ids"))?
            .get(0);
        self.next = u64::try_from(n).unwrap_or(0).saturating_mul(SESSION_BLOCK);
        self.end = self.next.saturating_add(SESSION_BLOCK);
        Ok(())
    }

    fn take(&mut self) -> SessionId {
        let id = SessionId(self.next);
        self.next += 1;
        id
    }
}

/// The transaction of an epoch: its `batch` row with W, then the cursor positions and `pinned` times that moved, the
/// `wanted` rows whose bodies arrived (docs/spec/flow.md#epoch, step 5), and the insert day of each locator in
/// `skipped`, marked since the seal of the epoch. `sent` is the epoch and the transaction
/// id of the last transaction sent before this one. When that transaction is of this epoch and committed, its answer
/// was lost (or the epoch is sent again after its ack): nothing is written again. Any other `batch` row of this epoch
/// number, of another writer, makes the INSERT fail: it never confirms this epoch.
pub(crate) async fn commit_epoch(
    pg: &tokio_postgres::Client,
    ack: &Ack,
    epoch: &Epoch,
    skipped: &[Locator],
    sent: &mut Option<(u64, String)>,
) -> Result<(), Error> {
    let at = "epoch transaction";
    if let Some((number, xid)) = sent.as_ref()
        && *number == ack.epoch
    {
        let status: Option<String> = pg
            .query_one("SELECT pg_xact_status($1::text::xid8)", &[xid])
            .await
            .map_err(pg_error(at))?
            .get(0);
        if status.as_deref() == Some("committed") {
            return Ok(());
        }
    }
    pg.batch_execute("BEGIN; SET LOCAL statement_timeout = 5000")
        .await
        .map_err(pg_error(at))?;
    let number = i64::try_from(ack.epoch).unwrap_or(i64::MAX);
    let ins = i32::from(epoch.ins());
    let rows = i64::try_from(ack.rows).unwrap_or(i64::MAX);
    let chain_ms = i32::try_from(ack.chain_ms).unwrap_or(i32::MAX);
    let xid: String = pg
        .query_one(
            "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
             VALUES ($1, 'collect', timestamptz 'epoch' + $2::bigint * interval '1 millisecond', $3, $4, $5) \
             RETURNING pg_current_xact_id()::text",
            &[&number, &ack.w_ms, &ins, &rows, &chain_ms],
        )
        .await
        .map_err(pg_error(at))?
        .get(0);
    // Kept before COMMIT is sent: an answer lost after it must still find this transaction.
    *sent = Some((ack.epoch, xid));
    // One statement per column: a move writes only what it changes, and a cursor with no row gets one.
    let (mut pos, mut pinned, mut wanted) = (Moves::default(), Moves::default(), Vec::new());
    for (relay, stream, m) in epoch.cursors() {
        let key = relay_key(relay)?;
        if let Some(p) = m.pos {
            pos.push(key, stream, Some(p));
        }
        match m.pinned {
            Pinned::Keep => {}
            Pinned::Set(t) => pinned.push(key, stream, Some(t)),
            Pinned::Clear => pinned.push(key, stream, None),
        }
        wanted.extend(m.wanted.iter().map(|id| wanted::Key {
            id: id.0,
            relay: key,
        }));
    }
    for (column, moves) in [("pos", pos), ("pinned", pinned)] {
        if moves.relay.is_empty() {
            continue;
        }
        pg.execute(
            &format!(
                "INSERT INTO cursor (relay, stream, {column}) \
                 SELECT * FROM unnest($1::integer[], $2::text[], $3::bigint[]) \
                 ON CONFLICT (relay, stream) DO UPDATE SET {column} = EXCLUDED.{column}"
            ),
            &[&moves.relay, &moves.stream, &moves.value],
        )
        .await
        .map_err(pg_error(at))?;
    }
    if !wanted.is_empty() {
        wanted::delete_in(pg, &wanted).await?;
    }
    for &table in skipped {
        marked_day::mark(pg, table, ins, epoch.sealed_at()).await?;
    }
    pg.batch_execute("COMMIT").await.map_err(pg_error(at))
}

/// The cursor changes of one column, as the arrays of one `unnest`.
#[derive(Default)]
struct Moves {
    relay: Vec<i32>,
    stream: Vec<&'static str>,
    value: Vec<Option<i64>>,
}

impl Moves {
    fn push(&mut self, relay: i32, stream: Stream, value: Option<i64>) {
        self.relay.push(relay);
        self.stream.push(stream.as_str());
        self.value.push(value);
    }
}

fn relay_key(relay: RelayId) -> Result<i32, Error> {
    i32::try_from(relay.0).map_err(|_| Error::NoRelay { relay: relay.0 })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use super::*;
    use crate::testkit::TempDb;

    // Property: when the lock is taken again, a hold by the backend of the ended connection is waited out for the
    // whole RETAKE_WAIT, never read as another collect; a hold by any other backend is `CollectLocked` at once; a free
    // lock is taken at the first try. The tokio clock is paused after the setup. Source of truth: the pid of the test
    // connection that holds the lock (`pg_advisory_lock`), docs/spec/collect.md#role (60 s).
    #[tokio::test]
    async fn own_ended_backend_is_waited_out() {
        let db = TempDb::new().await;
        let pg = db.postgres();
        pg.execute("SELECT pg_advisory_lock($1)", &[&COLLECT_LOCK])
            .await
            .unwrap();
        let pid: i32 = pg
            .query_one("SELECT pg_backend_pid()", &[])
            .await
            .unwrap()
            .get(0);
        let config = &db.store().pg_config;
        tokio::time::pause();
        let first = Instant::now();
        assert!(matches!(
            retake(config, pid + 1).await,
            Err(Error::CollectLocked)
        ));
        assert_eq!(first.elapsed(), Duration::ZERO);
        assert!(matches!(
            retake(config, pid).await,
            Err(Error::CollectLocked)
        ));
        assert!(first.elapsed() >= RETAKE_WAIT);
        pg.execute("SELECT pg_advisory_unlock($1)", &[&COLLECT_LOCK])
            .await
            .unwrap();
        let second = Instant::now();
        let (_client, holder) = retake(config, pid).await.unwrap();
        assert_eq!(second.elapsed(), Duration::ZERO);
        assert_ne!(holder.pid, pid);
    }
}
