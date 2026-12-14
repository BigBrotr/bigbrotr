//! `nip19` (docs/spec/code.md#fuzz): no panic; decode then encode gives the input for every form `encode` writes;
//! a coordinate with any `d` value round-trips.
#![no_main]

use bigbrotr_core::nip19::{Input, decode, encode};
use libfuzzer_sys::fuzz_target;

const PUBKEY: &str = "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d";

fuzz_target!(|data: &[u8]| {
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };
    if let Ok(decoded) = decode(input) {
        let canonical = encode(&decoded);
        assert_eq!(decode(&canonical).as_ref(), Ok(&decoded), "{input:?}");
        // The forms encode writes: hex, note1, npub1 and kind:pubkey:d. nevent1, nprofile1, naddr1 and upper-case
        // bech32 have a canonical form of their own.
        let written = match &decoded {
            Input::Hex(_) => true,
            Input::Event(_) => input.starts_with("note1"),
            Input::Author(_) => input.starts_with("npub1"),
            Input::Address(_) => input.contains(':'),
        };
        if written {
            assert_eq!(canonical, input);
        }
    }
    // The bytes as the d of an addressable coordinate.
    let text = format!("30023:{PUBKEY}:{input}");
    if text.len() <= 1024 {
        match decode(&text) {
            Ok(Input::Address(c)) => {
                assert_eq!(c.d, input);
                assert_eq!(encode(&Input::Address(c)), text);
            }
            other => panic!("{other:?}"),
        }
    }
});
