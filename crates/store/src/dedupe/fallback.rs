//! The fallback read of the dedupe map (docs/spec/collect.md#dedupe-map, "Fallback read: the body store decides"):
//! the copies whose id the map does not know, as one batch of `events` keys. The body in hand gives all four key
//! columns, so the read is a key lookup, and it returns the insert day of the stored key.
//!
//! The keys go to ClickHouse as an external table, never as a literal list: a list of 50,000 keys costs 0.4 to 2 s
//! of parsing, and a literal list of 50,000 tuples passes the default `max_ast_elements` of 50,000. The `clickhouse`
//! crate sends no external table (its multipart body has no file part), and the server refuses the keys as a query
//! parameter (a form field is at most `http_max_field_value_size`, 128 KiB). So this module sends the one HTTP/1.0
//! request of the read itself: the server answers it with no chunked encoding and closes the connection.

use std::hash::{BuildHasher, RandomState};

use bigbrotr_core::{Event, EventId, Kind, PubKey};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::url::ClickHouseUrl;
use crate::{Error, Store};

/// The keys of one read: the size of the fallback queue.
pub const BATCH: usize = 50_000;

const SQL: &str = "SELECT kind, pubkey, created_at, id, min(ins) FROM events \
                   WHERE (kind, pubkey, created_at, id) IN (SELECT kind, pubkey, created_at, id FROM keys) \
                   GROUP BY kind, pubkey, created_at, id FORMAT RowBinary";
const STRUCTURE: &str =
    "kind UInt16, pubkey FixedString(32), created_at UInt64, id FixedString(32)";
/// The RowBinary bytes of a key, and of an answer row: the key and `min(ins)`.
const KEY_BYTES: usize = 2 + 32 + 8 + 32;
const ROW_BYTES: usize = KEY_BYTES + 2;
/// The status line and headers of an answer, at most.
const HEAD_BYTES: usize = 64 * 1024;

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

/// The keys of `keys` that `events` holds. One read per `BATCH` keys; none for no key.
pub async fn resolve(store: &Store, keys: &[Key]) -> Result<Vec<Found>, Error> {
    let mut found = Vec::new();
    for batch in keys.chunks(BATCH) {
        let answer = read(&store.ch_url, batch)
            .await
            .map_err(|source| Error::ClickHouse {
                at: "fallback read of the events key".to_owned(),
                source,
            })?;
        found.extend(answer.as_chunks::<ROW_BYTES>().0.iter().map(row));
    }
    Ok(found)
}

async fn read(url: &ClickHouseUrl, keys: &[Key]) -> Result<Vec<u8>, clickhouse::error::Error> {
    let bad = |what: &str| clickhouse::error::Error::BadResponse(what.to_owned());
    let mut data = Vec::with_capacity(keys.len() * KEY_BYTES);
    for k in keys {
        data.extend_from_slice(&k.kind.0.to_le_bytes());
        data.extend_from_slice(&k.pubkey.0);
        data.extend_from_slice(&k.created_at.to_le_bytes());
        data.extend_from_slice(&k.id.0);
    }
    let boundary = boundary(&data);
    let mut body = Vec::with_capacity(data.len() + 1024);
    for (name, value) in [
        ("query", SQL),
        ("keys_structure", STRUCTURE),
        ("keys_format", "RowBinary"),
    ] {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    // The file part comes after its structure: the server reads the parts in order.
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"keys\"; filename=\"keys\"\r\n\
             Content-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(&data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let host = url.origin.strip_prefix("http://").unwrap_or(&url.origin);
    if [&url.user, &url.password, host]
        .iter()
        .any(|v| v.contains(['\r', '\n']))
    {
        return Err(bad("a line break in the user, the password or the host"));
    }
    let database = url
        .database
        .as_deref()
        .map(|d| format!("database={}&", percent(d)))
        .unwrap_or_default();
    // wait_end_of_query: an error after the first answer byte still gives an error status.
    let head = format!(
        "POST /?{database}wait_end_of_query=1 HTTP/1.0\r\nHost: {host}\r\nX-ClickHouse-User: {}\r\n\
         X-ClickHouse-Key: {}\r\nContent-Type: multipart/form-data; boundary={boundary}\r\n\
         Content-Length: {}\r\n\r\n",
        url.user,
        url.password,
        body.len()
    );
    let net = |e: std::io::Error| clickhouse::error::Error::Network(Box::new(e));
    let mut socket = TcpStream::connect(address(host)).await.map_err(net)?;
    socket.write_all(head.as_bytes()).await.map_err(net)?;
    socket.write_all(&body).await.map_err(net)?;
    let limit = u64::try_from(HEAD_BYTES + keys.len() * ROW_BYTES).unwrap_or(u64::MAX);
    let mut answer = Vec::new();
    (&mut socket)
        .take(limit.saturating_add(1))
        .read_to_end(&mut answer)
        .await
        .map_err(net)?;
    if u64::try_from(answer.len()).unwrap_or(u64::MAX) > limit {
        return Err(bad("an answer longer than one row per key"));
    }
    let Some(end) = answer.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err(bad("an answer with no end of headers"));
    };
    let rows = answer.split_off(end + 4);
    let head = String::from_utf8_lossy(&answer);
    if !head.starts_with("HTTP/1.0 200") && !head.starts_with("HTTP/1.1 200") {
        // The start of the ClickHouse exception: its code and name come first.
        let text: String = String::from_utf8_lossy(&rows).chars().take(500).collect();
        return Err(clickhouse::error::Error::BadResponse(format!(
            "{}: {}",
            head.lines().next().unwrap_or(""),
            text.trim()
        )));
    }
    if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        return Err(bad("a chunked answer to an HTTP/1.0 request"));
    }
    if rows.len() % ROW_BYTES != 0 {
        return Err(bad("an answer that is not whole rows"));
    }
    Ok(rows)
}

/// One answer row: the key and `min(ins)`, little-endian as RowBinary writes them.
fn row(r: &[u8; ROW_BYTES]) -> Found {
    let mut pubkey = [0; 32];
    pubkey.copy_from_slice(&r[2..34]);
    let mut created_at = [0; 8];
    created_at.copy_from_slice(&r[34..42]);
    let mut id = [0; 32];
    id.copy_from_slice(&r[42..74]);
    Found {
        key: Key {
            kind: Kind(u16::from_le_bytes([r[0], r[1]])),
            pubkey: PubKey(pubkey),
            created_at: u64::from_le_bytes(created_at),
            id: EventId(id),
        },
        ins: u16::from_le_bytes([r[74], r[75]]),
    }
}

/// A boundary that the key bytes do not hold: random, and drawn again in the rare case that they do.
fn boundary(data: &[u8]) -> String {
    let random = RandomState::new();
    (0u64..)
        .map(|n| format!("bigbrotr-keys-{:016x}", random.hash_one(n)))
        .find(|b| !data.windows(b.len()).any(|w| w == b.as_bytes()))
        .unwrap_or_default()
}

/// `host:port` from the host of the URL, with the port 80 of `http` when it names none.
fn address(host: &str) -> String {
    let port = host
        .rsplit_once(':')
        .is_some_and(|(_, p)| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    if port {
        host.to_owned()
    } else {
        format!("{host}:80")
    }
}

/// Percent-encoding of a URL query value: every byte but the unreserved ones (RFC 3986, 2.3).
fn percent(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
