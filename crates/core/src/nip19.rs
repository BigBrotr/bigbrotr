//! Every form of an event or author reference that a person pastes (docs/spec/api.md#conventions,
//! docs/spec/cli.md#grammar): 64 lowercase hex, `note1…`, `nevent1…`, `npub1…`, `nprofile1…`, `naddr1…` (NIP-19)
//! and the coordinate `kind:pubkey:d` (NIP-01). One `Input`, or one `Bad` reason that never holds the input.
//! The `nsec1…` form of a secret key is no reference: `decode` refuses it, and `nsec` reads and writes it for the key
//! files (docs/spec/security.md#secrets).
//! Bech32 is BIP-173 (not bech32m) without the limit of 90 characters, which NIP-19 lifts; the limit is the
//! 1 KiB of an event reference (docs/spec/security.md#input-limits).

use std::fmt;

use crate::policy::KindClass;
use crate::{EventId, Kind, PubKey};

/// The longest reference in bytes (docs/spec/security.md#input-limits).
const MAX_LEN: usize = 1024;

/// What a reference names.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Input {
    /// `note1…` or `nevent1…`.
    Event(EventId),
    /// `npub1…` or `nprofile1…`.
    Author(PubKey),
    /// `naddr1…` or `kind:pubkey:d`.
    Address(Coordinate),
    // docs/spec/api.md#conventions.
    /// 64 lowercase hex: an event id on an event route; the web box tries it as an author too.
    Hex(EventId),
}

/// A replaceable event is (kind, pubkey) with `d` empty; an addressable event is (kind, pubkey, d)
/// (docs/spec/data.md#current-state). `decode` gives no other coordinate.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Coordinate {
    pub kind: Kind,
    pub pubkey: PubKey,
    pub d: String,
}

/// Why a reference or an `nsec1…` key is refused. A closed set: the CLI and the API name the reason, never the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Bad {
    /// More than `MAX_LEN` bytes.
    TooLong,
    /// Not a valid bech32 string: a character outside the alphabet, a wrong checksum, or bad padding.
    Checksum,
    /// Upper and lower case letters in one bech32 string (BIP-173).
    MixedCase,
    /// Not one of the forms: another bech32 prefix, or no form at all.
    Prefix,
    /// The bech32 payload is not what its prefix holds: a length, a missing or repeated field, a `d` that is not
    /// UTF-8.
    Tlv,
    /// An id or key that is not 64 lowercase hex characters.
    Hex,
    /// A kind outside the replaceable and addressable ranges, a replaceable kind with a non-empty `d`, or a
    /// `kind:pubkey:d` that is not three fields with a decimal kind.
    Coordinate,
    /// `nsec1…` given to `decode`: a secret key is no reference. Refused before its case or checksum is read, so its
    /// bytes are never read.
    SecretKey,
    /// An `nsec1…` whose 32 bytes are no secret key: zero, or at or above the order of the secp256k1 group.
    KeyRange,
}

impl fmt::Display for Bad {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Bad::TooLong => "too_long",
            Bad::Checksum => "checksum",
            Bad::MixedCase => "mixed_case",
            Bad::Prefix => "prefix",
            Bad::Tlv => "tlv",
            Bad::Hex => "hex",
            Bad::Coordinate => "coordinate",
            Bad::SecretKey => "secret_key",
            Bad::KeyRange => "key_range",
        })
    }
}

impl std::error::Error for Bad {}

/// What an event and an author are called, and their bech32 forms, for `Bad::words`.
pub const EVENT_FORMS: [&str; 2] = ["an id", "note1…, nevent1… or naddr1…"];
pub const AUTHOR_FORMS: [&str; 2] = ["a pubkey", "npub1… or nprofile1…"];

impl Bad {
    /// Why `text` names nothing: what the object, `what` (`an id`, `a pubkey`), has as hex and as one of its `forms`, and
    /// how long `text` is, never `text` itself.
    pub fn words(self, text: &str, [what, forms]: [&str; 2]) -> String {
        let long = text.chars().count();
        match self {
        Bad::Hex if text.contains(':') => {
            "the pubkey of kind:pubkey:d has 64 lowercase hex characters".to_owned()
        }
        Bad::Hex if long == 64 => {
            format!("{what} has lowercase hex characters, and this has uppercase ones")
        }
        Bad::Hex => format!("{what} has 64 hex characters, and this has {long}"),
        Bad::MixedCase => "this mixes uppercase and lowercase letters".to_owned(),
        Bad::Coordinate => {
            "kind:pubkey:d has the kind of a replaceable event, with no d, or of an addressable one"
                .to_owned()
        }
        Bad::SecretKey => {
            "this is a secret key, which names nothing: never give it to a command as an argument"
                .to_owned()
        }
        Bad::TooLong | Bad::Checksum | Bad::Prefix | Bad::Tlv | Bad::KeyRange => format!(
            "{what} has 64 hex characters, or is a whole {forms}; this has {long} characters and is neither"
        ),
    }
    }
}

/// The fewest characters that a part of an id has: 32 bits.
const SHORT: usize = 8;

/// An event by a part of its id, as a table prints it: `c25bcd77…ea93`, or its first characters alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShortId {
    /// 8 to 63 lowercase hex.
    pub head: String,
    /// The last characters; empty when they are not given.
    pub tail: String,
}

impl ShortId {
    /// `None` for any other text, a whole id too.
    pub fn read(text: &str) -> Option<ShortId> {
        let (head, tail) = text
            .split_once('…')
            .or_else(|| text.split_once("..."))
            .unwrap_or((text, ""));
        let is_hex = |part: &str| part.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        let is_short = head.len() >= SHORT && head.len() + tail.len() < 64;
        (is_short && is_hex(head) && is_hex(tail)).then(|| ShortId {
            head: head.to_owned(),
            tail: tail.to_owned(),
        })
    }
}

/// The short form of an id or of an `npub1…`, its first 8 and its last 4 characters. `ShortId::read` reads that of an id.
pub fn short(id: &str) -> String {
    let ends = id.get(..SHORT).zip(id.get(id.len().saturating_sub(4)..));
    match ends {
        Some((head, tail)) if id.len() > SHORT + 5 => format!("{head}…{tail}"),
        _ => id.to_owned(),
    }
}

/// The bech32 prefixes of NIP-19 that name an event, an author or an address.
#[derive(Clone, Copy)]
enum Prefix {
    Note,
    Npub,
    Nevent,
    Nprofile,
    Naddr,
}

impl Prefix {
    fn of(hrp: &str) -> Option<Prefix> {
        Some(match hrp {
            "note" => Prefix::Note,
            "npub" => Prefix::Npub,
            "nevent" => Prefix::Nevent,
            "nprofile" => Prefix::Nprofile,
            "naddr" => Prefix::Naddr,
            _ => return None,
        })
    }
}

/// The TLV types of NIP-19.
const SPECIAL: u8 = 0;
const AUTHOR: u8 = 2;
const KIND: u8 = 3;

/// One reference, in any form above. Leading or trailing spaces are not trimmed: the caller trims.
pub fn decode(s: &str) -> Result<Input, Bad> {
    if s.len() > MAX_LEN {
        return Err(Bad::TooLong);
    }
    // No bech32 string and no hex string holds ':'.
    if s.contains(':') {
        return coordinate_text(s).map(Input::Address);
    }
    // No prefix of NIP-19 is made of hex digits only.
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return hex32(s).map(|id| Input::Hex(EventId(id)));
    }
    // A secret key: refused before its case or checksum is read, so its bytes are never read.
    if s.as_bytes()
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"nsec1"))
    {
        return Err(Bad::SecretKey);
    }
    let (prefix, payload) = bech32_decode(s, Prefix::of)?;
    match prefix {
        Prefix::Note => Ok(Input::Event(EventId(bytes32(&payload)?))),
        Prefix::Npub => Ok(Input::Author(PubKey(bytes32(&payload)?))),
        Prefix::Nevent => Ok(Input::Event(EventId(special32(&payload)?))),
        Prefix::Nprofile => Ok(Input::Author(PubKey(special32(&payload)?))),
        Prefix::Naddr => naddr(&payload).map(Input::Address),
    }
}

/// The canonical form: `note1…`, `npub1…`, 64 lowercase hex, `kind:pubkey:d`. `decode` gives the input back.
/// An address is written as text, not as `naddr1…`: a TLV holds at most 255 bytes of `d`, the text form any `d`.
pub fn encode(input: &Input) -> String {
    match input {
        Input::Event(id) => bech32_encode("note", &id.0),
        Input::Author(pubkey) => bech32_encode("npub", &pubkey.0),
        Input::Hex(id) => hex::encode(id.0),
        Input::Address(c) => format!("{}:{}:{}", c.kind.0, hex::encode(c.pubkey.0), c.d),
    }
}

/// `kind:pubkey:d`, split at the first two colons, so `d` may hold ':'. The kind is decimal with no sign and no
/// leading zero, so that `encode` writes the input back.
fn coordinate_text(s: &str) -> Result<Coordinate, Bad> {
    let mut parts = s.splitn(3, ':');
    let (Some(kind), Some(pubkey), Some(d)) = (parts.next(), parts.next(), parts.next()) else {
        return Err(Bad::Coordinate);
    };
    // A sign or a leading zero parses, but encode would not write it back.
    let decimal =
        kind.bytes().all(|b| b.is_ascii_digit()) && (kind == "0" || !kind.starts_with('0'));
    let kind: u32 = match kind.parse() {
        Ok(k) if decimal => k,
        _ => return Err(Bad::Coordinate),
    };
    coordinate(kind, PubKey(hex32(pubkey)?), d.to_string())
}

/// The coordinate rule of docs/spec/data.md#current-state.
fn coordinate(kind: u32, pubkey: PubKey, d: String) -> Result<Coordinate, Bad> {
    let kind = Kind(u16::try_from(kind).map_err(|_| Bad::Coordinate)?);
    match kind.class() {
        Some(KindClass::Addressable) => {}
        Some(KindClass::Replaceable) if d.is_empty() => {}
        _ => return Err(Bad::Coordinate),
    }
    Ok(Coordinate { kind, pubkey, d })
}

/// 32 bytes from exactly 64 lowercase hex characters.
fn hex32(s: &str) -> Result<[u8; 32], Bad> {
    let lower = s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    let mut out = [0; 32];
    if lower && hex::decode_to_slice(s, &mut out).is_ok() {
        Ok(out)
    } else {
        Err(Bad::Hex)
    }
}

fn bytes32(payload: &[u8]) -> Result<[u8; 32], Bad> {
    payload.try_into().map_err(|_| Bad::Tlv)
}

/// The TLV entries of a payload, in order. A truncated entry is refused.
fn tlv(mut payload: &[u8]) -> Result<Vec<(u8, &[u8])>, Bad> {
    let mut entries = Vec::new();
    while let [t, len, rest @ ..] = payload {
        let value = rest.get(..usize::from(*len)).ok_or(Bad::Tlv)?;
        entries.push((*t, value));
        payload = &rest[value.len()..];
    }
    if payload.is_empty() {
        Ok(entries)
    } else {
        Err(Bad::Tlv)
    }
}

/// The value of the one entry of type `t`. Missing or repeated: refused, since two values would be two answers.
/// Every other type (relay hints, the author and kind hints of `nevent`, unknown types) is skipped (NIP-19).
fn only<'a>(entries: &[(u8, &'a [u8])], t: u8) -> Result<&'a [u8], Bad> {
    let mut found = entries.iter().filter(|(typ, _)| *typ == t);
    match (found.next(), found.next()) {
        (Some((_, value)), None) => Ok(value),
        _ => Err(Bad::Tlv),
    }
}

/// The 32 bytes of TLV 0 of an `nevent` or `nprofile`.
fn special32(payload: &[u8]) -> Result<[u8; 32], Bad> {
    bytes32(only(&tlv(payload)?, SPECIAL)?)
}

/// `naddr`: TLV 0 is `d` (UTF-8), 2 the author, 3 the kind as a 32-bit big-endian number.
fn naddr(payload: &[u8]) -> Result<Coordinate, Bad> {
    let entries = tlv(payload)?;
    let d = String::from_utf8(only(&entries, SPECIAL)?.to_vec()).map_err(|_| Bad::Tlv)?;
    let pubkey = PubKey(bytes32(only(&entries, AUTHOR)?)?);
    let kind: [u8; 4] = only(&entries, KIND)?.try_into().map_err(|_| Bad::Tlv)?;
    coordinate(u32::from_be_bytes(kind), pubkey, d)
}

/// The bech32 alphabet (BIP-173): the character of each 5-bit value.
const CHARSET: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";

/// A BIP-173 string: its prefix, as `prefix` names it (`None`: an unknown prefix), and its payload in bytes.
fn bech32_decode<P>(s: &str, prefix: impl Fn(&str) -> Option<P>) -> Result<(P, Vec<u8>), Bad> {
    if s.bytes().any(|b| b.is_ascii_uppercase()) && s.bytes().any(|b| b.is_ascii_lowercase()) {
        return Err(Bad::MixedCase);
    }
    let lower = s.to_ascii_lowercase();
    // '1' is not in the alphabet, so the last '1' ends the prefix.
    let (hrp, data) = lower.rsplit_once('1').ok_or(Bad::Prefix)?;
    let prefix = prefix(hrp).ok_or(Bad::Prefix)?;
    let values: Vec<u8> = data
        .bytes()
        .map(|c| {
            CHARSET
                .iter()
                .position(|&a| a == c)
                .and_then(|v| u8::try_from(v).ok())
        })
        .collect::<Option<_>>()
        .ok_or(Bad::Checksum)?;
    let body = values.len().checked_sub(6).ok_or(Bad::Checksum)?;
    if polymod(hrp_expand(hrp).chain(values.iter().copied())) != 1 {
        return Err(Bad::Checksum);
    }
    Ok((prefix, to_bytes(&values[..body]).ok_or(Bad::Checksum)?))
}

fn bech32_encode(hrp: &str, payload: &[u8]) -> String {
    let values = to_five(payload);
    let check = polymod(hrp_expand(hrp).chain(values.iter().copied()).chain([0; 6])) ^ 1;
    let mut out = String::with_capacity(hrp.len() + 1 + values.len() + 6);
    out.push_str(hrp);
    out.push('1');
    let checksum = (0..6)
        .rev()
        .map(|i| (check >> (5 * i)).to_le_bytes()[0] & 31);
    for v in values.iter().copied().chain(checksum) {
        out.push(char::from(CHARSET[usize::from(v)]));
    }
    out
}

/// The BCH checksum of BIP-173 over 5-bit values.
fn polymod(values: impl Iterator<Item = u8>) -> u32 {
    const GEN: [u32; 5] = [
        0x3b6a_57b2,
        0x2650_8e6d,
        0x1ea1_19fa,
        0x3d42_33dd,
        0x2a14_62b3,
    ];
    let mut chk: u32 = 1;
    for v in values {
        let top = chk >> 25;
        chk = ((chk & 0x01ff_ffff) << 5) ^ u32::from(v);
        for (i, g) in GEN.iter().enumerate() {
            if (top >> i) & 1 == 1 {
                chk ^= g;
            }
        }
    }
    chk
}

fn hrp_expand(hrp: &str) -> impl Iterator<Item = u8> + '_ {
    let hrp = hrp.as_bytes();
    hrp.iter()
        .map(|c| c >> 5)
        .chain([0])
        .chain(hrp.iter().map(|c| c & 31))
}

/// 8-bit bytes from 5-bit values, without padding: fewer than 5 bits left over, all zero (BIP-173), so each
/// payload has one string.
fn to_bytes(values: &[u8]) -> Option<Vec<u8>> {
    let (mut acc, mut bits) = (0u32, 0u32);
    let mut out = Vec::with_capacity(values.len() * 5 / 8);
    for &v in values {
        acc = ((acc << 5) | u32::from(v)) & 0xfff;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits).to_le_bytes()[0]);
        }
    }
    (bits < 5 && acc & ((1 << bits) - 1) == 0).then_some(out)
}

/// 5-bit values from bytes, the last one padded with zero bits.
fn to_five(payload: &[u8]) -> Vec<u8> {
    let (mut acc, mut bits) = (0u32, 0u32);
    let mut out = Vec::with_capacity(payload.len().div_ceil(5) * 8);
    for &b in payload {
        acc = ((acc << 8) | u32::from(b)) & 0xfff;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push((acc >> bits).to_le_bytes()[0] & 31);
        }
    }
    if bits > 0 {
        out.push((acc << (5 - bits)).to_le_bytes()[0] & 31);
    }
    out
}

/// The `nsec1…` form of a secret key (NIP-19): a form of a key file (docs/spec/security.md#secrets). Not a reference,
/// so its own functions: `decode` above refuses it.
pub mod nsec {
    use super::{Bad, bech32_decode, bech32_encode, bytes32};
    use crate::sign::SecretKey;

    /// A secret key from its `nsec1…` form, in lower or upper case (BIP-173). Spaces and a final newline are not
    /// trimmed: the reader of the file trims.
    pub fn decode(s: &str) -> Result<SecretKey, Bad> {
        let (_, payload) = bech32_decode(s, |hrp| (hrp == "nsec").then_some(()))?;
        SecretKey::from_bytes(bytes32(&payload)?).ok_or(Bad::KeyRange)
    }

    /// The `nsec1…` form in lower case, which `decode` reads back.
    pub fn encode(key: &SecretKey) -> String {
        bech32_encode("nsec", &key.to_bytes())
    }
}
