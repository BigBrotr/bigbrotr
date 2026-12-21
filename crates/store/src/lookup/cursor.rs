//! The cursor of docs/spec/api.md#pagination, one form for every page of the lookups: base64url with no padding of
//! `{"k": <the sort key of the last item given>, "f": <the hash of the filter>}`. A page reads only a cursor whose
//! hash is the one of its own filter.

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A filter as its hash reads it: each field that the caller gave, by name. The map writes the keys in their order.
pub(super) type Fields = BTreeMap<&'static str, Value>;

#[derive(Serialize, Deserialize)]
struct Cursor<K> {
    k: K,
    f: String,
}

/// The first 8 bytes of BLAKE3 over the canonical JSON of `filter` (keys in their order, no space), as 16 lower-case
/// hex characters.
pub(super) fn hash(filter: &Fields) -> String {
    // a map of strings, numbers and arrays of them: serde_json has no error to give for it
    let json = serde_json::to_vec(filter).unwrap_or_default();
    hex::encode(blake3::hash(&json).as_bytes().get(..8).unwrap_or_default())
}

/// `next`: the cursor of the item of key `k` on a page of the filter of hash `f`.
pub(super) fn next<K: Serialize>(k: K, f: &str) -> String {
    let c = Cursor { k, f: f.to_owned() };
    // numbers, strings and arrays of them: serde_json has no error to give for them
    b64url(&serde_json::to_vec(&c).unwrap_or_default())
}

/// The key of `cursor` when it is a cursor of the filter of hash `f`; `None` for any other text.
pub(super) fn key<K: DeserializeOwned>(cursor: &str, f: &str) -> Option<K> {
    let c: Cursor<K> = from_b64url(cursor).and_then(|json| serde_json::from_slice(&json).ok())?;
    (c.f == f).then_some(c.k)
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
