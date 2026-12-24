//! Keys and signing (docs/spec/security.md#secrets, docs/spec/census.md#keys): the secret key of a key file and its
//! public key, and the `Signer` that signs the events of this installation. Its `nsec1…` form is `nip19::nsec`. The
//! NIP-85 service key of a view is derived here from `nip85_key` (docs/spec/nip85.md#service-key).

use std::collections::BTreeSet;
use std::fmt;

use sha2::{Digest, Sha256};

use crate::nip19::{self, Input};
use crate::{Event, EventId, Kind, PubKey};

/// The clock of the host may be off by this much while this installation signs for the network, in seconds (start value,
/// docs/spec/nip66.md#enable, "The clock").
pub const CLOCK_LIMIT_S: i64 = 60;

/// Whether an event may be signed now for the network, whatever signs it: an own event, a probe event, an AUTH. `offset_s`
/// is the offset of the clock of the host, the one that `status` shows and the alert `ClockOffset` reads. An offset that
/// is not known is not a wrong one.
pub fn may_sign(offset_s: Option<i64>) -> bool {
    offset_s.is_none_or(|s| s.unsigned_abs() <= CLOCK_LIMIT_S.unsigned_abs())
}

/// A secret key of BIP-340: 32 bytes, big-endian, a number from 1 to n - 1, with n the order of the secp256k1 group.
/// `Debug` shows no byte of it, and it has no `Display`, no serde form and no `Clone`, so it reaches no log, error
/// text, document or test output by mistake. `==` takes the same time for each pair of keys.
#[derive(PartialEq, Eq)]
pub struct SecretKey(secp256k1::SecretKey);

impl SecretKey {
    /// `None` for zero and for each number at or above the group order: no public key exists for them.
    pub fn from_bytes(bytes: [u8; 32]) -> Option<SecretKey> {
        secp256k1::SecretKey::from_secret_bytes(bytes)
            .ok()
            .map(SecretKey)
    }

    /// The x-only public key (BIP-340): the `pubkey` of each event that this key signs.
    pub fn public_key(&self) -> PubKey {
        PubKey(self.0.x_only_public_key().0.to_byte_array())
    }

    /// The 32 bytes, for the `nsec1…` form and for `Nip85Secret` only.
    pub(crate) fn to_bytes(&self) -> [u8; 32] {
        self.0.to_secret_bytes()
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKey(..)")
    }
}

/// 32 bytes that are no secret key: zero, or not below the order of secp256k1. It holds none of the bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadKey;

impl fmt::Display for BadKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("no secret key: zero, or not below the order of secp256k1")
    }
}

impl std::error::Error for BadKey {}

/// The fields of an event that the signer does not compute: `sign` adds `pubkey`, `id` and `sig`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Template {
    pub created_at: u64,
    pub kind: Kind,
    pub tags: Vec<Vec<String>>,
    pub content: String,
}

/// Signs events with one key (BIP-340). It holds no random source: the caller passes the auxiliary random bytes of
/// each signature, so the same template and bytes give the same event. Like `SecretKey`, it has no `Display`, no serde
/// form and no `Clone`; `Debug` shows the npub only. A second signer of one key comes only from the key again.
pub struct Signer(secp256k1::Keypair);

impl Signer {
    /// `BadKey` for zero and for each number at or above the group order.
    pub fn from_secret(secret: [u8; 32]) -> Result<Signer, BadKey> {
        SecretKey::from_bytes(secret)
            .map(Signer::from)
            .ok_or(BadKey)
    }

    /// The x-only public key: the `pubkey` of each event that this signer signs.
    pub fn public_key(&self) -> PubKey {
        PubKey(self.0.x_only_public_key().0.to_byte_array())
    }

    /// The event of `t` by this key: `id` is SHA-256 of its NIP-01 serialization, `sig` the BIP-340 signature of the
    /// id with the auxiliary random bytes `aux`.
    pub fn sign(&self, t: Template, aux: [u8; 32]) -> Event {
        let mut event = Event {
            id: EventId([0; 32]),
            pubkey: self.public_key(),
            created_at: t.created_at,
            kind: t.kind,
            tags: t.tags,
            content: t.content,
            sig: [0; 64],
        };
        event.id = event.computed_id();
        event.sig = self.signature(&event.id.0, aux);
        event
    }

    /// The BIP-340 signature of the SHA-256 of `MANIFEST.json`, whose bytes are `manifest`, with 32 zero bytes as the
    /// auxiliary bytes, so one manifest has one signature (docs/spec/data.md#export). `None` when the bytes are no JSON
    /// object: the id of an event is the SHA-256 of a text that starts with `[`, so no signature given here is one of
    /// an event.
    pub fn sign_manifest(&self, manifest: &[u8]) -> Option<[u8; 64]> {
        manifest
            .starts_with(b"{")
            .then(|| self.signature(&Sha256::digest(manifest), [0; 32]))
    }

    /// The BIP-340 signature of a message of any length. Private: the public doors sign a `Template` and a manifest, so
    /// no caller signs 32 bytes of a relay's choice, which can be the id of any event.
    fn signature(&self, msg: &[u8], aux: [u8; 32]) -> [u8; 64] {
        secp256k1::schnorr::sign_with_aux_rand(msg, &self.0, &aux).to_byte_array()
    }
}

/// The signer of a key that the key loader read from its file. It takes the key, so the caller keeps no copy of it.
impl From<SecretKey> for Signer {
    fn from(key: SecretKey) -> Signer {
        Signer(secp256k1::Keypair::from_secret_key(&key.0))
    }
}

impl fmt::Debug for Signer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let npub = nip19::encode(&Input::Author(self.public_key()));
        write!(f, "Signer({npub})")
    }
}

/// The NIP-85 secret `nip85_key` (docs/spec/nip85.md#service-key): 32 random bytes that never sign. Each service key
/// is derived from it. Like `SecretKey`, it has no `Display`, no serde form and no `Clone`, and `Debug` shows no byte.
pub struct Nip85Secret([u8; 32]);

impl Nip85Secret {
    /// Every value of 32 bytes is a secret: it is the input key of HKDF, not a number of the group.
    pub fn from_bytes(bytes: [u8; 32]) -> Nip85Secret {
        Nip85Secret(bytes)
    }
}

/// The secret of a key file, which holds it in the key format (docs/spec/security.md#secrets).
impl From<&SecretKey> for Nip85Secret {
    fn from(key: &SecretKey) -> Nip85Secret {
        Nip85Secret(key.to_bytes())
    }
}

impl fmt::Debug for Nip85Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Nip85Secret(..)")
    }
}

/// The salt of the derivation of every service key.
const SALT: &[u8] = b"bigbrotr/nip85/1";

/// The first byte of `info` for a view by a seed list. A later view type (a per-user view, 0x02) has another first
/// byte, so its `info` is never the `info` of a seed list and its key never the key of a seed list.
const VIEW_SEED_LIST: u8 = 0x01;

/// `rank_runs.algorithm` of the ranking that this build computes (docs/spec/statistics.md#rank).
pub const RANK_ALGORITHM: u16 = 1;

/// `rank_runs.seeds_hash`: SHA-256 of the seed keys, each 32 bytes, sorted in byte order, duplicates removed. The
/// order of `seeds` and a key listed twice change nothing.
pub fn seeds_hash(seeds: &[PubKey]) -> [u8; 32] {
    let set: BTreeSet<&PubKey> = seeds.iter().collect();
    set.iter()
        .fold(Sha256::new(), |hash, key| hash.chain_update(key.0))
        .finalize()
        .into()
}

/// The signer of the service key of one view: the seed set whose `seeds_hash` is given, and the algorithm `version`
/// (`rank_runs.algorithm`). HKDF-SHA256 of RFC 5869 with the salt `SALT`, the 32 bytes of `secret` and `info` =
/// view ‖ version (2 bytes, big-endian) ‖ seeds_hash ‖ counter, where the counter is the first byte from 0x00 whose
/// 32 bytes of output are a secret key. `BadKey` only when no counter byte gives one: each try fails with a chance of
/// about 3.7 × 10⁻³⁹.
pub fn derive_service_key(
    secret: &Nip85Secret,
    version: u16,
    seeds_hash: &[u8; 32],
) -> Result<Signer, BadKey> {
    let prk = extract(SALT, &secret.0);
    first_key(seed_list_info(version, seeds_hash), |info| {
        expand(&prk, info)
    })
    .map(Signer::from)
}

/// `info` of the view by a seed list, with the counter byte 0x00 at its end.
fn seed_list_info(version: u16, seeds_hash: &[u8; 32]) -> [u8; 36] {
    let mut info = [0; 36];
    info[0] = VIEW_SEED_LIST;
    info[1..3].copy_from_slice(&version.to_be_bytes());
    info[3..35].copy_from_slice(seeds_hash);
    info
}

/// The secret key of the first counter byte, from 0x00 up, for which `okm` of `info` with that last byte is one.
fn first_key(
    mut info: [u8; 36],
    mut okm: impl FnMut(&[u8; 36]) -> [u8; 32],
) -> Result<SecretKey, BadKey> {
    for counter in 0..=u8::MAX {
        info[35] = counter;
        if let Some(key) = SecretKey::from_bytes(okm(&info)) {
            return Ok(key);
        }
    }
    Err(BadKey)
}

/// HMAC-SHA256 (RFC 2104) of `parts` one after the other: no copy of the message is made.
fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    // The key fills a block of 64 bytes, then zeros; a longer key is hashed first (RFC 2104, section 2).
    let mut block = [0; 64];
    if key.len() > block.len() {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let inner = parts
        .iter()
        .fold(
            Sha256::new_with_prefix(block.map(|b| b ^ 0x36)),
            |hash, part| hash.chain_update(part),
        )
        .finalize();
    Sha256::new_with_prefix(block.map(|b| b ^ 0x5c))
        .chain_update(inner)
        .finalize()
        .into()
}

/// The extract step of HKDF (RFC 5869, section 2.2): the pseudorandom key of `ikm` under `salt`.
fn extract(salt: &[u8], ikm: &[u8]) -> [u8; 32] {
    hmac_sha256(salt, &[ikm])
}

/// The expand step of HKDF (RFC 5869, section 2.3): `L` bytes of output keying material of `prk` for `info`. A
/// service key takes 32 bytes, one block; the longer outputs are those of the RFC's test cases.
fn expand<const L: usize>(prk: &[u8; 32], info: &[u8]) -> [u8; L] {
    const { assert!(L <= 255 * 32, "RFC 5869: at most 255 blocks") };
    let mut okm = [0; L];
    let mut block = [0; 32];
    for (i, chunk) in (1..=u8::MAX).zip(okm.chunks_mut(32)) {
        let previous: &[u8] = if i == 1 { &[] } else { &block };
        block = hmac_sha256(prk, &[previous, info, &[i]]);
        chunk.copy_from_slice(&block[..chunk.len()]);
    }
    okm
}

/// Every row of the BIP-340 test vectors (bip-0340/test-vectors.csv of github.com/bitcoin/bips, committed as is). A row
/// with a secret key gives its public key and signs its message with its auxiliary bytes to the committed signature. A
/// row with a 32-byte message, the size of an event id, gets its verdict from `verify::signature`. Rows 15 to 18 sign
/// messages of 0, 1, 17 and 100 bytes: core checks no message but an event id, so their check is the signature equal
/// to the committed one. A test of this module, not of tests/sign.rs, because `signature` is private.
#[cfg(test)]
#[test]
fn bip340_vectors() {
    use crate::verify::{Reject, signature};

    let text = include_str!("../tests/data/bip340-test-vectors.csv");
    let hex = |s: &str| hex::decode(s).unwrap();
    let (mut signed, mut judged) = (Vec::new(), Vec::new());
    for line in text.lines().skip(1).filter(|l| !l.trim().is_empty()) {
        // index, secret key, public key, aux_rand, message, signature, verification result, comment
        let f: Vec<&str> = line.splitn(8, ',').collect();
        let index = f[0];
        let public = PubKey(hex(f[2]).try_into().unwrap());
        let (message, sig): (Vec<u8>, [u8; 64]) = (hex(f[4]), hex(f[5]).try_into().unwrap());
        if !f[1].is_empty() {
            let signer = Signer::from_secret(hex(f[1]).try_into().unwrap()).unwrap();
            assert_eq!(signer.public_key(), public, "vector {index}");
            let aux = hex(f[3]).try_into().unwrap();
            assert_eq!(signer.signature(&message, aux), sig, "vector {index}");
            signed.push(index);
        }
        if let Ok(id) = <[u8; 32]>::try_from(message.as_slice()) {
            let want = match f[6] {
                "TRUE" => Ok(()),
                "FALSE" => Err(Reject::BadSig),
                other => panic!("vector {index}: result {other}"),
            };
            assert_eq!(
                signature(&EventId(id), &public, &sig),
                want,
                "vector {index}: {}",
                f[7]
            );
            judged.push(index);
        }
    }
    assert_eq!(signed, ["0", "1", "2", "3", "15", "16", "17", "18"]);
    assert_eq!(judged, (0..15).map(|i| i.to_string()).collect::<Vec<_>>());
}

/// An output of HKDF that is no secret key, zero and then the order n of secp256k1 (SEC 2, section 2.4.1), makes the
/// derivation take the next counter byte, with the rest of `info` unchanged; n - 1, the largest secret key, is taken at
/// the first byte. Cap reached: when all 256 counter bytes give no key, the derivation is `BadKey` after trying each
/// once. Injected outputs, because the chance of one real retry is about 3.7 × 10⁻³⁹. A test of this module, because
/// `first_key` is private.
#[cfg(test)]
#[test]
fn counter_skips_invalid() {
    let mut order = [0; 32];
    hex::decode_to_slice(
        "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141",
        &mut order,
    )
    .unwrap();
    let start = seed_list_info(1, &[0x17; 32]);
    let prk = extract(SALT, &[0x42; 32]);

    let mut tried = Vec::new();
    let key = first_key(start, |info| {
        tried.push(*info);
        match info[35] {
            0 => [0; 32],
            1 => order,
            _ => expand(&prk, info),
        }
    })
    .unwrap();
    assert_eq!(tried.iter().map(|i| i[35]).collect::<Vec<_>>(), [0, 1, 2]);
    assert!(tried.iter().all(|i| i[..35] == start[..35]));
    let mut third = start;
    third[35] = 2;
    assert!(key == SecretKey::from_bytes(expand(&prk, &third)).unwrap());

    let mut largest = order;
    largest[31] -= 1;
    let mut calls = 0;
    let key = first_key(start, |_| {
        calls += 1;
        largest
    });
    assert!(key.is_ok_and(|k| k.to_bytes() == largest));
    assert_eq!(calls, 1);

    let mut counters = Vec::new();
    let none = first_key(start, |info| {
        counters.push(info[35]);
        [0xff; 32]
    });
    assert!(matches!(none, Err(BadKey)));
    assert_eq!(counters, (0..=u8::MAX).collect::<Vec<_>>());
}

/// Property: HKDF here is the HKDF of RFC 5869, and each row of the vector file gives its `info`, `seeds_hash`, secret
/// and service key, with counter 0x00 (docs/spec/nip85.md#service-key). Sources of truth: RFC 5869 appendix A, test
/// cases 1 to 3 (case 2 has a salt longer than the block of HMAC); tests/data/nip85-derivation.json, computed apart
/// with Python and OpenSSL (its `source` field), whose `seeds_hash`, first `info` and service keys equal the table
/// of the spec; the `nostr` crate, which gives the public key of each secret with its own secp256k1 build. In `mod
/// nip85`, so that the name is `nip85::derivation_vectors`, and here, because `info`, HKDF and the secret are private.
/// A failed comparison of a secret prints no byte of it.
#[cfg(test)]
mod nip85 {
    use nostr::prelude::{Keys, SecretKey as NostrSecretKey};
    use serde::Deserialize;

    use super::*;

    #[derive(Deserialize)]
    struct Vectors {
        salt: String,
        rows: Vec<Row>,
    }

    #[derive(Deserialize)]
    struct Row {
        nip85_key: String,
        seeds: Vec<String>,
        seeds_hash: String,
        version: u16,
        info: String,
        secret: String,
        service_key: String,
    }

    fn bytes<const L: usize>(hex: &str) -> [u8; L] {
        let mut out = [0; L];
        hex::decode_to_slice(hex, &mut out).unwrap();
        out
    }

    /// One test case of RFC 5869 appendix A: the PRK of `ikm` under `salt`, and the `L` bytes of OKM for `info`.
    fn rfc5869<const L: usize>(
        case: u8,
        ikm: &[u8],
        salt: &[u8],
        info: &[u8],
        prk: &str,
        okm: &str,
    ) {
        let got = extract(salt, ikm);
        assert_eq!(hex::encode(got), prk, "case {case}: PRK");
        assert_eq!(
            hex::encode(expand::<L>(&got, info)),
            okm,
            "case {case}: OKM"
        );
    }

    #[test]
    fn derivation_vectors() {
        let range = |a: u8, b: u8| (a..=b).collect::<Vec<u8>>();
        rfc5869::<42>(
            1,
            &[0x0b; 22],
            &range(0x00, 0x0c),
            &range(0xf0, 0xf9),
            "077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5",
            "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865",
        );
        rfc5869::<82>(
            2,
            &range(0x00, 0x4f),
            &range(0x60, 0xaf),
            &range(0xb0, 0xff),
            "06a6b88c5853361a06104c9ceb35b45cef760014904671014a193f40c15fc244",
            "b11e398dc80327a1c8e7f78c596a49344f012eda2d4efad8a050cc4c19afa97c59045a99cac7827271cb41c65e590e09da3275600c2f09b8367793a9aca3db71cc30c58179ec3e87c14c01d5c1f3434f1d87",
        );
        rfc5869::<42>(
            3,
            &[0x0b; 22],
            &[],
            &[],
            "19ef24a32c717b167f33a91d6f648bdf96596776afdb6377ac434c1c293ccb04",
            "8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d9d201395faa4b61a96c8",
        );

        let file: Vectors =
            serde_json::from_str(include_str!("../tests/data/nip85-derivation.json")).unwrap();
        assert_eq!(file.salt.as_bytes(), SALT);
        assert_eq!(file.rows.len(), 4);
        for (n, row) in (1..).zip(&file.rows) {
            let seeds: Vec<PubKey> = row.seeds.iter().map(|s| PubKey(bytes(s))).collect();
            let hash = seeds_hash(&seeds);
            assert_eq!(hex::encode(hash), row.seeds_hash, "row {n}");
            assert_eq!(
                hex::encode(seed_list_info(row.version, &hash)),
                row.info,
                "row {n}"
            );

            let nip85_key = bytes(&row.nip85_key);
            let prk = extract(SALT, &nip85_key);
            let mut tried = Vec::new();
            let key = first_key(bytes(&row.info), |info| {
                tried.push(info[35]);
                expand(&prk, info)
            })
            .unwrap();
            assert_eq!(tried, [0], "row {n}: counter 0x00");
            assert!(
                key.to_bytes() == bytes(&row.secret),
                "row {n}: the secret differs"
            );

            let signer =
                derive_service_key(&Nip85Secret::from_bytes(nip85_key), row.version, &hash)
                    .unwrap();
            assert_eq!(
                hex::encode(signer.public_key().0),
                row.service_key,
                "row {n}"
            );
            let independent =
                Keys::new(NostrSecretKey::from_slice(&bytes::<32>(&row.secret)).unwrap());
            assert_eq!(
                independent.public_key().to_hex(),
                row.service_key,
                "row {n}"
            );
        }
    }
}
