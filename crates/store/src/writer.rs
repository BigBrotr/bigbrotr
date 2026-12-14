//! The writer: the only code that inserts into `events` and `sightings` (docs/spec/code.md#interfaces). An epoch
//! holds the rows of about 2 s; `Writer::commit` writes it through both engines in the fixed order of
//! docs/spec/flow.md#epoch, and acknowledges it only after the PostgreSQL transaction (docs/spec/data.md#write-chain).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use bigbrotr_core::session::Status;
use bigbrotr_core::verify::Admitted;
use bigbrotr_core::{Access, EventId, Level, Method, RelayId, SessionId};
use serde::{Serialize, Serializer};
use tracing::Instrument;

use crate::dedupe::Seen;
use crate::{Error, ch_error, pg, pg_error};

/// An epoch is sealed at 128 MB of `events` rows (docs/spec/flow.md#epoch).
const EPOCH_BYTES: usize = 128_000_000;
/// Or at 1,000,000 rows in one buffer.
const EPOCH_ROWS: usize = 1_000_000;
/// The PostgreSQL transaction of an epoch that does not answer in this time does not confirm it.
const PG_TIMEOUT: Duration = Duration::from_secs(5);
const DAY_MS: i64 = 86_400_000;

/// The rows of one epoch. Only the `push` methods add rows; only store makes an epoch (`chain::run`, the test kit),
/// because its number, its seal time and its W decide the `batch` row and the `ins` of every row.
#[derive(Clone, Debug)]
pub struct Epoch {
    number: u64,
    /// W, the `w` of its `batch` row: the receive time up to which the producer had sent every live row when the
    /// epoch was sealed (docs/spec/collect.md, terms).
    w_ms: i64,
    ins: u16,
    /// One body row per id: the first copy of the epoch brings it.
    bodies: Vec<EventRow>,
    body_ids: HashSet<[u8; 32]>,
    body_bytes: usize,
    /// One row per sighting key of this installation; a later copy of the same key keeps the earliest time.
    sightings: HashMap<([u8; 32], u32, i8), SightingRow>,
    sessions: Vec<SessionRecord>,
    /// The last move of each cursor in this epoch.
    cursors: BTreeMap<(RelayId, Stream), i64>,
}

impl Epoch {
    /// An open epoch; `seal` sets its seal time.
    pub(crate) fn new(number: u64) -> Epoch {
        Epoch {
            number,
            w_ms: 0,
            ins: 0,
            bodies: Vec::new(),
            body_ids: HashSet::new(),
            body_bytes: 0,
            sightings: HashMap::new(),
            sessions: Vec::new(),
            cursors: BTreeMap::new(),
        }
    }

    pub fn number(&self) -> u64 {
        self.number
    }

    /// An admitted copy: its body when the dedupe map does not know the id and the epoch has no body of it yet,
    /// and its sighting.
    pub fn push(&mut self, a: Admitted, seen: Seen) {
        let Some(level) = level_value(a.level()) else {
            return;
        };
        let e = a.event();
        if !matches!(seen, Seen::Known { .. }) && self.body_ids.insert(e.id.0) {
            let (sig, tags, content) = match a.level() {
                Level::Full => (e.sig, e.tags.clone(), e.content.clone()),
                Level::Lean => (e.sig, e.tags.clone(), String::new()),
                Level::Meta | Level::Skip => ([0; 64], Vec::new(), String::new()),
            };
            let tag_bytes: usize = tags.iter().flatten().map(String::len).sum();
            self.body_bytes += 200 + content.len() + tag_bytes;
            self.bodies.push(EventRow {
                kind: e.kind.0,
                pubkey: e.pubkey.0,
                created_at: e.created_at,
                id: e.id.0,
                sig,
                tags,
                content,
                content_len: u32::try_from(e.content.len()).unwrap_or(u32::MAX),
                level,
                ins: self.ins,
            });
        }
        let method = sighting_method(a.method());
        let row = SightingRow {
            created_at: e.created_at,
            id: e.id.0,
            relay: a.relay().0,
            method,
            src: 0,
            first_seen: a.recv_ms(),
            ins: self.ins,
            kind: e.kind.0,
        };
        self.sightings
            .entry((e.id.0, a.relay().0, method))
            .and_modify(|s| s.first_seen = s.first_seen.min(row.first_seen))
            .or_insert(row);
    }

    /// The open row or the final row of a session.
    pub fn push_session(&mut self, s: SessionRow) {
        self.sessions.push(SessionRecord::from(s));
    }

    /// A cursor position; a later move of the same cursor in this epoch replaces it.
    pub fn push_cursor(&mut self, c: CursorMove) {
        self.cursors.insert((c.relay, c.stream), c.pos);
    }

    /// The epoch must be sealed: 128 MB of `events` rows, or 1,000,000 rows in one buffer.
    pub(crate) fn full(&self) -> bool {
        self.body_bytes >= EPOCH_BYTES
            || self.bodies.len() >= EPOCH_ROWS
            || self.sightings.len() >= EPOCH_ROWS
            || self.sessions.len() >= EPOCH_ROWS
    }

    /// Sets the `ins` of every row, the UTC day of the seal time `at_ms` whenever the commit runs, and W. W is not the
    /// seal time: a row received before the seal can still be on its way to the epoch.
    pub(crate) fn seal(&mut self, at_ms: i64, w_ms: i64) {
        self.w_ms = w_ms;
        self.ins = day(at_ms);
        for b in &mut self.bodies {
            b.ins = self.ins;
        }
        for s in self.sightings.values_mut() {
            s.ins = self.ins;
        }
    }

    /// The insert day of every row of this epoch.
    pub(crate) fn ins(&self) -> u16 {
        self.ins
    }

    fn rows(&self) -> u64 {
        u64::try_from(self.bodies.len() + self.sightings.len() + self.sessions.len())
            .unwrap_or(u64::MAX)
    }

    /// The relays that the rows of this epoch cite: each needs its `relays` copy before them.
    fn relays(&self) -> HashSet<u32> {
        let sightings = self.sightings.values().map(|s| s.relay);
        sightings
            .chain(self.sessions.iter().map(|s| s.relay))
            .collect()
    }

    pub(crate) fn cursors(&self) -> impl Iterator<Item = (RelayId, Stream, i64)> + '_ {
        self.cursors.iter().map(|(&(r, s), &pos)| (r, s, pos))
    }
}

/// The open row (`status = Open`, `ended_ms = 0`) or the final row of a session (docs/spec/data.md#sessions).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRow {
    pub id: SessionId,
    pub relay: RelayId,
    pub access: Access,
    pub method: SessionMethod,
    /// The filter as JSON (docs/spec/collect.md#sessions).
    pub filter: String,
    pub t_from: u64,
    pub t_to: u64,
    pub started_ms: i64,
    pub ended_ms: i64,
    pub found: u64,
    pub missing: u64,
    pub remote_ids: u64,
    pub bytes: u64,
    pub messages: u64,
    pub pages: u32,
    /// Copies not stored, by reason.
    pub rejected: Vec<(String, u32)>,
    /// Up to 100 ids announced and never served.
    pub unserved: Vec<EventId>,
    /// `wss` with a valid chain.
    pub tls: bool,
    pub status: Status,
}

/// The methods of a session: an import writes no session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SessionMethod {
    Live,
    Req,
    Neg,
}

/// The two cursors of a relay (docs/spec/data.md#postgresql).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Stream {
    Live,
    History,
}

impl Stream {
    pub fn as_str(self) -> &'static str {
        match self {
            Stream::Live => "live",
            Stream::History => "history",
        }
    }
}

/// A cursor position that moves in the transaction of the epoch: `created_at` reached (history) or receive time
/// (live).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorMove {
    pub relay: RelayId,
    pub stream: Stream,
    pub pos: i64,
}

/// An acknowledged epoch: every row of it is on disk and its `batch` row and cursors are committed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ack {
    pub epoch: u64,
    /// W of the epoch, in milliseconds.
    pub w_ms: i64,
    pub rows: u64,
    pub chain_ms: u32,
}

/// The writer of one process: a ClickHouse client and a PostgreSQL connection of its own.
pub struct Writer {
    ch: clickhouse::Client,
    pg_config: tokio_postgres::Config,
    /// None after a failed or timed-out transaction: the next one opens a new connection.
    pg: Option<tokio_postgres::Client>,
    /// The relays that have their `relays` copy.
    copied: HashSet<u32>,
    /// The epoch whose ClickHouse steps are acknowledged and whose transaction is not: its retry runs only the
    /// transaction. An epoch number names one epoch.
    written: Option<u64>,
    /// The epoch and the PostgreSQL transaction id of the last epoch transaction this writer sent. A retry asks
    /// PostgreSQL whether that transaction committed, so a lost answer is never taken for the `batch` row of another
    /// writer with the same epoch number.
    sent: Option<(u64, String)>,
    next_epoch: u64,
}

impl Writer {
    pub(crate) async fn open(
        ch: clickhouse::Client,
        pg_config: tokio_postgres::Config,
    ) -> Result<Writer, Error> {
        // Each insert is acknowledged after its part is on disk, never from a buffer (docs/spec/flow.md#epoch).
        let ch = ch.with_setting("async_insert", "0");
        let copied: Vec<u32> = ch
            .query("SELECT DISTINCT id FROM relays")
            .fetch_all()
            .await
            .map_err(ch_error("read the relays copies"))?;
        let mut w = Writer {
            ch,
            pg_config,
            pg: None,
            copied: copied.into_iter().collect(),
            written: None,
            sent: None,
            next_epoch: 1,
        };
        let last: i64 = connection(&mut w.pg, &w.pg_config)
            .await?
            .query_one("SELECT coalesce(max(epoch), 0) FROM batch", &[])
            .await
            .map_err(pg_error("read the last epoch"))?
            .get(0);
        w.next_epoch = u64::try_from(last).unwrap_or(0) + 1;
        Ok(w)
    }

    /// The number of the next epoch: one above the last `batch` row when the writer opened.
    pub(crate) fn next_epoch(&self) -> u64 {
        self.next_epoch
    }

    /// relays -> events (one INSERT per month partition) -> sightings, id_index and tags in parallel -> sessions,
    /// each step acknowledged before the next; then the `batch` row and the cursors in one PostgreSQL transaction.
    /// `Err` means nothing was acknowledged: the same epoch can be sent again, and its rows merge by key.
    pub async fn commit(&mut self, epoch: &Epoch) -> Result<Ack, Error> {
        let span = tracing::info_span!("epoch", id = epoch.number);
        self.commit_steps(epoch).instrument(span).await
    }

    async fn commit_steps(&mut self, epoch: &Epoch) -> Result<Ack, Error> {
        let start = Instant::now();
        if self.written != Some(epoch.number) {
            self.written = None;
            self.copy_relays(epoch).await?;
            self.insert_events(epoch).await?;
            let (sightings, id_index, tags) = tokio::join!(
                self.insert_sightings(epoch),
                self.insert_id_index(epoch),
                self.insert_tags(epoch)
            );
            sightings?;
            id_index?;
            tags?;
            self.insert_sessions(epoch).await?;
            self.written = Some(epoch.number);
        }
        let chain_ms = u32::try_from(start.elapsed().as_millis()).unwrap_or(u32::MAX);
        let ack = Ack {
            epoch: epoch.number,
            w_ms: epoch.w_ms,
            rows: epoch.rows(),
            chain_ms,
        };
        let client = connection(&mut self.pg, &self.pg_config).await?;
        let done = tokio::time::timeout(
            PG_TIMEOUT,
            pg::commit_epoch(client, &ack, epoch, &mut self.sent),
        )
        .await;
        match done {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                // A failed transaction or a lost backend: the retry opens a new connection, and the close of this
                // one ends a transaction that is still open.
                self.pg = None;
                return Err(pg_error("epoch transaction")(e));
            }
            Err(_) => {
                self.pg = None;
                return Err(Error::Timeout {
                    at: "epoch transaction".to_owned(),
                });
            }
        }
        self.written = None;
        // After the transaction: a line names only an epoch with its `batch` row (docs/spec/code.md#logs).
        tracing::debug!(
            rows = ack.rows,
            chain_ms = ack.chain_ms,
            "epoch acknowledged"
        );
        Ok(ack)
    }

    /// Closes every `open` session at W (`Store::w_ms`), 0 before any epoch, as `interrupted`: after an unclean
    /// stop nothing confirms what they read after W (docs/spec/collect.md#start-stop-crash). A `req` or `neg`
    /// session then covers nothing; a live one covers `[started, W)`. Returns the number of sessions closed.
    pub async fn close_open_sessions(&mut self) -> Result<u64, Error> {
        let w = pg::w_ms(connection(&mut self.pg, &self.pg_config).await?)
            .await
            .map_err(pg_error("read W"))?
            .unwrap_or(0);
        let open: u64 = self
            .ch
            .query("SELECT count() FROM sessions FINAL WHERE status = 'open'")
            .fetch_one()
            .await
            .map_err(ch_error("count the open sessions"))?;
        if open == 0 {
            return Ok(0);
        }
        // The final row wins the merge by `ended`; at least `started`, so it never covers time before it.
        self.ch
            .query(
                "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, found, \
                 missing, remote_ids, bytes, messages, pages, rejected, unserved, tls, status) \
                 SELECT id, relay, access, method, filter, if(method = 'live', t_from, t_to), t_to, started, \
                 greatest(started, fromUnixTimestamp64Milli(?)), found, missing, remote_ids, bytes, messages, \
                 pages, rejected, unserved, tls, 'interrupted' \
                 FROM sessions FINAL WHERE status = 'open'",
            )
            .bind(w)
            .execute()
            .await
            .map_err(ch_error("close the open sessions"))?;
        Ok(open)
    }

    /// Step 1: the copy of each relay that the epoch cites and that has none yet, from the registry.
    async fn copy_relays(&mut self, epoch: &Epoch) -> Result<(), Error> {
        let mut missing: Vec<u32> = epoch.relays().difference(&self.copied).copied().collect();
        if missing.is_empty() {
            return Ok(());
        }
        missing.sort_unstable();
        let ids: Vec<i32> = missing
            .iter()
            .filter_map(|r| i32::try_from(*r).ok())
            .collect();
        let rows = connection(&mut self.pg, &self.pg_config)
            .await?
            .query(
                "SELECT r.id, r.url, r.network, coalesce(r.host, 0), r.norm_version, r.secret_path, \
                 (extract(epoch FROM r.discovered_at) * 1000)::bigint, r.discovered_source \
                 FROM relay r WHERE r.id = ANY($1) ORDER BY r.id",
                &[&ids],
            )
            .await
            .map_err(pg_error("read the registry rows of new relays"))?;
        let copies: Vec<RelayRow> = rows
            .iter()
            .map(|r| RelayRow {
                id: u32::try_from(r.get::<_, i32>(0)).unwrap_or(0),
                url: r.get(1),
                network: network_value(r.get(2)),
                host: u32::try_from(r.get::<_, i32>(3)).unwrap_or(0),
                norm_version: u8::try_from(r.get::<_, i16>(4)).unwrap_or(0),
                secret_path: u8::from(r.get::<_, bool>(5)),
                discovered_at: r.get(6),
                discovered_source: r.get(7),
            })
            .collect();
        if let Some(&relay) = missing.iter().find(|m| !copies.iter().any(|c| c.id == **m)) {
            return Err(Error::NoRelay { relay });
        }
        let mut insert = self
            .ch
            .insert::<RelayRow>("relays")
            .await
            .map_err(ch_error("insert relays"))?;
        for c in &copies {
            insert.write(c).await.map_err(ch_error("insert relays"))?;
        }
        insert.end().await.map_err(ch_error("insert relays"))?;
        self.copied.extend(missing);
        Ok(())
    }

    /// Step 2: the bodies, one INSERT per month partition, so each insert makes one part.
    async fn insert_events(&self, epoch: &Epoch) -> Result<(), Error> {
        let mut months: BTreeMap<u32, Vec<&EventRow>> = BTreeMap::new();
        for b in &epoch.bodies {
            months.entry(partition(b.created_at)).or_default().push(b);
        }
        for (month, rows) in months {
            let at = format!("insert events of partition {month}");
            let mut insert = self
                .ch
                .insert::<EventRow>("events")
                .await
                .map_err(ch_error(at.clone()))?;
            for r in rows {
                insert.write(r).await.map_err(ch_error(at.clone()))?;
            }
            insert.end().await.map_err(ch_error(at))?;
        }
        Ok(())
    }

    async fn insert_sightings(&self, epoch: &Epoch) -> Result<(), Error> {
        insert_all(&self.ch, "sightings", epoch.sightings.values()).await
    }

    /// The locator of each body row (docs/spec/data.md#locators): every level.
    async fn insert_id_index(&self, epoch: &Epoch) -> Result<(), Error> {
        let rows: Vec<IdIndexRow> = epoch
            .bodies
            .iter()
            .map(|b| IdIndexRow {
                id8: prefix(&b.id),
                created_at: b.created_at,
                kind: b.kind,
                pk4: prefix(&b.pubkey),
            })
            .collect();
        insert_all(&self.ch, "id_index", rows.iter()).await
    }

    /// The single-letter tags with a value of each body row; a `meta` row has no tags.
    async fn insert_tags(&self, epoch: &Epoch) -> Result<(), Error> {
        let rows: Vec<TagRow> = epoch
            .bodies
            .iter()
            .flat_map(|b| {
                b.tags.iter().filter_map(move |t| match t.as_slice() {
                    [name, value, ..] if is_single_letter(name) => Some(TagRow {
                        name: [name.as_bytes()[0]],
                        value: value.clone(),
                        created_at: b.created_at,
                        kind: b.kind,
                        pk4: prefix(&b.pubkey),
                        id4: prefix(&b.id),
                        ins: b.ins,
                    }),
                    _ => None,
                })
            })
            .collect();
        insert_all(&self.ch, "tags", rows.iter()).await
    }

    async fn insert_sessions(&self, epoch: &Epoch) -> Result<(), Error> {
        insert_all(&self.ch, "sessions", epoch.sessions.iter()).await
    }
}

/// The connection of the writer in `slot`, opened again when it closed or timed out. A function of the two fields,
/// not of the writer, so the epoch transaction can borrow the connection and `Writer::sent` at once.
async fn connection<'a>(
    slot: &'a mut Option<tokio_postgres::Client>,
    config: &tokio_postgres::Config,
) -> Result<&'a mut tokio_postgres::Client, Error> {
    let client = match slot.take() {
        Some(c) if !c.is_closed() => c,
        _ => {
            let (client, connection) = config
                .connect(tokio_postgres::NoTls)
                .await
                .map_err(pg_error("connect the writer"))?;
            tokio::spawn(async move {
                if let Err(e) = connection.await {
                    tracing::warn!(error = %e, "writer postgres connection ended");
                }
            });
            client
        }
    };
    Ok(slot.insert(client))
}

/// One INSERT of all `rows` into `table`; none when there is no row.
async fn insert_all<'a, T: clickhouse::RowOwned + clickhouse::RowWrite>(
    ch: &clickhouse::Client,
    table: &str,
    rows: impl Iterator<Item = &'a T>,
) -> Result<(), Error> {
    let mut rows = rows.peekable();
    if rows.peek().is_none() {
        return Ok(());
    }
    let at = format!("insert {table}");
    let mut insert = ch.insert::<T>(table).await.map_err(ch_error(at.clone()))?;
    for r in rows {
        insert.write(r).await.map_err(ch_error(at.clone()))?;
    }
    insert.end().await.map_err(ch_error(at))
}

#[derive(Clone, Debug, clickhouse::Row, Serialize)]
struct EventRow {
    kind: u16,
    pubkey: [u8; 32],
    created_at: u64,
    id: [u8; 32],
    #[serde(serialize_with = "fixed")]
    sig: [u8; 64],
    tags: Vec<Vec<String>>,
    content: String,
    content_len: u32,
    level: i8,
    ins: u16,
}

#[derive(Clone, Debug, clickhouse::Row, Serialize)]
struct SightingRow {
    created_at: u64,
    id: [u8; 32],
    relay: u32,
    method: i8,
    src: u16,
    first_seen: i64,
    ins: u16,
    kind: u16,
}

#[derive(Clone, Debug, clickhouse::Row, Serialize)]
struct SessionRecord {
    id: u64,
    relay: u32,
    access: i8,
    method: i8,
    filter: String,
    t_from: u64,
    t_to: u64,
    started: i64,
    ended: i64,
    found: u64,
    missing: u64,
    remote_ids: u64,
    bytes: u64,
    messages: u64,
    pages: u32,
    rejected: Vec<(String, u32)>,
    unserved: Vec<[u8; 32]>,
    tls: i8,
    status: i8,
}

impl From<SessionRow> for SessionRecord {
    fn from(s: SessionRow) -> SessionRecord {
        SessionRecord {
            id: s.id.0,
            relay: s.relay.0,
            access: match s.access {
                Access::Anon => 1,
                Access::Auth => 2,
            },
            method: match s.method {
                SessionMethod::Live => 1,
                SessionMethod::Req => 2,
                SessionMethod::Neg => 3,
            },
            filter: s.filter,
            t_from: s.t_from,
            t_to: s.t_to,
            started: s.started_ms,
            ended: s.ended_ms,
            found: s.found,
            missing: s.missing,
            remote_ids: s.remote_ids,
            bytes: s.bytes,
            messages: s.messages,
            pages: s.pages,
            rejected: s.rejected,
            unserved: s.unserved.into_iter().map(|id| id.0).collect(),
            tls: i8::from(s.tls),
            // The eleven stored numbers are 0 to 10.
            status: i8::try_from(u8::from(s.status)).unwrap_or(i8::MAX),
        }
    }
}

#[derive(Clone, Debug, clickhouse::Row, Serialize)]
struct RelayRow {
    id: u32,
    url: String,
    network: i8,
    host: u32,
    norm_version: u8,
    secret_path: u8,
    discovered_at: i64,
    discovered_source: String,
}

#[derive(Clone, Debug, clickhouse::Row, Serialize)]
struct IdIndexRow {
    id8: [u8; 8],
    created_at: u64,
    kind: u16,
    pk4: [u8; 4],
}

#[derive(Clone, Debug, clickhouse::Row, Serialize)]
struct TagRow {
    name: [u8; 1],
    value: String,
    created_at: u64,
    kind: u16,
    pk4: [u8; 4],
    id4: [u8; 4],
    ins: u16,
}

/// A `FixedString(N)` is a tuple of N bytes for the RowBinary serializer; serde derives it only up to 32 bytes.
fn fixed<S: Serializer, const N: usize>(bytes: &[u8; N], s: S) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeTuple;
    let mut t = s.serialize_tuple(N)?;
    for b in bytes {
        t.serialize_element(b)?;
    }
    t.end()
}

fn prefix<const N: usize>(bytes: &[u8; 32]) -> [u8; N] {
    let mut out = [0; N];
    out.copy_from_slice(&bytes[..N]);
    out
}

/// NIP-01 indexes the tags whose name is one letter, a to z or A to Z.
fn is_single_letter(name: &str) -> bool {
    name.len() == 1 && name.as_bytes()[0].is_ascii_alphabetic()
}

/// The stored number of a level: meta 10, lean 20, full 30; `skip` stores nothing.
fn level_value(level: Level) -> Option<i8> {
    match level {
        Level::Full => Some(30),
        Level::Lean => Some(20),
        Level::Meta => Some(10),
        Level::Skip => None,
    }
}

/// The `method` of a sighting. Access `auth` (the `*_auth` values) comes with AUTH (v0.5).
fn sighting_method(m: Method) -> i8 {
    match m {
        Method::Live => 1,
        Method::Req => 2,
        Method::Neg => 3,
        Method::Import => 4,
    }
}

fn network_value(network: &str) -> i8 {
    match network {
        "clearnet" => 1,
        "tor" => 2,
        "i2p" => 3,
        "loki" => 4,
        _ => 5,
    }
}

/// `ins`: the days since 1970-01-01, UTC, of a time in milliseconds.
fn day(ms: i64) -> u16 {
    u16::try_from(ms.div_euclid(DAY_MS).clamp(0, i64::from(u16::MAX))).unwrap_or(u16::MAX)
}

/// The partition of `events` and `sightings`: `mon(created_at)` of docs/spec/data.md#conventions.
fn partition(created_at: u64) -> u32 {
    if created_at < 1_577_836_800 {
        return 0;
    }
    if created_at >= 2_208_988_800 {
        return 1;
    }
    // Days to the civil date (H. Hinnant, "chrono-Compatible Low-Level Date Algorithms").
    let z = created_at / 86_400 + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    u32::try_from(year * 100 + month).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use proptest::prelude::*;

    use crate::testkit::TempDb;

    // Property: `partition` gives the partition of the events DDL for every created_at, the two overflow values and
    // the month edges included. Source of truth: the PARTITION BY expression of migrations/clickhouse/0001_record.sql,
    // run by ClickHouse.
    #[tokio::test]
    async fn partition_equals_the_ddl() {
        let db = TempDb::new().await;
        let mut values: Vec<u64> = vec![
            0,
            1_577_836_799,
            1_577_836_800,
            1_582_934_400, // 2020-02-29
            1_583_020_799,
            1_583_020_800,
            1_700_000_000,
            2_208_988_799,
            2_208_988_800,
            u64::MAX,
        ];
        let mut runner = proptest::test_runner::TestRunner::deterministic();
        let any = (1_500_000_000u64..2_300_000_000).boxed();
        values.extend((0..2_000).map(|_| any.new_tree(&mut runner).unwrap().current()));
        let ddl: Vec<u32> = db
            .clickhouse()
            .query(
                "SELECT arrayMap(c -> toUInt32(multiIf(c < 1577836800, 0, c >= 2208988800, 1, \
                 toYYYYMM(toDateTime(least(c, 4294967295))))), ?)",
            )
            .bind(&values)
            .fetch_one()
            .await
            .unwrap();
        let ours: Vec<u32> = values.iter().map(|&c| super::partition(c)).collect();
        assert_eq!(ours, ddl);
    }

    // Property: `day` is the UTC day number of a time in milliseconds, also at the last millisecond of a day.
    // Source of truth: ClickHouse toDate in UTC.
    #[tokio::test]
    async fn day_is_the_utc_day() {
        let db = TempDb::new().await;
        let times: Vec<i64> = vec![
            0,
            86_399_999,
            86_400_000,
            1_796_860_799_900,
            1_796_860_800_000,
        ];
        let ch: Vec<u16> = db
            .clickhouse()
            .query("SELECT arrayMap(t -> toUInt16(toDate(fromUnixTimestamp64Milli(t, 'UTC'))), ?)")
            .bind(&times)
            .fetch_one()
            .await
            .unwrap();
        let ours: Vec<u16> = times.iter().map(|&t| super::day(t)).collect();
        assert_eq!(ours, ch);
    }
}
