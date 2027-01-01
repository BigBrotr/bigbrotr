//! `said::clean` (docs/spec/code.md#fuzz): the words of a relay as they are kept. Whatever comes in, no more than `MOST`
//! characters come out, with no URL, no IP address and nothing that is a secret in the path of a relay.
#![no_main]

use std::net::{Ipv4Addr, Ipv6Addr};

use bigbrotr_core::said::{MOST, clean};
use bigbrotr_core::url::canonical;
use libfuzzer_sys::fuzz_target;

/// Whether `run`, without some of the points and colons around it, is an address. An IPv6 one with no digit in it is
/// a word with colons, as `std::net`.
fn holds_address(run: &str) -> bool {
    let is_point = |c: char| matches!(c, '.' | ':');
    let (mut from, mut found) = (run, false);
    loop {
        let mut to = from;
        loop {
            let has_digit = to.contains(|c: char| c.is_ascii_digit());
            found |= to.parse::<Ipv4Addr>().is_ok() || has_digit && to.parse::<Ipv6Addr>().is_ok();
            let Some(less) = to.strip_suffix(is_point) else {
                break;
            };
            to = less;
        }
        let Some(less) = from.strip_prefix(is_point) else {
            return found;
        };
        from = less;
    }
}

fuzz_target!(|said: &str| {
    let out = clean(said);
    assert!(out.chars().count() <= MOST, "{out:?}");
    assert!(!out.contains("://"), "{out:?}");
    let v4 = out.split(|c: char| !c.is_ascii_digit() && c != '.');
    let v6 = out.split(|c: char| !c.is_ascii_hexdigit() && !matches!(c, '.' | ':'));
    for run in v4.chain(v6) {
        assert!(!holds_address(run), "{run:?} in {out:?}");
    }
    for part in out.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_')) {
        let url = canonical(&format!("wss://a.example.com/{part}"));
        assert!(
            url.is_ok_and(|url| !url.secret_path()),
            "{part:?} in {out:?}"
        );
    }
});
