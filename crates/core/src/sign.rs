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

    /// The BIP-340 signature of a message of any length, the form of the BIP-340 test vectors; `sign` gives it the 32
    /// bytes of the id.
    pub fn signature(&self, msg: &[u8], aux: [u8; 32]) -> [u8; 64] {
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
