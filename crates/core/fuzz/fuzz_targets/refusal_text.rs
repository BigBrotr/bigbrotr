//! `refusal_text` (docs/spec/code.md#fuzz): no panic on any text of a `CLOSED` or a `NOTICE`; a `CLOSED` is a
//! refusal exactly when it starts with `rate-limited:`, and an answered request is never refused by a `NOTICE`.
#![no_main]

use bigbrotr_core::refusal::Refusal;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|text: &str| {
    assert_eq!(
        Refusal::from_closed(text).is_some(),
        text.starts_with("rate-limited:")
    );
    assert_eq!(Refusal::from_notice(text, true), None);
    let _ = Refusal::from_notice(text, false);
});
