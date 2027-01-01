//! `link_text` (docs/spec/code.md#fuzz): the path of a document from any names and values. No panic; a path is no longer
//! than a request may be and has only the characters of a path and a query; its query reads back as the names and the
//! values that it was written with, in their order.
#![no_main]

use bigbrotr_core::doc::{Link, MAX_TARGET};
use libfuzzer_sys::fuzz_target;

const START: &str = "/v1/events";

fuzz_target!(|text: &str| {
    let (name, value) = text.split_once('\n').unwrap_or((text, ""));
    let link = Link::to(START).with(name, value).word(value, &name);
    let Some(path) = link.path() else {
        // a byte takes three at most
        assert!(START.len() + 6 * text.len() + 32 > MAX_TARGET);
        return;
    };
    assert!(path.len() <= MAX_TARGET);
    let query = path
        .strip_prefix(START)
        .and_then(|rest| rest.strip_prefix('?'))
        .unwrap_or_else(|| panic!("{path:?}"));
    let read: Vec<(String, String)> = query.split('&').map(pair).collect();
    let want =
        [(name, value), (value, name)].map(|(name, value)| (name.to_owned(), value.to_owned()));
    assert_eq!(read, want, "{path:?}");
});

/// The name and the value of a pair of a query (RFC 3986): `%XX` is a byte, every other character stands for itself and
/// is one that needs no `%`.
fn pair(text: &str) -> (String, String) {
    let (name, value) = text
        .split_once('=')
        .unwrap_or_else(|| panic!("{text:?} has no `=`"));
    (decoded(name), decoded(value))
}

fn decoded(text: &str) -> String {
    let mut out = Vec::new();
    let mut rest = text.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        rest = after;
        if byte == b'%' {
            let (hex, after) = rest.split_at(2);
            let hex = std::str::from_utf8(hex).expect("two hex digits");
            out.push(u8::from_str_radix(hex, 16).expect("two hex digits"));
            rest = after;
        } else {
            assert!(
                byte.is_ascii_alphanumeric() || b"-._~:,".contains(&byte),
                "{text:?}"
            );
            out.push(byte);
        }
    }
    String::from_utf8(out).expect("the text that was written")
}
