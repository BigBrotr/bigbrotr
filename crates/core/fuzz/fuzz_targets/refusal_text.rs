//! `refusal_text` (docs/spec/code.md#fuzz): no panic on any text of a `CLOSED` or a `NOTICE`; a `CLOSED` is a
//! refusal exactly when it starts with `rate-limited:`, and that of a read also with `blocked:`, its prefix is a word
//! of the list only with its `:`, and an answered request is never refused by a `NOTICE`.
#![no_main]

use bigbrotr_core::refusal::{Closed, Refusal};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|text: &str| {
    assert_eq!(
        Refusal::from_closed(text).is_some(),
        text.starts_with("rate-limited:")
    );
    let blocked = text.starts_with("blocked:");
    assert_eq!(
        Refusal::from_read(text),
        if blocked {
            Some(Refusal::ClosedBlocked)
        } else {
            Refusal::from_closed(text)
        }
    );
    let closed = Closed::parse(text);
    if closed != Closed::Other {
        assert!(text.starts_with(&format!("{}:", closed.label())));
    }
    assert_eq!(Refusal::from_notice(text, true), None);
    let _ = Refusal::from_notice(text, false);
});
