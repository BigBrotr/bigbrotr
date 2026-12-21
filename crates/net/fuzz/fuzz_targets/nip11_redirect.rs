//! `nip11_redirect` (docs/spec/census.md#dial-guard, step 5): no panic on any `Location` of a redirect. A target that
//! is followed is an `http` or `https` URL whose relay form passes the URL rules again unchanged, so it is no literal
//! special address and has no userinfo; it never goes from `https` to `http`; past `MAX_REDIRECTS` nothing is
//! followed. A target that is not followed is a refused redirect, never another failure.
#![no_main]

use bigbrotr_core::url::canonical;
use bigbrotr_net::fetch::{Fail, HttpUrl, MAX_REDIRECTS};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: (bool, u8, &[u8])| {
    let (secure, followed, location) = input;
    let base = if secure {
        "https://a.example/b/c?d"
    } else {
        "http://a.example/b/c?d"
    };
    let base = HttpUrl::parse(base).expect("the base passes the rules");
    match base.redirect(302, Some(location), followed) {
        Ok(next) => {
            assert!(followed < MAX_REDIRECTS);
            assert!(!secure || next.relay().tls(), "https to http");
            assert_eq!(canonical(next.relay().as_str()).as_ref(), Ok(next.relay()));
            assert!(next.target().starts_with('/'));
            let again = HttpUrl::parse(&next.to_string()).expect("a followed target parses again");
            assert_eq!(again.relay(), next.relay());
        }
        Err(Fail::Redirect { status: 302, .. }) => {}
        Err(other) => panic!("not a refused redirect: {other:?}"),
    }
});
