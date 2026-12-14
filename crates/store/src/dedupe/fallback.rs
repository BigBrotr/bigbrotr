//! The fallback read of the dedupe map (docs/spec/collect.md#dedupe-map, "Fallback read: the body store decides"):
//! the copies whose id the map does not know, as one batch of `events` keys. The body in hand gives all four key
//! columns, so the read is a key lookup, and it returns the insert day of the stored key.
//!
//! The keys go to ClickHouse as RowBinary bytes that the table function `format` reads, never as a literal list: a
//! list of 50,000 keys costs 0.4 to 2 s of parsing, and a literal list of 50,000 tuples passes the default
//! `max_ast_elements` of 50,000. The bytes travel in hex as string parameters of the query, through the `clickhouse`
//! client of the store: one form field is at most `http_max_field_value_size` (128 KiB), so the hex is cut into
//! fields that the query joins again. An external table would need a file part, which the client does not send.

use bigbrotr_core::{Event, EventId, Kind, PubKey};
use serde::Deserialize;

use crate::{Error, Store, ch_error};

/// The keys of one read: the size of the fallback queue.
pub const BATCH: usize = 50_000;

/// The hex characters of one parameter: the default `http_max_field_value_size` of ClickHouse.
const FIELD: usize = 128 * 1024;
const STRUCTURE: &str =
    "kind UInt16, pubkey FixedString(32), created_at UInt64, id FixedString(32)";
/// The RowBinary bytes of a key.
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

/// The keys of `keys` that `events` holds. One read per `BATCH` keys; none for no key.
pub async fn resolve(store: &Store, keys: &[Key]) -> Result<Vec<Found>, Error> {
    let mut found = Vec::new();
    for batch in keys.chunks(BATCH) {
        let mut data = Vec::with_capacity(batch.len() * KEY_BYTES);
        for k in batch {
            data.extend_from_slice(&k.kind.0.to_le_bytes());
            data.extend_from_slice(&k.pubkey.0);
            data.extend_from_slice(&k.created_at.to_le_bytes());
            data.extend_from_slice(&k.id.0);
        }
        let hex = hex::encode(data);
        // Hex is ASCII, so every cut is at a character boundary.
        let fields: Vec<&str> = (0..hex.len())
            .step_by(FIELD)
            .map(|at| &hex[at..hex.len().min(at + FIELD)])
            .collect();
        let params: Vec<String> = (0..fields.len())
            .map(|n| format!("{{k{n}:String}}"))
            .collect();
        let sql = format!(
            "SELECT kind, pubkey, created_at, id, min(ins) AS ins FROM events \
             WHERE (kind, pubkey, created_at, id) IN \
             (SELECT * FROM format(RowBinary, '{STRUCTURE}', unhex(concat({})))) \
             GROUP BY kind, pubkey, created_at, id",
            params.join(", ")
        );
        let mut query = store.clickhouse().query(&sql);
        for (n, field) in fields.into_iter().enumerate() {
            query = query.param(&format!("k{n}"), field);
        }
        let rows = query
            .fetch_all::<Row>()
            .await
            .map_err(ch_error("fallback read of the events key"))?;
        found.extend(rows.into_iter().map(|r| Found {
            key: Key {
                kind: Kind(r.kind),
                pubkey: PubKey(r.pubkey),
                created_at: r.created_at,
                id: EventId(r.id),
            },
            ins: r.ins,
        }));
    }
    Ok(found)
}
