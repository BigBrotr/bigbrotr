//! The cursor of a page (docs/spec/api.md#pagination): base64url with no padding of `{"k": [<the sort key of the last
//! item>, <its id>], "f": <the filter hash>}`. The server keeps no state: the cursor binds a position to one filter,
//! and the filter always comes from the request. So a cursor made by hand can move the position, and the bounds that a
//! filter measures from the request (`b`), and nothing else.

use std::collections::BTreeMap;
use std::fmt;

use bigbrotr_core::EventId;
use bigbrotr_core::doc::ProblemField;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ReadError;
use crate::filter::{Filter, invalid};

/// The most bytes of a cursor after decoding (docs/spec/security.md#input-limits, start value).
pub const MAX_BYTES: usize = 512;
/// The most base64url characters of `MAX_BYTES` bytes: a longer text is refused before it is decoded.
const MAX_CHARS: usize = (MAX_BYTES * 4).div_ceil(3);

/// The position of a page in its order: the sort key of the last item given (`created_at`, or the insert epoch with
/// `sort=arrived_ms`) and its id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Key {
    /// The place of a match in the ranking of a search, 0 the best; 0 in every other order.
    pub(crate) place: u8,
    pub(crate) at: u64,
    pub(crate) id: EventId,
}

/// A position bound to one filter. Opaque outside the crate: a page gives it as `next`, `parse` reads it back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    key: Key,
    hash: [u8; 8],
    /// The instants of `Filter::written` on page 1, in its order: every page of a walk has one window.
    bounds: Vec<u64>,
}

/// The JSON of a cursor and no other key; `b` is there when the filter has a bound measured from the request, `p` on a
/// place of a search after the first.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    k: (u64, String),
    #[serde(default, skip_serializing_if = "is_first")]
    p: u8,
    f: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    b: Vec<u64>,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "the signature that serde asks for"
)]
fn is_first(place: &u8) -> bool {
    *place == 0
}

impl Cursor {
    /// The cursor of the item at `key` on a page of `filter`.
    pub(crate) fn after(filter: &Filter, key: Key) -> Cursor {
        // `now` has no instant before its walk read the end of the data, which is the position of page 1.
        let instant = |bound| filter.instant(bound).unwrap_or(key.at);
        Cursor {
            key,
            hash: filter.hash(),
            bounds: filter.written.keys().map(|bound| instant(*bound)).collect(),
        }
    }

    /// The text of a `next` value. A text that is not one, or over `MAX_BYTES`, is `400 invalid-filter` on the field
    /// `cursor`; its filter is checked by `key`.
    pub fn parse(text: &str) -> Result<Cursor, ReadError> {
        let wire: Wire = decode(text)?;
        let id = hex32(&wire.k.1).ok_or_else(not_one)?;
        let hash = hex8(&wire.f).ok_or_else(not_one)?;
        Ok(Cursor {
            key: Key {
                place: wire.p,
                at: wire.k.0,
                id: EventId(id),
            },
            hash,
            bounds: wire.b,
        })
    }

    /// The position, when the cursor was made for `filter`; else `400 cursor-filter-mismatch`.
    pub(crate) fn key(&self, filter: &Filter) -> Result<Key, ReadError> {
        if self.hash != filter.hash() {
            Err(ReadError::CursorFilterMismatch)
        } else if self.bounds.len() != filter.written.len() {
            Err(not_one())
        } else {
            Ok(self.key)
        }
    }

    /// `filter`, for which the cursor was made, with the window of page 1.
    pub(crate) fn window(&self, filter: &Filter) -> Filter {
        let mut f = filter.clone();
        for (bound, instant) in filter.written.keys().zip(&self.bounds) {
            *f.instant_mut(*bound) = Some(*instant);
        }
        f
    }
}

impl fmt::Display for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let wire = Wire {
            k: (self.key.at, hex::encode(self.key.id.0)),
            p: self.key.place,
            f: hex::encode(self.hash),
            b: self.bounds.clone(),
        };
        f.write_str(&encode(&wire))
    }
}

/// The JSON `T` of a cursor from its text; `400 invalid-filter` for a text that is none, or over `MAX_BYTES`.
pub(crate) fn decode<T: DeserializeOwned>(text: &str) -> Result<T, ReadError> {
    if text.len() > MAX_CHARS {
        return Err(bad("longer than 512 bytes"));
    }
    let bytes = from_b64url(text).ok_or_else(|| bad("not base64url without padding"))?;
    serde_json::from_slice(&bytes).map_err(|_| not_one())
}

/// The text of the cursor `wire`, a struct of numbers and strings: `serde_json` has no error to give for one.
pub(crate) fn encode(wire: &impl Serialize) -> String {
    b64url(&serde_json::to_vec(wire).unwrap_or_default())
}

/// The refusal of a text that no page gave.
pub(crate) fn not_one() -> ReadError {
    bad("not a cursor of a page")
}

fn bad(reason: &str) -> ReadError {
    invalid(vec![ProblemField::new("cursor", reason.to_owned())])
}

/// The filter of a list that is no `Filter`: each field that the caller gave, by name.
pub(crate) type Fields = BTreeMap<&'static str, Value>;

/// The JSON of a cursor of such a list, whose key is a `K`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Of<K> {
    k: K,
    f: String,
}

/// `next` after the item of key `k` on a page of `filter`.
pub(crate) fn next<K: Serialize>(k: &K, filter: &Fields) -> String {
    let f = hash(filter);
    encode(&Of { k, f })
}

/// The key of `text`, a `next` of a page of `filter`; `400 cursor-filter-mismatch` for a cursor of another filter, whose
/// key can have another form.
pub(crate) fn read<K: DeserializeOwned>(text: &str, filter: &Fields) -> Result<K, ReadError> {
    let cursor: Of<Value> = decode(text)?;
    if cursor.f != hash(filter) {
        return Err(ReadError::CursorFilterMismatch);
    }
    serde_json::from_value(cursor.k).map_err(|_| not_one())
}

/// The filter hash of a cursor as its JSON holds it: `filter` is an object or an array of numbers and strings, whose
/// JSON has one text.
pub(crate) fn hash(filter: &impl Serialize) -> String {
    hex::encode(digest(&serde_json::to_vec(filter).unwrap_or_default()))
}

/// The filter hash of the canonical JSON `json`: the first 8 bytes of its BLAKE3.
pub(crate) fn digest(json: &[u8]) -> [u8; 8] {
    let mut out = [0u8; 8];
    out.copy_from_slice(&blake3::hash(json).as_bytes()[..8]);
    out
}

/// 64 lower-case hex characters.
fn hex32(text: &str) -> Option<[u8; 32]> {
    lower_hex(text, 64).and_then(|b| b.try_into().ok())
}

/// 16 lower-case hex characters.
fn hex8(text: &str) -> Option<[u8; 8]> {
    lower_hex(text, 16).and_then(|b| b.try_into().ok())
}

/// The bytes of exactly `chars` lower-case hex characters: the form this module writes, and no other spelling.
fn lower_hex(text: &str, chars: usize) -> Option<Vec<u8>> {
    let ok = text.len() == chars && text.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'));
    ok.then(|| hex::decode(text).ok()).flatten()
}

const B64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// base64url with no padding (RFC 4648, section 5).
pub(crate) fn b64url(bytes: &[u8]) -> String {
    let mut out = String::with_capacity((bytes.len() * 4).div_ceil(3));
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

/// The bytes of a base64url text with no padding, as `b64url` writes it; `None` for any other text, so one cursor has
/// one spelling.
fn from_b64url(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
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

#[cfg(test)]
mod tests;
