//! `folder_text` (docs/spec/code.md#fuzz): what an import reads of a folder of another maker. No panic; the name of a
//! level is one that `as_str` gives, and no other text is one; a signature holds for the manifest, the key and the bytes
//! that it was made with, and for none with one bit changed; bytes that are no JSON object have none.
#![no_main]

use bigbrotr_core::sign::Signer;
use bigbrotr_core::{Level, PubKey, verify};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        let known = ["full", "lean", "meta", "skip"].contains(&text);
        assert_eq!(Level::named(text).map(Level::as_str), known.then_some(text));
    }

    let signer = Signer::from_secret([3; 32]).expect("the key 3 is valid");
    let key = signer.public_key();
    let sig = signer.sign_manifest(data);
    assert_eq!(sig.is_some(), data.starts_with(b"{"));
    if let Some(sig) = sig {
        only_as_signed(data, &key, &sig);
    }

    // A key, a signature and a manifest of a stranger.
    if let Some((key, rest)) = data.split_first_chunk::<32>()
        && let Some((sig, manifest)) = rest.split_first_chunk::<64>()
        && verify::manifest(manifest, &PubKey(*key), sig)
    {
        assert!(manifest.starts_with(b"{"));
        only_as_signed(manifest, &PubKey(*key), sig);
    }
});

/// The signature holds, and with a bit of the manifest, the key or itself changed it does not.
fn only_as_signed(manifest: &[u8], key: &PubKey, sig: &[u8; 64]) {
    assert!(verify::manifest(manifest, key, sig));
    let mut other = manifest.to_vec();
    if let Some(last) = other.last_mut() {
        *last ^= 1;
    }
    assert!(!verify::manifest(&other, key, sig));
    let mut other = *key;
    other.0[31] ^= 1;
    assert!(!verify::manifest(manifest, &other, sig));
    let mut other = *sig;
    other[63] ^= 1;
    assert!(!verify::manifest(manifest, key, &other));
}
