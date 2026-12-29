//! The key read (docs/spec/collect.md#dedupe-map, "The key read: the body store decides"): what `events` holds of a batch
//! of its keys. The body in hand gives all four key columns, so the read is a key lookup, and it returns the insert day of
//! the stored key.
//!
//! The keys go to ClickHouse as bytes that the query cuts into keys, never as a literal list: a list of 50,000 keys
//! costs 0.4 to 2 s of parsing, and a literal list of 50,000 tuples passes the default `max_ast_elements` of 50,000.
//! The bytes travel in hex as string parameters of the query, through the `clickhouse` client of the store: one form
//! field is at most `http_max_field_value_size` (128 KiB), so the hex is cut into fields that the query joins again.
//! Plain functions cut the bytes, so the read needs SELECT on `events` and no more: the table function `format` on
//! the same bytes needs CREATE TEMPORARY TABLE ON *.*, which the user of collect does not have. An external table
//! would need a file part, which the client does not send.
//!
//! The `PREWHERE` reads the column `id` alone of the marks that the key picks. The read method is for the memory: the
//! default of the engine keeps about 100 KB for each read that misses the page cache to the end of the query, so a full
//! queue would pass the limit of the query on a large record and be sent again with no end.

use std::collections::BTreeMap;

use bigbrotr_core::{Event, EventId, Kind, Level, PubKey};
use serde::{Deserialize, Serialize};

use crate::client::{Client, Query};
use crate::{Error, Store, ch_error};

/// The most keys of one read: the size of the queue of the known read.
pub const BATCH: usize = 50_000;

/// The hex characters of one parameter: the default `http_max_field_value_size` of ClickHouse.
const FIELD: usize = 128 * 1024;
/// The bytes of a key: `kind` (2, little-endian), `pubkey` (32), `created_at` (8, little-endian), `id` (32).
const KEY_BYTES: usize = 2 + 32 + 8 + 32;

/// The key of `events`: `ORDER BY (kind, pubkey, created_at, id)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key {
    pub kind: Kind,
    pub pubkey: PubKey,
    pub created_at: u64,
    pub id: EventId,
}

impl Key {
    pub fn of(e: &Event) -> Key {
        Key {
            kind: e.kind,
            pubkey: e.pubkey,
            created_at: e.created_at,
            id: e.id,
        }
    }
}

/// A key that `events` holds, with the insert day of its first body row: `min(ins)` is that day also while a
/// repeated row of the key waits for a merge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    pub key: Key,
    pub ins: u16,
}

#[derive(clickhouse::Row, Deserialize)]
struct Row {
    kind: u16,
    pubkey: [u8; 32],
    created_at: u64,
    id: [u8; 32],
    ins: u16,
}

/// What `events` holds of an id: its richest level, as `events.level`, its first insert day, and whether one of its
/// rows is lowered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clickhouse::Row, Serialize, Deserialize)]
pub struct Stored {
    pub id: [u8; 32],
    level: i8,
    pub(crate) ins: u16,
    lowered: u8,
}

impl Stored {
    /// A prune lowered the event for good (docs/spec/data.md#marked-level): no copy of it changes its row.
    pub(crate) fn is_lowered(&self) -> bool {
        self.lowered == 1
    }

    /// The insert day that a body at `level` keeps when it makes the stored row richer; `None`: the row stays as it is,
    /// at this level or above it, or lowered for good (docs/spec/data.md#marked-level).
    pub fn raised_by(&self, level: Level) -> Option<u16> {
        self.raised_by_value(crate::writer::level_value(level)?)
    }

    /// Whether the row is at `level`, as `events.level`, or a richer one.
    pub(crate) fn holds(&self, level: i8) -> bool {
        self.level >= level
    }

    /// `raised_by` a body whose level is `level` as `events.level`.
    pub(crate) fn raised_by_value(&self, level: i8) -> Option<u16> {
        (level > self.level && !self.is_lowered()).then_some(self.ins)
    }
}

/// The keys of `keys` that `events` holds. One read per `BATCH` keys; none for no key.
pub async fn resolve(store: &Store, keys: &[Key]) -> Result<Vec<Found>, Error> {
    read(store.clickhouse(), keys).await
}

/// `resolve` with the client `ch`: the writer reads with its own user (`Writer::complete_journal`).
pub(crate) async fn read(ch: &Client, keys: &[Key]) -> Result<Vec<Found>, Error> {
    let rows: Vec<Row> = rows(ch, keys, "kind, pubkey, created_at, id, min(ins) AS ins").await?;
    Ok(rows
        .into_iter()
        .map(|r| Found {
            key: Key {
                kind: Kind(r.kind),
                pubkey: PubKey(r.pubkey),
                created_at: r.created_at,
                id: EventId(r.id),
            },
            ins: r.ins,
        })
        .collect())
}

/// `resolve` with the stored level of each key, for the bodies of a refetch (docs/spec/collect.md#refetch).
pub async fn resolve_levels(store: &Store, keys: &[Key]) -> Result<Vec<Stored>, Error> {
    stored(store.clickhouse(), keys).await
}

/// `read` with the stored level of each key: an import and a refetch write a body again only at a richer level
/// (docs/spec/data.md#import).
pub(crate) async fn stored(ch: &Client, keys: &[Key]) -> Result<Vec<Stored>, Error> {
    let columns = "id, max(level) AS level, min(ins) AS ins, max(lowered) AS lowered";
    rows(ch, keys, columns).await
}

/// `columns` of each key of `keys` that `events` holds, one row a key.
async fn rows<R>(ch: &Client, keys: &[Key], columns: &str) -> Result<Vec<R>, Error>
where
    R: clickhouse::RowOwned + clickhouse::RowRead,
{
    let mut found = Vec::new();
    for batch in keys.chunks(BATCH) {
        let (rows, fields) = of_keys(batch);
        let sql = format!(
            "SELECT {columns} {rows} GROUP BY kind, pubkey, created_at, id \
             SETTINGS local_filesystem_read_method = 'pread'"
        );
        let rows: Vec<R> = with_fields(ch.query(&sql), &fields)
            .fetch_all()
            .await
            .map_err(ch_error("read of the events key"))?;
        found.extend(rows);
    }
    Ok(found)
}

/// The rows of `keys` that `doubt` keeps, in `events` once more (`crate::doubt`). Returns how many, by partition.
pub(crate) async fn again(
    ch: &Client,
    keys: &[Key],
    doubt: &str,
) -> Result<BTreeMap<i32, u64>, Error> {
    let mut again = BTreeMap::new();
    for batch in keys.chunks(BATCH) {
        let (rows, fields) = of_keys(batch);
        let sql = format!("SELECT toInt32(_partition_id), count() {rows} AND {doubt} GROUP BY 1");
        let found: Vec<(i32, u64)> = with_fields(ch.query(&sql), &fields)
            .fetch_all()
            .await
            .map_err(ch_error("read the bodies in doubt"))?;
        if found.is_empty() {
            continue;
        }
        let sql = format!("INSERT INTO events SELECT * {rows} AND {doubt}");
        crate::doubt::insert(with_fields(ch.query(&sql), &fields))
            .await
            .map_err(ch_error("write the bodies in doubt again"))?;
        for (partition, n) in found {
            *again.entry(partition).or_default() += n;
        }
    }
    Ok(again)
}

/// `FROM events` with the filter of `keys`, at most `BATCH`, and the parameters that it reads.
fn of_keys(keys: &[Key]) -> (String, Vec<String>) {
    let mut data = Vec::with_capacity(keys.len() * KEY_BYTES);
    for k in keys {
        data.extend_from_slice(&k.kind.0.to_le_bytes());
        data.extend_from_slice(&k.pubkey.0);
        data.extend_from_slice(&k.created_at.to_le_bytes());
        data.extend_from_slice(&k.id.0);
    }
    let (bytes, fields) = bytes_of(&data);
    // The offsets are those of `KEY_BYTES`, from 1.
    let rows = format!(
        "FROM events \
         PREWHERE id IN ({bytes} \
         SELECT toFixedString(substring(bytes, n * {KEY_BYTES} + 43, 32), 32) \
         FROM (SELECT arrayJoin(range(intDiv(length(bytes), {KEY_BYTES}))) AS n)) \
         WHERE (kind, pubkey, created_at, id) IN ({bytes} \
         SELECT reinterpretAsUInt16(substring(k, 1, 2)), toFixedString(substring(k, 3, 32), 32), \
         reinterpretAsUInt64(substring(k, 35, 8)), toFixedString(substring(k, 43, 32), 32) \
         FROM (SELECT arrayJoin(arrayMap(n -> substring(bytes, n * {KEY_BYTES} + 1, {KEY_BYTES}), \
         range(intDiv(length(bytes), {KEY_BYTES})))) AS k))"
    );
    (rows, fields)
}

/// `data` as the string parameters of a query, in hex, and the `WITH` that joins them again as `bytes`.
pub(super) fn bytes_of(data: &[u8]) -> (String, Vec<String>) {
    let hex = hex::encode(data);
    // Hex is ASCII, so every cut is at a character boundary.
    let fields: Vec<String> = (0..hex.len())
        .step_by(FIELD)
        .map(|at| hex[at..hex.len().min(at + FIELD)].to_owned())
        .collect();
    let params: Vec<String> = (0..fields.len())
        .map(|n| format!("{{k{n}:String}}"))
        .collect();
    let bytes = format!("WITH unhex(concat({})) AS bytes", params.join(", "));
    (bytes, fields)
}

/// `query` with the `fields` of `bytes_of`.
pub(super) fn with_fields(mut query: Query, fields: &[String]) -> Query {
    for (n, field) in fields.iter().enumerate() {
        query = query.param(&format!("k{n}"), field);
    }
    query
}
