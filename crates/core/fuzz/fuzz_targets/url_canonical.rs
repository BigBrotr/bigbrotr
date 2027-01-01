//! `url_canonical` (docs/spec/code.md#fuzz): canonical(canonical(u)) == canonical(u), also for an address typed without
//! its scheme, and says itself that it is a relay; no userinfo, query or fragment is accepted; no special address is
//! accepted; `hide_path` leaves no byte of the path; what `without_secret_paths` gives is no relay URL with a secret path.
#![no_main]

use bigbrotr_core::Kind;
use bigbrotr_core::named::named;
use bigbrotr_core::same_relay::folder;
use bigbrotr_core::url::{
    HIDDEN_PATH, blocked, canonical, hide_path, names_relay, of_relay_path, reference,
    without_secret_paths,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };
    let _ = (of_relay_path(input), names_relay(input));
    for is_cut in [false, true] {
        let shown = canonical(&without_secret_paths(input, is_cut));
        assert!(!shown.is_ok_and(|url| url.secret_path()), "{input:?}");
    }
    // The same text as the content of a list and in a tag of an event.
    let tags = [vec!["r".to_owned(), input.to_owned()]];
    for kind in [3, 10_002, 1] {
        for (url, _) in named(Kind(kind), &tags, input) {
            assert_eq!(canonical(url.as_str()).as_ref(), Ok(&url), "{input:?}");
        }
    }
    if let Ok(u) = reference(input) {
        assert_eq!(canonical(u.as_str()).as_ref(), Ok(&u), "{input:?}");
    }
    let Ok(u) = canonical(input) else {
        return;
    };
    assert_eq!(canonical(u.as_str()).as_ref(), Ok(&u), "{input:?}");
    assert!(names_relay(u.as_str()), "{u}");
    let (scheme, rest) = u.as_str().split_once("://").expect("a scheme");
    let authority = rest.split('/').next().unwrap_or_default();
    assert!(!authority.contains('@'), "userinfo: {u}");
    let hidden = format!("{scheme}://{authority}{HIDDEN_PATH}");
    assert_eq!(hide_path(u.as_str()), hidden, "{u}");
    assert!(!u.as_str().contains(['?', '#']), "query or fragment: {u}");
    assert_ne!(u.host(), "localhost");
    assert!(u.path().starts_with(folder(u.path())), "{u}");
    if let Some(ip) = u.ip() {
        assert_eq!(blocked(ip), None, "special address: {u}");
    }
    // The literal address is the host itself, so the check above sees every address the URL names.
    let host = u.host().trim_start_matches('[').trim_end_matches(']');
    assert_eq!(host.parse().ok(), u.ip(), "{u}");
});
