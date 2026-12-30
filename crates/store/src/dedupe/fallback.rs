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
//!
//! The filter of a read is one set of keys, and the engine looks for the whole set in each part of each month that one of
//! them has. So one old event among those of now makes all of them be looked for in the parts of its month too, and who
//! publishes chooses `created_at`. The keys of a read therefore go in groups by month (`in_groups`), each with a set of
//! its own.

use std::collections::BTreeMap;

use bigbrotr_core::{Event, EventId, Kind, Level, PubKey};
use serde::{Deserialize, Serialize};

use crate::client::{Client, Query};
use crate::{Error, Store, calendar, ch_error};

/// The most keys of one read: the size of the queue of the known read.
pub const BATCH: usize = 50_000;

/// The most groups of months of one read (start value). Each group is a part of the statement with sets to build, so more
/// of them make the read of a few keys slower.
const GROUPS: usize = 4;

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

impl Row {
    fn key(&self) -> Key {
        Key {
            kind: Kind(self.kind),
            pubkey: PubKey(self.pubkey),
            created_at: self.created_at,
            id: EventId(self.id),
        }
    }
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
            key: r.key(),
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
    rows(ch, keys, STORED).await
}

/// `stored` with a statement for each month, for what a stop left: its cost follows the keys, also in a large record.
pub(crate) async fn stored_by_month(ch: &Client, keys: &[Key]) -> Result<Vec<Stored>, Error> {
    let mut found = Vec::new();
    for of in by_month(keys) {
        let (filter, fields) = of.filter();
        found.extend(fetched::<Stored>(ch, &of_filter(STORED, &filter), &fields).await?);
    }
    Ok(found)
}

const STORED: &str = "id, max(level) AS level, min(ins) AS ins, max(lowered) AS lowered";

/// `columns` of each key of `keys` that `events` holds, one row a key.
async fn rows<R>(ch: &Client, keys: &[Key], columns: &str) -> Result<Vec<R>, Error>
where
    R: clickhouse::RowOwned + clickhouse::RowRead,
{
    let mut found = Vec::new();
    for batch in keys.chunks(BATCH) {
        let (mut selects, mut fields) = (Vec::new(), Vec::new());
        for keys in in_groups(batch) {
            let (filter, more) = matching(&keys, fields.len());
            selects.push(of_filter(columns, &filter));
            fields.extend(more);
        }
        // One statement: a lane of the writer has few places in the engine (docs/spec/deploy.md#places).
        found.extend(fetched::<R>(ch, &selects.join(" UNION ALL "), &fields).await?);
    }
    Ok(found)
}

/// `columns` of each key that `filter` keeps (`matching`), one row a key.
fn of_filter(columns: &str, filter: &str) -> String {
    format!("SELECT {columns} FROM events {filter} GROUP BY kind, pubkey, created_at, id")
}

/// The rows of `selects`. The setting is for all of the statement.
async fn fetched<R>(ch: &Client, selects: &str, fields: &[String]) -> Result<Vec<R>, Error>
where
    R: clickhouse::RowOwned + clickhouse::RowRead,
{
    let sql = format!("{selects} SETTINGS local_filesystem_read_method = 'pread'");
    with_fields(ch.query(&sql), fields)
        .fetch_all()
        .await
        .map_err(ch_error("read of the events key"))
}

/// `keys` in at most `GROUPS` groups, none for no key: the month with the most keys alone, the others in time order, as
/// many months in each group.
fn in_groups(keys: &[Key]) -> Vec<Vec<Key>> {
    let mut months: BTreeMap<u32, Vec<Key>> = BTreeMap::new();
    for key in keys {
        let month = months.entry(calendar::partition(key.created_at));
        month.or_default().push(*key);
    }
    let most = months.iter().max_by_key(|(_, keys)| keys.len());
    let Some(alone) = most.map(|(month, _)| *month) else {
        return Vec::new();
    };
    let mut groups: Vec<Vec<Key>> = months.remove(&alone).into_iter().collect();
    let others: Vec<Vec<Key>> = months.into_values().collect();
    let size = others.len().div_ceil(GROUPS - 1).max(1);
    groups.extend(others.chunks(size).map(<[Vec<Key>]>::concat));
    groups
}

/// `keys` by the month of `events` that can hold them, at most `BATCH` in one. A read by key opens a granule for each key in
/// each part that it asks, so one statement for keys of many months reads the ids of nearly the whole table.
pub(crate) fn by_month(keys: &[Key]) -> Vec<OfMonth> {
    let mut months: BTreeMap<u32, Vec<Key>> = BTreeMap::new();
    for key in keys {
        let month = calendar::partition(key.created_at);
        months.entry(month).or_default().push(*key);
    }
    let batches = |(month, keys): (u32, Vec<Key>)| {
        let batches: Vec<_> = keys.chunks(BATCH).map(<[Key]>::to_vec).collect();
        batches.into_iter().map(move |keys| OfMonth { month, keys })
    };
    months.into_iter().flat_map(batches).collect()
}

/// Keys of one month partition of `events`.
pub(crate) struct OfMonth {
    pub(crate) month: u32,
    pub(crate) keys: Vec<Key>,
}

impl OfMonth {
    /// `matching` in this month.
    pub(crate) fn filter(&self) -> (String, Vec<String>) {
        let (filter, fields) = matching(&self.keys, 0);
        (
            format!("{filter} AND _partition_id = '{}'", self.month),
            fields,
        )
    }
}

/// Puts `of`, whose statement ended with `e`, back into `months` in two halves when it found too little memory; any other
/// error, or one key alone, is the end. The tags of a body have no bound but its size, so a number of keys is none.
pub(crate) fn in_halves(months: &mut Vec<OfMonth>, mut of: OfMonth, e: Error) -> Result<(), Error> {
    if !e.is_over_memory() || of.keys.len() < 2 {
        return Err(e);
    }
    let keys = of.keys.split_off(of.keys.len() / 2);
    months.extend([
        OfMonth {
            month: of.month,
            keys,
        },
        of,
    ]);
    Ok(())
}

/// The keys that `events` holds and that begin like one of `starts`, keys whose id has its first 8 bytes and zeros.
/// The read opens each granule with an event of the same author in the same second. A narrower one would have to name the
/// ids whole: the start of an id, filled up to a whole one, lies before or after each row of a part that has that body
/// alone, and ClickHouse then leaves the part out.
pub(crate) async fn begin(ch: &Client, starts: &[Key]) -> Result<Vec<Key>, Error> {
    let mut keys = Vec::new();
    for of in by_month(starts) {
        let (table, fields) = as_table(&of.keys);
        let sql = format!(
            "SELECT kind, pubkey, created_at, id, min(ins) AS ins FROM events WHERE _partition_id = '{}' \
             AND (kind, pubkey, created_at) IN (SELECT kind, pubkey, created_at FROM {table}) \
             AND (kind, pubkey, created_at, toFixedString(substring(id, 1, 8), 8)) IN \
               (SELECT kind, pubkey, created_at, toFixedString(substring(id, 1, 8), 8) FROM {table}) \
             GROUP BY kind, pubkey, created_at, id",
            of.month
        );
        let rows: Vec<Row> = with_fields(ch.query(&sql), &fields)
            .fetch_all()
            .await
            .map_err(ch_error("read the events keys that begin like others"))?;
        keys.extend(rows.iter().map(Row::key));
    }
    Ok(keys)
}

/// The filter of `keys`, at most `BATCH`, for a read of `events`, and the parameters that it reads, numbered from
/// `first`.
fn matching(keys: &[Key], first: usize) -> (String, Vec<String>) {
    let (bytes, fields) = bytes_of(&packed(keys), first);
    // The offsets are those of `KEY_BYTES`, from 1.
    let filter = format!(
        "PREWHERE id IN ({bytes} \
         SELECT toFixedString(substring(bytes, n * {KEY_BYTES} + 43, 32), 32) \
         FROM (SELECT arrayJoin(range(intDiv(length(bytes), {KEY_BYTES}))) AS n)) \
         WHERE (kind, pubkey, created_at, id) IN ({})",
        rows_in(&bytes)
    );
    (filter, fields)
}

/// `keys`, at most `BATCH`, as a table with the columns of the key, and the parameters that it reads.
pub(crate) fn as_table(keys: &[Key]) -> (String, Vec<String>) {
    let (bytes, fields) = bytes_of(&packed(keys), 0);
    (format!("({})", rows_in(&bytes)), fields)
}

/// The keys that `bytes` joins, one row each.
fn rows_in(bytes: &str) -> String {
    format!(
        "{bytes} \
         SELECT reinterpretAsUInt16(substring(k, 1, 2)) AS kind, toFixedString(substring(k, 3, 32), 32) AS pubkey, \
         reinterpretAsUInt64(substring(k, 35, 8)) AS created_at, toFixedString(substring(k, 43, 32), 32) AS id \
         FROM (SELECT arrayJoin(arrayMap(n -> substring(bytes, n * {KEY_BYTES} + 1, {KEY_BYTES}), \
         range(intDiv(length(bytes), {KEY_BYTES})))) AS k)"
    )
}

fn packed(keys: &[Key]) -> Vec<u8> {
    let mut data = Vec::with_capacity(keys.len() * KEY_BYTES);
    for k in keys {
        data.extend_from_slice(&k.kind.0.to_le_bytes());
        data.extend_from_slice(&k.pubkey.0);
        data.extend_from_slice(&k.created_at.to_le_bytes());
        data.extend_from_slice(&k.id.0);
    }
    data
}

/// The first 8 bytes of ids as a subquery, and the parameters that it reads.
pub(crate) fn id8s_of(ids: &[[u8; 8]]) -> (String, Vec<String>) {
    let (bytes, fields) = bytes_of(ids.as_flattened(), 0);
    let ids = format!(
        "({bytes} SELECT toFixedString(substring(bytes, n * 8 + 1, 8), 8) \
         FROM (SELECT arrayJoin(range(intDiv(length(bytes), 8))) AS n))"
    );
    (ids, fields)
}

/// `data` as the string parameters of a query, in hex, numbered from `first`, and the `WITH` that joins them again as
/// `bytes`.
pub(super) fn bytes_of(data: &[u8], first: usize) -> (String, Vec<String>) {
    let hex = hex::encode(data);
    // Hex is ASCII, so every cut is at a character boundary.
    let fields: Vec<String> = (0..hex.len())
        .step_by(FIELD)
        .map(|at| hex[at..hex.len().min(at + FIELD)].to_owned())
        .collect();
    let params: Vec<String> = (first..first + fields.len())
        .map(|n| format!("{{k{n}:String}}"))
        .collect();
    let bytes = format!("WITH unhex(concat({})) AS bytes", params.join(", "));
    (bytes, fields)
}

/// `query` with the `fields` of `bytes_of`, the first of them number 0.
pub(crate) fn with_fields(mut query: Query, fields: &[String]) -> Query {
    for (n, field) in fields.iter().enumerate() {
        query = query.param(&format!("k{n}"), field);
    }
    query
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn key(created_at: u64, n: u8) -> Key {
        Key {
            kind: Kind(1),
            pubkey: PubKey([n; 32]),
            created_at,
            id: EventId([n; 32]),
        }
    }

    fn months(keys: &[Key]) -> Vec<u32> {
        let mut months: Vec<u32> = keys
            .iter()
            .map(|k| calendar::partition(k.created_at))
            .collect();
        months.dedup();
        months
    }

    // Property: the groups hold each key once, with its repeats, in at most `GROUPS` groups; no month is in two of them,
    // and no month has more keys than the one that is alone. Source of truth: the keys themselves.
    proptest! {
        #[test]
        fn each_key_is_in_one_group(
            keys in prop::collection::vec(
                (prop_oneof![0..u64::MAX, 1_577_000_000u64..2_210_000_000, 1_790_000_000u64..1_797_000_000], any::<u8>()),
                0..300,
            )
        ) {
            let mut keys: Vec<Key> = keys.into_iter().map(|(at, n)| key(at, n)).collect();
            let groups = in_groups(&keys);
            prop_assert!(groups.len() <= GROUPS && groups.iter().all(|g| !g.is_empty()));
            let mut all = groups.concat();
            all.sort();
            keys.sort();
            prop_assert_eq!(&all, &keys);
            let mut of_groups: Vec<u32> = groups.iter().flat_map(|g| months(g)).collect();
            let count = of_groups.len();
            of_groups.sort_unstable();
            of_groups.dedup();
            prop_assert_eq!(of_groups.len(), count, "a month in two groups");
            if let Some(first) = groups.first() {
                prop_assert_eq!(months(first).len(), 1);
                for month in of_groups {
                    let n = keys.iter().filter(|k| calendar::partition(k.created_at) == month).count();
                    prop_assert!(n <= first.len());
                }
            }
        }
    }

    // Property: a thousand months are as many groups as a few, of as many months each. Source of truth: the months, a key
    // in the middle of each, by hand: 242 partitions, of which one is alone and the others are three groups.
    #[test]
    fn a_thousand_months_are_four_groups() {
        const MONTH: u64 = 2_629_800;
        let keys: Vec<Key> = (0..1_000).map(|n| key(n * MONTH + MONTH / 2, 1)).collect();
        let groups = in_groups(&keys);
        let months: Vec<usize> = groups.iter().map(|g| months(g).len()).collect();
        assert_eq!(months, [1, 81, 81, 79]);
        assert_eq!(groups.iter().map(Vec::len).sum::<usize>(), 1_000);
        assert!(in_groups(&[]).is_empty());
    }
}
