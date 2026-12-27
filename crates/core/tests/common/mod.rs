//! Helpers shared by the tests of `core`.
// Each test binary uses a part of this module. clippy.toml allows unwrap in #[test] functions only; these
// helpers are test code too.
#![allow(dead_code, clippy::unwrap_used, clippy::panic)]

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::{Method, Received, RelayId, SessionId};

pub(crate) mod generate;

/// `max_event_size` at its start value, 512 KiB (docs/spec/config.md#event-size).
pub(crate) const MAX_EVENT_SIZE: u32 = 512 * 1024;

/// A live copy whose permit takes its received size from a live pool of exactly that size.
pub(crate) fn received(raw: impl Into<bytes::Bytes>) -> Received {
    let raw: bytes::Bytes = raw.into();
    let len = u64::try_from(raw.len()).unwrap();
    let permit = Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap();
    Received {
        relay: RelayId(7),
        session: SessionId(11),
        method: Method::Live,
        access: bigbrotr_core::Access::Anon,
        raw,
        recv_ms: 1_765_000_000_000,
        permit,
    }
}

/// Standard base64 (RFC 4648) with padding; the test data only.
pub(crate) fn base64(s: &str) -> Vec<u8> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes().filter(|&c| c != b'=') {
        let v = ALPHABET
            .iter()
            .position(|&a| a == c)
            .unwrap_or_else(|| panic!("not base64: {c}"));
        acc = (acc << 6) | u32::try_from(v).unwrap();
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((acc >> bits) & 0xff).unwrap());
        }
    }
    out
}

/// Signs events the way a Nostr client does: the id from the `nostr` crate (its own serialization, not ours), the
/// BIP-340 signature from `secp256k1`. The reference side of the tests.
pub(crate) struct Signer {
    keypair: secp256k1::Keypair,
    pubkey: nostr::prelude::PublicKey,
}

impl Signer {
    /// A test key from one seed byte (1 to 255), used by these tests only.
    pub(crate) fn new(seed: u8) -> Self {
        let keypair = secp256k1::Keypair::from_secret_bytes([seed; 32]).unwrap();
        let pubkey = nostr::prelude::PublicKey::from_byte_array(
            keypair.x_only_public_key().0.to_byte_array(),
        );
        Self { keypair, pubkey }
    }

    /// The compact JSON of a signed event; every tag holds at least one value (the `nostr` crate refuses an
    /// empty tag).
    pub(crate) fn sign(
        &self,
        created_at: u64,
        kind: u16,
        tags: &[Vec<String>],
        content: &str,
    ) -> String {
        let tags: Vec<nostr::prelude::Tag> = tags
            .iter()
            .map(|t| nostr::prelude::Tag::parse(t.clone()).unwrap())
            .collect();
        let (created_at, kind) = (
            nostr::prelude::Timestamp::from_secs(created_at),
            nostr::prelude::Kind::from_u16(kind),
        );
        let id = nostr::prelude::EventId::compute(
            &self.pubkey,
            &created_at,
            &kind,
            &nostr::prelude::Tags::from_list(tags.clone()),
            content,
        );
        let sig = secp256k1::schnorr::sign_no_aux_rand(id.as_bytes(), &self.keypair);
        let sig = nostr::prelude::Signature::from_byte_array(sig.to_byte_array());
        nostr::prelude::Event::new(id, self.pubkey, created_at, kind, tags, content, sig).as_json()
    }
}

impl Signer {
    /// An event whose preimage is written here by hand, for a form that the `nostr` crate does not build. `tags`
    /// and `content` are JSON text, as NIP-01 serializes them.
    pub(crate) fn sign_json(
        &self,
        created_at: u64,
        kind: u16,
        tags: &str,
        content: &str,
    ) -> String {
        use sha2::Digest;
        let pk = hex::encode(self.keypair.x_only_public_key().0.to_byte_array());
        let preimage = format!("[0,\"{pk}\",{created_at},{kind},{tags},{content}]");
        let id: [u8; 32] = sha2::Sha256::digest(preimage.as_bytes()).into();
        let sig = secp256k1::schnorr::sign_no_aux_rand(&id, &self.keypair).to_byte_array();
        format!(
            "{{\"id\":\"{}\",\"pubkey\":\"{pk}\",\"created_at\":{created_at},\"kind\":{kind},\"tags\":{tags},\"content\":{content},\"sig\":\"{}\"}}",
            hex::encode(id),
            hex::encode(sig)
        )
    }
}

/// The verdict of the reference: the `nostr` crate parses the bytes, then checks the id and the signature.
pub(crate) fn nostr_admits(raw: &[u8]) -> bool {
    nostr::prelude::Event::from_json(raw).is_ok_and(|e| e.verify().is_ok())
}

/// The strings of a JSON text rewritten: `with(c)` gives the text that replaces the character `c`, or `None` to
/// keep it. The escapes that the text already has stay as they are.
pub(crate) fn map_strings(json: &str, mut with: impl FnMut(char) -> Option<String>) -> String {
    let mut out = String::with_capacity(json.len());
    let (mut in_str, mut esc, mut hex) = (false, false, 0);
    for c in json.chars() {
        if !in_str {
            in_str = c == '"';
            out.push(c);
        } else if hex > 0 {
            hex -= 1;
            out.push(c);
        } else if esc {
            (esc, hex) = (false, if c == 'u' { 4 } else { 0 });
            out.push(c);
        } else if c == '\\' || c == '"' {
            (esc, in_str) = (c == '\\', c == '\\');
            out.push(c);
        } else {
            match with(c) {
                Some(text) => out.push_str(&text),
                None => out.push(c),
            }
        }
    }
    out
}

/// `c` as `\uXXXX`, a surrogate pair for a character outside the BMP.
pub(crate) fn utf16_escape(c: char, upper: bool) -> String {
    let mut units = [0u16; 2];
    c.encode_utf16(&mut units)
        .iter()
        .map(|u| {
            if upper {
                format!("\\u{u:04X}")
            } else {
                format!("\\u{u:04x}")
            }
        })
        .collect()
}

/// `ws()` before and after the text and around every structural character outside strings.
pub(crate) fn spread(json: &str, mut ws: impl FnMut() -> String) -> String {
    let mut out = ws();
    let (mut in_str, mut esc) = (false, false);
    for c in json.chars() {
        if in_str {
            out.push(c);
            (esc, in_str) = (!esc && c == '\\', esc || c != '"');
            continue;
        }
        if matches!(c, '}' | ']') {
            out.push_str(&ws());
        }
        out.push(c);
        in_str = c == '"';
        if matches!(c, '{' | '[' | ',' | ':') {
            out.push_str(&ws());
        }
    }
    out + &ws()
}
