//! The cursor of docs/spec/api.md#pagination, one form for every page of a list: base64url with no padding of
//! `{"k": <the sort key of the last item given>, "f": <the hash of the filter>}`, and of the instants of page 1 (`b`)
//! for a filter with a span. A page reads only a cursor whose hash is the one of its own filter.

use std::collections::BTreeMap;

use bigbrotr_core::time::{Axis, Time};
use bigbrotr_core::url::canonical;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::LookupError;

/// A filter as its hash reads it: each field that the caller gave, by name. The map writes the keys in their order.
pub(crate) type Fields = BTreeMap<&'static str, Value>;

/// The place of a relay in the order of the URLs. A relay with a secret path stands at its `/…` form, those of one host
/// by their registry numbers (docs/spec/api.md#access): a cursor is text that a client reads and can write, so with
/// the path in it, or in the order alone, a walk would find the path.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(from = "Written", into = "Written")]
pub struct RelayPlace(String, u32);

/// A place in a cursor: the URL alone, and the number beside it where the URL does not tell the relay.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Written {
    Url(String),
    Hidden(String, u32),
}

impl From<RelayPlace> for Written {
    fn from(RelayPlace(url, id): RelayPlace) -> Written {
        match id {
            0 => Written::Url(url),
            id => Written::Hidden(url, id),
        }
    }
}

impl From<Written> for RelayPlace {
    fn from(written: Written) -> RelayPlace {
        match written {
            Written::Url(url) => RelayPlace(url, 0),
            Written::Hidden(url, id) => RelayPlace(url, id),
        }
    }
}

impl RelayPlace {
    /// The place of the relay of `url` with the registry number `id`.
    pub fn of(url: &str, id: u32) -> RelayPlace {
        match canonical(url) {
            Ok(relay) if relay.secret_path() => RelayPlace(relay.shown(), id),
            _ => RelayPlace(url.to_owned(), 0),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Cursor<K> {
    k: K,
    f: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    b: Vec<u64>,
}

/// The first 8 bytes of BLAKE3 over the canonical JSON of `filter` (keys in their order, no space), as 16 lower-case
/// hex characters.
pub(crate) fn hash(filter: &Fields) -> String {
    // a map of strings, numbers and arrays of them: serde_json has no error to give for it
    let json = serde_json::to_vec(filter).unwrap_or_default();
    hex::encode(blake3::hash(&json).as_bytes().get(..8).unwrap_or_default())
}

/// `next`: the cursor of the item of key `k` on a page of the filter of hash `f`.
pub(crate) fn next<K: Serialize>(k: K, f: &str) -> String {
    write(k, f, &[])
}

fn write<K: Serialize>(k: K, f: &str, b: &[u64]) -> String {
    let (f, b) = (f.to_owned(), b.to_vec());
    // numbers, strings and arrays of them: serde_json has no error to give for them
    b64url(&serde_json::to_vec(&Cursor { k, f, b }).unwrap_or_default())
}

/// The key of `cursor`, a cursor of the filter of hash `f`: `Cursor` for one of another filter, or of another list, whose
/// key has another form (two lists with the same filter have the same hash), `NoCursor` for a text that is no cursor.
pub(crate) fn key<K: DeserializeOwned>(cursor: &str, f: &str) -> Result<K, LookupError> {
    read(cursor, f).map(|c| c.k)
}

fn read<K: DeserializeOwned>(cursor: &str, f: &str) -> Result<Cursor<K>, LookupError> {
    let c: Option<Cursor<Value>> =
        from_b64url(cursor).and_then(|json| serde_json::from_slice(&json).ok());
    let c = c.ok_or(LookupError::NoCursor)?;
    if c.f != f {
        return Err(LookupError::Cursor);
    }
    let k = serde_json::from_value(c.k).map_err(|_| LookupError::Cursor)?;
    Ok(Cursor { k, f: c.f, b: c.b })
}

/// The place of one page in the walk of a list whose filter has `N` times.
pub(crate) struct Place<K, const N: usize> {
    /// The key after which the page starts: `None` on page 1.
    pub(crate) after: Option<K>,
    /// The times of the filter in Unix milliseconds. A span has the instant of page 1 on every page.
    pub(crate) at: [Option<u64>; N],
    hash: String,
    /// The instants of the times that are a span, in the order of the filter.
    spans: Vec<u64>,
}

impl<K: Serialize + DeserializeOwned, const N: usize> Place<K, N> {
    /// The page of `filter` and its `times`, by name, that `cursor` asks for at `now_ms`; the errors are those of `key`,
    /// and a cursor with another number of spans is `Cursor`. The hash takes a span as written, so it is the same at each request.
    pub(crate) fn of(
        mut filter: Fields,
        times: [(&'static str, Option<Time>); N],
        cursor: Option<&str>,
        now_ms: i64,
    ) -> Result<Place<K, N>, LookupError> {
        let mut spans = Vec::new();
        for (name, time) in times {
            match time {
                Some(Time::At(at)) => filter.insert(name, at.into()),
                Some(Time::Back(span)) => {
                    spans.push(Time::Back(span).resolve(Axis::Clock, now_ms));
                    filter.insert(name, span.to_string().into())
                }
                None => None,
            };
        }
        let hash = hash(&filter);
        let mut after = None;
        if let Some(text) = cursor {
            let c: Cursor<K> = read(text, &hash)?;
            if c.b.len() != spans.len() {
                return Err(LookupError::Cursor);
            }
            (after, spans) = (Some(c.k), c.b);
        }
        let mut of_page_1 = spans.iter().copied();
        let at = times.map(|(_, time)| match time? {
            Time::At(at) => Some(at),
            Time::Back(_) => of_page_1.next(),
        });
        Ok(Place {
            after,
            at,
            hash,
            spans,
        })
    }

    /// `next`: the cursor of the item of key `k` on this page.
    pub(crate) fn next(&self, k: K) -> String {
        write(k, &self.hash, &self.spans)
    }
}

const B64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// base64url with no padding (RFC 4648, section 5).
fn b64url(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .zip([16u32, 8, 0])
            .fold(0u32, |n, (b, shift)| n | (u32::from(*b) << shift));
        for shift in [18u32, 12, 6, 0].into_iter().take(chunk.len() + 1) {
            let six = usize::try_from((n >> shift) & 63).unwrap_or_default();
            out.extend(B64URL.get(six).map(|c| char::from(*c)));
        }
    }
    out
}

/// The bytes of a base64url text with no padding, as `b64url` writes it; `None` for any other text.
fn from_b64url(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let six = u32::try_from(B64URL.iter().position(|b| *b == c)?).ok()?;
        // acc keeps at most 13 bits that count: fewer than 8 left, and 6 new
        acc = ((acc << 6) | six) & 0x3fff;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((acc >> bits) & 0xff).ok()?);
        }
    }
    // a text of 4n + 1 characters leaves 6 bits; the encoder leaves fewer, all zero
    (bits < 6 && acc & ((1 << bits) - 1) == 0).then_some(out)
}
