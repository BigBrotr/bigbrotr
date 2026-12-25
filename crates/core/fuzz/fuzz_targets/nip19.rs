//! `nip19` (docs/spec/code.md#fuzz): no panic; decode then encode gives the input for every form `encode` writes;
//! a coordinate with any `d` value round-trips; an `nsec1…` key that `nsec::decode` takes encodes to the input in
//! lower case and is never a reference; the short form of a hex id is a part of it; a refusal in words does not grow
//! with the input.
#![no_main]

use bigbrotr_core::doc::quoted;
use bigbrotr_core::nip19::{Bad, EVENT_FORMS, Input, ShortId, decode, encode, nsec, short};
use libfuzzer_sys::fuzz_target;

/// The longest refusal in words: it holds the length of the input, never the input.
const LONGEST: usize = 200;

const PUBKEY: &str = "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d";

fuzz_target!(|data: &[u8]| {
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };
    let part = short(input);
    match decode(input) {
        Err(bad) => assert!(bad.words(input, EVENT_FORMS).len() <= LONGEST, "{input:?}"),
        Ok(Input::Hex(_)) => {
            let read = ShortId::read(&part).unwrap_or_else(|| panic!("{part} is no short id"));
            assert!(input.starts_with(&read.head) && input.ends_with(&read.tail));
        }
        Ok(_) => {}
    }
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
    // The key form. The input is fuzz data, no secret: the assertions may show it.
    if let Ok(key) = nsec::decode(input) {
        assert_eq!(quoted(input), None);
        assert_eq!(nsec::encode(&key), input.to_ascii_lowercase());
        assert_eq!(decode(input), Err(Bad::SecretKey));
    }
    // A short id is never a whole one.
    if ShortId::read(input).is_some() {
        assert!(decode(input).is_err(), "{input:?}");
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
