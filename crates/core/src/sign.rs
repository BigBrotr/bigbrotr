//! Keys and signing (docs/spec/security.md#secrets, docs/spec/census.md#keys): the secret key of a key file and its
//! public key, and the `Signer` that signs the events of this installation. Its `nsec1…` form is `nip19::nsec`.

use std::fmt;

use crate::nip19::{self, Input};
use crate::{Event, EventId, Kind, PubKey};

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

    /// The 32 bytes, for the `nsec1…` form only.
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

    /// The BIP-340 signature of a message of any length; `sign` gives it the 32 bytes of the id. Private: the one
    /// public door signs a `Template`, so no caller signs 32 bytes of a relay's choice, which can be the id of any
    /// event.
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
