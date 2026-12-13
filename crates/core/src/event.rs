//! The strict event parser (steps 1 to 4 of docs/spec/collect.md#verification) and the canonical NIP-01
//! serialization that the id and the size are computed from.

use std::collections::HashSet;
use std::fmt;

use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::verify::Reject;
use crate::{Event, EventId, Kind, PubKey};

const FIELDS: [&str; 7] = [
    "id",
    "pubkey",
    "created_at",
    "kind",
    "tags",
    "content",
    "sig",
];

/// The bytes of the canonical event that the id preimage does not hold: the keys, the quotes and `id`, `pubkey`
/// and `sig` in hex (docs/spec/config.md#event-size).
pub(crate) const OUTSIDE_PREIMAGE: usize = 253;

/// An event that passed steps 1 to 4, and the count of unknown keys that were dropped (`extra_key`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parsed {
    pub event: Event,
    pub extra_keys: u32,
}

/// Steps 1 to 4: valid UTF-8 and JSON (`bad_json`), no key twice (`duplicate_key`), the seven fields
/// (`missing_field`), their forms (`bad_field`). The whole message is read before any later step judges it, so a
/// message that fails two steps gets the reason of the first.
pub fn parse(raw: &[u8]) -> Result<Parsed, Reject> {
    let text = std::str::from_utf8(raw).map_err(|_| Reject::BadJson)?;
    let Members(members) = serde_json::from_str(text).map_err(|_| Reject::BadJson)?;

    let mut seen = HashSet::with_capacity(members.len());
    if !members.iter().all(|(key, _)| seen.insert(key.as_str())) {
        return Err(Reject::DuplicateKey);
    }
    let mut fields: [Option<Value>; 7] = Default::default();
    let mut extra_keys = 0u32;
    for (key, value) in members {
        match (FIELDS.iter().position(|f| *f == key), value) {
            (Some(i), Some(value)) => fields[i] = Some(value),
            _ => extra_keys = extra_keys.saturating_add(1),
        }
    }
    let [
        Some(id),
        Some(pubkey),
        Some(created_at),
        Some(kind),
        Some(tags),
        Some(content),
        Some(sig),
    ] = fields
    else {
        return Err(Reject::MissingField);
    };

    let event = Event {
        id: EventId(hex_lower(&id)?),
        pubkey: PubKey(hex_lower(&pubkey)?),
        created_at: created_at.as_u64().ok_or(Reject::BadField)?,
        kind: Kind(
            kind.as_u64()
                .and_then(|k| u16::try_from(k).ok())
                .ok_or(Reject::BadField)?,
        ),
        tags: tag_lists(tags)?,
        content: match content {
            Value::String(s) => s,
            _ => return Err(Reject::BadField),
        },
        sig: hex_lower(&sig)?,
    };
    Ok(Parsed { event, extra_keys })
}

impl Event {
    /// `[0,"<pubkey>",<created_at>,<kind>,<tags>,"<content>"]` in compact JSON: the bytes the id hashes.
    pub(crate) fn id_preimage(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.content.len() + 128);
        out.extend_from_slice(b"[0,\"");
        out.extend_from_slice(hex::encode(self.pubkey.0).as_bytes());
        out.extend_from_slice(b"\",");
        out.extend_from_slice(self.created_at.to_string().as_bytes());
        out.push(b',');
        out.extend_from_slice(self.kind.0.to_string().as_bytes());
        out.push(b',');
        write_tags(&mut out, &self.tags);
        out.push(b',');
        write_string(&mut out, &self.content);
        out.push(b']');
        out
    }

    /// SHA-256 of the id preimage.
    pub fn computed_id(&self) -> EventId {
        EventId(Sha256::digest(self.id_preimage()).into())
    }

    /// The length of `to_json`, from the id preimage: the size that `max_event_size` limits.
    pub fn canonical_size(&self) -> usize {
        self.id_preimage().len() + OUTSIDE_PREIMAGE
    }

    /// The canonical compact NIP-01 object: the seven keys in the NIP-01 order, no whitespace, the escapes of
    /// `write_string`. The same event gives the same bytes from every relay.
    pub fn to_json(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.content.len() + 384);
        out.extend_from_slice(b"{\"id\":\"");
        out.extend_from_slice(hex::encode(self.id.0).as_bytes());
        out.extend_from_slice(b"\",\"pubkey\":\"");
        out.extend_from_slice(hex::encode(self.pubkey.0).as_bytes());
        out.extend_from_slice(b"\",\"created_at\":");
        out.extend_from_slice(self.created_at.to_string().as_bytes());
        out.extend_from_slice(b",\"kind\":");
        out.extend_from_slice(self.kind.0.to_string().as_bytes());
        out.extend_from_slice(b",\"tags\":");
        write_tags(&mut out, &self.tags);
        out.extend_from_slice(b",\"content\":");
        write_string(&mut out, &self.content);
        out.extend_from_slice(b",\"sig\":\"");
        out.extend_from_slice(hex::encode(self.sig).as_bytes());
        out.extend_from_slice(b"\"}");
        out
    }
}

fn write_tags(out: &mut Vec<u8>, tags: &[Vec<String>]) {
    out.push(b'[');
    for (i, tag) in tags.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        out.push(b'[');
        for (j, value) in tag.iter().enumerate() {
            if j > 0 {
                out.push(b',');
            }
            write_string(out, value);
        }
        out.push(b']');
    }
    out.push(b']');
}

/// A JSON string as NIP-01 signers write it (JSON.stringify, serde_json): `"` and `\` escaped, the control
/// characters as `\b \t \n \f \r` or `\u00xx` (lower-case hex), every other character as its UTF-8 bytes
/// (U+2028 and U+007F included).
fn write_string(out: &mut Vec<u8>, s: &str) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(b'"');
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let short = match b {
            b'"' => b'"',
            b'\\' => b'\\',
            0x08 => b'b',
            b'\t' => b't',
            b'\n' => b'n',
            0x0c => b'f',
            b'\r' => b'r',
            0x00..=0x1f => b'u',
            _ => continue,
        };
        out.extend_from_slice(&bytes[start..i]);
        out.push(b'\\');
        out.push(short);
        if short == b'u' {
            out.extend_from_slice(&[
                b'0',
                b'0',
                HEX[usize::from(b >> 4)],
                HEX[usize::from(b & 0xf)],
            ]);
        }
        start = i + 1;
    }
    out.extend_from_slice(&bytes[start..]);
    out.push(b'"');
}

/// `N` bytes from exactly `2N` lower-case hex digits.
fn hex_lower<const N: usize>(value: &Value) -> Result<[u8; N], Reject> {
    let s = value.as_str().ok_or(Reject::BadField)?;
    if s.len() != 2 * N || !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(Reject::BadField);
    }
    let mut out = [0u8; N];
    hex::decode_to_slice(s, &mut out).map_err(|_| Reject::BadField)?;
    Ok(out)
}

/// `tags`: a list of lists of strings; an empty list and an empty tag are lists of strings too.
fn tag_lists(tags: Value) -> Result<Vec<Vec<String>>, Reject> {
    let Value::Array(tags) = tags else {
        return Err(Reject::BadField);
    };
    tags.into_iter()
        .map(|tag| {
            let Value::Array(values) = tag else {
                return Err(Reject::BadField);
            };
            values
                .into_iter()
                .map(|v| match v {
                    Value::String(s) => Ok(s),
                    _ => Err(Reject::BadField),
                })
                .collect()
        })
        .collect()
}

/// The members of the top-level object in their order, repeated keys kept. The value of one of the seven fields
/// is decoded whole, so a broken string in it (a lone surrogate) is `bad_json`; the value of any other key is only
/// checked for JSON syntax and dropped.
struct Members(Vec<(String, Option<Value>)>);

impl<'de> Deserialize<'de> for Members {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(MembersVisitor)
    }
}

struct MembersVisitor;

impl<'de> Visitor<'de> for MembersVisitor {
    type Value = Members;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an event object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Members, A::Error> {
        let mut members = Vec::with_capacity(FIELDS.len());
        while let Some(key) = map.next_key::<String>()? {
            let value = if FIELDS.contains(&key.as_str()) {
                Some(map.next_value::<Value>()?)
            } else {
                map.next_value::<IgnoredAny>()?;
                None
            };
            members.push((key, value));
        }
        Ok(Members(members))
    }
}
