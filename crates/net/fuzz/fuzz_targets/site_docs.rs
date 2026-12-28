//! `docs` (docs/spec/cli.md#rules): no panic on any version, which can be that of another server. The address is the one of
//! the site with the start of the version up to its second dot, then the page.
#![no_main]

use bigbrotr_net::site::{HOME, docs};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|version: &str| {
    let address = docs(version, "setup");
    let release = address
        .strip_prefix(HOME)
        .and_then(|rest| rest.strip_prefix("/docs/"))
        .and_then(|rest| rest.strip_suffix("/setup"))
        .expect("the address of a page of the site");
    let rest = version
        .strip_prefix(release)
        .expect("a start of the version");
    let dots = release.matches('.').count();
    // it ends at the second dot, or holds the whole version
    assert!(rest.is_empty() && dots <= 1 || rest.starts_with('.') && dots == 1);
});
