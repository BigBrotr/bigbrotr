//! Keys (docs/spec/security.md#secrets): the secret key of a key file and its public key. Its `nsec1…` form is
//! `nip19::nsec`. Signing comes at v0.5 (docs/spec/code.md#workspace).

use std::fmt;

use crate::PubKey;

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
