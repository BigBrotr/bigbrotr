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
//! publishes chooses `created_at`. The keys of a read therefore go in groups by month (`by_month`), each with a set of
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
        let (mut selects, mut fields) = (Vec::new(), Vec::new());
        for keys in by_month(batch) {
            let (rows, more) = of_keys(&keys, fields.len());
            selects.push(format!(
                "SELECT {columns} {rows} GROUP BY kind, pubkey, created_at, id"
            ));
            fields.extend(more);
        }
        // One statement: a lane of the writer has few places in the engine (docs/spec/deploy.md#places). The setting is
        // for all of it.
        let sql = format!(
            "{} SETTINGS local_filesystem_read_method = 'pread'",
            selects.join(" UNION ALL ")
        );
        let rows: Vec<R> = with_fields(ch.query(&sql), &fields)
            .fetch_all()
            .await
            .map_err(ch_error("read of the events key"))?;
        found.extend(rows);
    }
    Ok(found)
}

/// `keys` in at most `GROUPS` groups, none for no key: the month with the most keys alone, the others in time order, as
/// many months in each group.
fn by_month(keys: &[Key]) -> Vec<Vec<Key>> {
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

/// `FROM events` with the filter of `keys`, at most `BATCH`, and the parameters that it reads, numbered from `first`.
pub(crate) fn of_keys(keys: &[Key], first: usize) -> (String, Vec<String>) {
    let mut data = Vec::with_capacity(keys.len() * KEY_BYTES);
    for k in keys {
        data.extend_from_slice(&k.kind.0.to_le_bytes());
        data.extend_from_slice(&k.pubkey.0);
        data.extend_from_slice(&k.created_at.to_le_bytes());
        data.extend_from_slice(&k.id.0);
    }
    let (bytes, fields) = bytes_of(&data, first);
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
            let groups = by_month(&keys);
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
        let groups = by_month(&keys);
        let months: Vec<usize> = groups.iter().map(|g| months(g).len()).collect();
        assert_eq!(months, [1, 81, 81, 79]);
        assert_eq!(groups.iter().map(Vec::len).sum::<usize>(), 1_000);
        assert!(by_month(&[]).is_empty());
    }
}
