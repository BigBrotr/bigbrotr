//! `walk_closed` (docs/spec/code.md#fuzz): no panic on any prefix of a `CLOSED`. The walk ends at once and claims
//! no second of its window. The status is `refused` exactly for `rate-limited`, `refused_auth` exactly for
//! `auth-required` and `restricted`, and `interrupted` for every other text (docs/spec/collect.md#sessions).
#![no_main]

use bigbrotr_net::walk::{Status, Step, Walk, Window};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|prefix: &str| {
    let mut walk = Walk::new(Window { from: 0, to: 1_000 }, None, 500);
    walk.on_closed(prefix);
    let Step::Done(outcome) = walk.next() else {
        panic!("the walk goes on after CLOSED")
    };
    assert_eq!(outcome.status == Status::Refused, prefix == "rate-limited");
    assert_eq!(
        outcome.status == Status::RefusedAuth,
        prefix == "auth-required" || prefix == "restricted"
    );
    assert!(matches!(
        outcome.status,
        Status::Refused | Status::RefusedAuth | Status::Interrupted
    ));
    assert_eq!(
        outcome.window,
        Window {
            from: 1_000,
            to: 1_000
        }
    );
});
