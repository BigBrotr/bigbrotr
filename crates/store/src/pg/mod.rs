//! The coordination rows in PostgreSQL (docs/spec/data.md#postgresql): the collect lock, the registry row of a
//! relay, the session ids, the cursors and the transaction of an epoch. `rows` holds the row functions of lane
//! store-schema.

pub mod rows;

use std::time::SystemTime;

use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{EventId, RelayId, SessionId};

use crate::writer::{Ack, Epoch, Pinned, Stream};
use crate::{Error, Store, pg_error};
use rows::marked_day::{self, Locator};
use rows::wanted;

/// "bbcollec": the advisory lock of the one collect of a database (docs/spec/data.md#postgresql).
const COLLECT_LOCK: i64 = 0x6262_636f_6c6c_6563;
/// The session ids of one `nextval('session_id')` (docs/spec/collect.md#sessions).
const SESSION_BLOCK: u64 = 1_000;
/// The need ids of one INSERT of `Store::want`: 360 kB of parameters. A session brings up to 1,000,000
/// (`net::neg::SET_MAX`), and one statement of them would hold the one connection of the store for seconds.
const WANT_STATEMENT_IDS: usize = 10_000;

impl Store {
    /// Takes the collect lock on the connection of this store, which keeps it until the store is dropped.
    /// `Err(CollectLocked)` when another process holds it: collect exits 1 (docs/spec/collect.md#role).
    pub async fn collect_lock(&self) -> Result<(), Error> {
        let taken: bool = self
            .postgres()
            .query_one("SELECT pg_try_advisory_lock($1)", &[&COLLECT_LOCK])
            .await
            .map_err(pg_error("take the collect lock"))?
            .get(0);
        if taken {
            Ok(())
        } else {
            Err(Error::CollectLocked)
        }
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

/// The session ids of one process: blocks of 1,000 from the sequence `session_id`. The value `n` of the sequence
/// gives the ids `1000 n` to `1000 n + 999`, so ids are never reused while the sequence only grows.
#[derive(Debug, Default)]
pub struct SessionIds {
    next: u64,
    end: u64,
}

impl SessionIds {
    pub async fn next(&mut self, store: &Store) -> Result<SessionId, Error> {
        if self.next == self.end {
            let n: i64 = store
                .postgres()
                .query_one("SELECT nextval('session_id')", &[])
                .await
                .map_err(pg_error("take a block of session ids"))?
                .get(0);
            self.next = u64::try_from(n).unwrap_or(0).saturating_mul(SESSION_BLOCK);
            self.end = self.next.saturating_add(SESSION_BLOCK);
        }
        let id = SessionId(self.next);
        self.next += 1;
        Ok(id)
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
