//! `said::clean` (docs/spec/code.md#fuzz): the words of a relay as they are kept. Whatever comes in, no more than `MOST`
//! characters come out, with no URL, no IP address and nothing that is a secret in the path of a relay.
#![no_main]

use std::net::{Ipv4Addr, Ipv6Addr};

use bigbrotr_core::said::{MOST, addresses, clean, without_addresses};
use bigbrotr_core::url::canonical;
use libfuzzer_sys::fuzz_target;

/// Whether an address stands anywhere in `text`. An IPv6 one with no digit in it is a word with colons, as `std::net`.
fn holds_address(text: &str) -> bool {
    (0..text.len()).any(|from| {
        (from + 1..=text.len().min(from + 45)).any(|to| {
            text.get(from..to).is_some_and(|s| {
                let has_digit = s.contains(|c: char| c.is_ascii_digit());
                s.parse::<Ipv4Addr>().is_ok() || has_digit && s.parse::<Ipv6Addr>().is_ok()
            })
        })
    })
}

fuzz_target!(|said: &str| {
    let out = clean(said);
    assert!(out.chars().count() <= MOST, "{out:?}");
    assert!(!out.contains("://"), "{out:?}");
    for text in [&out, &without_addresses(said)] {
        assert!(
            !holds_address(text) && addresses(text).is_empty(),
            "{text:?}"
        );
    }
    for part in out.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_')) {
        let url = canonical(&format!("wss://a.example.com/{part}"));
        assert!(
            url.is_ok_and(|url| !url.secret_path()),
            "{part:?} in {out:?}"
        );
    }
});
