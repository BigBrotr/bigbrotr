//! `slug_text` (docs/spec/code.md#fuzz): a name or a filter in the name of a file. No panic; the text has only `a-z0-9-`,
//! no `-` at an end or beside another one, and is no longer than its limit; it is empty only where there is no letter
//! and no digit of ASCII; and it is its own slug.
#![no_main]

use bigbrotr_core::doc::slug;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: (u8, &str)| {
    let (most, text) = (usize::from(data.0), data.1);
    let found = slug(text, most);
    assert!(found.len() <= most, "{found:?}");
    let known = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
    assert!(found.bytes().all(known), "{found:?}");
    assert!(
        !found.starts_with('-') && !found.ends_with('-') && !found.contains("--"),
        "{found:?}"
    );
    let has_none = !text.bytes().any(|byte| byte.is_ascii_alphanumeric());
    assert_eq!(found.is_empty(), has_none || most == 0, "{text:?}");
    assert_eq!(slug(&found, most), found);
});
