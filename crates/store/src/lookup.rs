//! The key reads of v0.3 behind `bigbrotr event` (docs/spec/code.md#interfaces, docs/spec/api.md#query-core): one
//! event, its sightings and its presence words, read from the `bb.*` lookup views and the keys of the record as the
//! ClickHouse user of the store, `reader` for the CLI. From v0.4 `query` calls the same functions. The views give the
//! words and their proofs (`bb.presence`, `bb.presence_of`, `bb.sightings_of`); this module counts them and fills
//! the documents of `core::doc`, and adds no rule of presence of its own.

mod event;
mod page;

use std::fmt;

use bigbrotr_core::EventId;
use bigbrotr_core::doc::{Sighting, SightingsDoc};
use bigbrotr_core::nip19::Input;
use bigbrotr_core::url::RelayUrl;
use serde::Deserialize;

use crate::migrations::Target;
use crate::pg::Again;
use crate::pg::rows::marked_day::{self, Locator};
use crate::{Error, Store, ch_error};

pub use event::{Found, Plan};
pub use page::Word;

/// Why a lookup gives no document. Exit codes of docs/spec/cli.md#exit-codes.
#[derive(Debug)]
pub enum LookupError {
    /// No stored event, and the id index is complete (`404 not-found`).
    NotFound,
    /// No stored event while an insert day of `id_index` is marked for rebuild: the record may hold the event
    /// (`503 index-incomplete`, docs/spec/api.md#read-paths).
    IndexIncomplete,
    /// An author reference (`npub1…`, `nprofile1…`) where an event is asked.
    NotAnEvent,
    /// The relay of a presence question is not in the registry.
    NoRelay,
    /// A cursor that no page of this event and word gave.
    Cursor,
    /// A view gave a row outside its documented words: a bug of the view, never an answer.
    Row { view: &'static str, detail: String },
    Store(Error),
}

impl LookupError {
    pub fn exit_code(&self) -> u8 {
        match self {
            LookupError::NotFound | LookupError::NoRelay => 4,
            LookupError::IndexIncomplete | LookupError::Row { .. } => 1,
            LookupError::NotAnEvent | LookupError::Cursor => 2,
            LookupError::Store(e) => e.exit_code(),
        }
    }
}

impl From<Error> for LookupError {
    fn from(e: Error) -> LookupError {
        LookupError::Store(e)
    }
}

impl fmt::Display for LookupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LookupError::NotFound => f.write_str("not found: no event with this id in the record"),
            LookupError::IndexIncomplete => f.write_str(
                "cannot answer now: an insert day of the id index is marked for rebuild, so the record may hold \
                 this event",
            ),
            LookupError::NotAnEvent => f.write_str("an author reference names no event"),
            LookupError::NoRelay => f.write_str("not found: no relay with this URL in the registry"),
            LookupError::Cursor => f.write_str("the cursor is not one of this list"),
            LookupError::Row { view, detail } => write!(f, "{view} gave a row outside its words: {detail}"),
            LookupError::Store(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for LookupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            LookupError::Store(e) => Some(e),
            _ => None,
        }
    }
}

/// One event with its presence summary at `at_ms` (default: `as_of`, the W of the newest `batch` row of collect).
/// An id goes through `bb.event_by_id`; an address gives the current version of its coordinate
/// (docs/spec/data.md#current-state, future rule included).
pub async fn event(
    store: &Store,
    input: &Input,
    at_ms: Option<i64>,
) -> Result<Found, LookupError> {
    let reads = Reads::of(store).await?;
    let at_ms = reads.at(at_ms).await?;
    let (body, plan) = match input {
        Input::Event(id) | Input::Hex(id) => (reads.by_id(id).await?, Plan::IdIndex),
        Input::Address(c) => (reads.current(c).await?, Plan::Address),
        Input::Author(_) => return Err(LookupError::NotAnEvent),
    };
    Ok(Found {
        doc: reads.document(body, at_ms, true).await?,
        plan,
    })
}

/// The slow door of `event --scan --since D` (docs/spec/cli.md#event): reads `events` by `created_at` from `since`
/// (Unix seconds), with no `id_index`, so it answers while the id index is rebuilt. The sightings, the presence and
/// the write relays read through `id_index` (the lookup views), so they are `null` in its document.
pub async fn event_scan(
    store: &Store,
    id: &EventId,
    since: u64,
    at_ms: Option<i64>,
) -> Result<Found, LookupError> {
    let reads = Reads::of(store).await?;
    let at_ms = reads.at(at_ms).await?;
    let body = reads.scan(id, since).await?;
    Ok(Found {
        doc: reads.document(body, at_ms, false).await?,
        plan: Plan::Scan,
    })
}

/// The page of the collected relays of the event `id` whose word at `at_ms` is `word` (docs/spec/api.md#res-sightings),
/// at most `limit` items after the cursor `after`, a `next` of an earlier page.
pub async fn sightings(
    store: &Store,
    id: &EventId,
    at_ms: Option<i64>,
    word: Word,
    limit: usize,
    after: Option<&str>,
) -> Result<SightingsDoc, LookupError> {
    let reads = Reads::of(store).await?;
    let at_ms = reads.at(at_ms).await?;
    let body = reads.by_id(id).await?;
    page::sightings(&reads, &body, at_ms, word, limit, after).await
}

/// The presence of the event `id` on the relay `relay` (any address of it: the relay map gives its canonical relay)
/// at `at_ms`: the item that the page of its word gives that relay, from `bb.presence`.
pub async fn presence(
    store: &Store,
    id: &EventId,
    relay: &RelayUrl,
    at_ms: Option<i64>,
) -> Result<Sighting, LookupError> {
    let reads = Reads::of(store).await?;
    let at_ms = reads.at(at_ms).await?;
    let body = reads.by_id(id).await?;
    page::one(&reads, &body, relay, at_ms).await
}

/// A body as `bb.event_by_id` gives it.
#[derive(Clone, Debug, clickhouse::Row, Deserialize)]
struct Body {
    id: String,
    pubkey: String,
    kind: u16,
    created_at: u64,
    tags: Vec<Vec<String>>,
    content: Option<String>,
    sig: Option<String>,
    level: String,
    ins: u16,
}

/// The columns of `Body`, as every view of a body names them.
const BODY: &str = "id, pubkey, kind, created_at, tags, content, sig, toString(level) AS level, ins";

/// The reads of one lookup, in the database of the store: its views are `bb.*`, or `<database>.bb_*` in a test
/// database (`migrations::Target::statement`).
struct Reads<'s> {
    store: &'s Store,
    target: Target,
}

impl<'s> Reads<'s> {
    async fn of(store: &'s Store) -> Result<Reads<'s>, Error> {
        let database: String = store
            .clickhouse()
            .query("SELECT currentDatabase()")
            .fetch_one()
            .await
            .map_err(ch_error("read the database name"))?;
        Ok(Reads {
            store,
            target: Target {
                database,
                reads_threads: 1,
            },
        })
    }

    /// `text` with the names of this database.
    fn sql(&self, text: &str) -> String {
        self.target.statement(text)
    }

    fn query(&self, text: &str) -> clickhouse::query::Query {
        self.store.clickhouse().query(&self.sql(text))
    }

    /// `at_ms`, else `as_of`: W of the newest `batch` row of collect, 0 before the first epoch.
    async fn at(&self, at_ms: Option<i64>) -> Result<i64, Error> {
        match at_ms {
            Some(at) => Ok(at),
            None => self.as_of().await,
        }
    }

    async fn as_of(&self) -> Result<i64, Error> {
        Ok(self.store.w_ms().await?.unwrap_or(0))
    }

    /// The body of `id` through `id_index`; a miss is `IndexIncomplete` while an `id_index` day is marked.
    async fn by_id(&self, id: &EventId) -> Result<Body, LookupError> {
        let hex = hex::encode(id.0);
        let found: Option<Body> = self
            .query(&format!(
                "SELECT {BODY} FROM bb.event_by_id(id = '{hex}')"
            ))
            .fetch_optional()
            .await
            .map_err(ch_error("read the event by id"))?;
        match found {
            Some(body) => Ok(body),
            None => Err(self.miss().await?),
        }
    }

    /// The error of a miss through `id_index`.
    async fn miss(&self) -> Result<LookupError, Error> {
        let marks = self
            .store
            .postgres_run(Again::Always, marked_day::list)
            .await?;
        Ok(if marks.iter().any(|m| m.tbl == Locator::IdIndex) {
            LookupError::IndexIncomplete
        } else {
            LookupError::NotFound
        })
    }

    /// The body of `id` from a read of `events` by `created_at` from `since`.
    async fn scan(&self, id: &EventId, since: u64) -> Result<Body, LookupError> {
        let hex = hex::encode(id.0);
        self.query(&format!(
            "SELECT {BODY} FROM bb.event WHERE created_at >= {since} AND id = '{hex}'"
        ))
        .fetch_optional()
        .await
        .map_err(ch_error("scan events for the id"))?
        .ok_or(LookupError::NotFound)
    }
}
