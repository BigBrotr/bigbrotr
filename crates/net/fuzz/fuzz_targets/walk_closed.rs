//! `walk_closed` (docs/spec/code.md#fuzz): no panic on any text of a `CLOSED`. The walk ends at once and claims no
//! second of its window. The status is `refused` exactly for a text that starts with `rate-limited:`,
//! `refused_auth` exactly for `auth-required:` and `restricted:`, and `interrupted` for every other text
//! (docs/spec/collect.md#sessions).
#![no_main]

use bigbrotr_core::Window;
use bigbrotr_core::refusal::Closed;
use bigbrotr_core::session::Status;
use bigbrotr_net::walk::{Step, Walk};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|text: &str| {
    let mut walk = Walk::new(Window { t_from: 0, t_to: 1_000 }, None, 500);
    walk.on_closed(Closed::parse(text));
    let Step::Done(outcome) = walk.next() else {
        panic!("the walk goes on after CLOSED")
    };
    assert_eq!(
        outcome.status == Status::Refused,
        text.starts_with("rate-limited:")
    );
    assert_eq!(
        outcome.status == Status::RefusedAuth,
        text.starts_with("auth-required:") || text.starts_with("restricted:")
    );
    assert!(matches!(
        outcome.status,
        Status::Refused | Status::RefusedAuth | Status::Interrupted
    ));
    assert_eq!(
        outcome.window,
        Window {
            t_from: 1_000,
            t_to: 1_000
        }
    );
});
