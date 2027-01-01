//! `document`, and `field` that reads it (docs/spec/code.md#fuzz): any bytes that a relay answers with in the place of its
//! document. No panic; a field that is named as unread gives no value, and one that is read has its form; what is stored
//! has no NUL, is the same as itself, is short in the history, and is read back, also from inside as many levels again.
#![no_main]

use bigbrotr_core::relay_fact::{FactName, LEVELS, differs, document, field, in_history, storable};
use libfuzzer_sys::fuzz_target;
use serde_json::Value;

fuzz_target!(|body: &[u8]| {
    let value = storable(document(body));
    assert_eq!(value["bytes"], body.len());
    assert_eq!(storable(value.clone()), value);
    assert!(!differs(FactName::Document, &value, &value));

    let text = value.to_string();
    assert!(in_history(&text).len() <= 16 << 10);
    // As `relay_fact` holds it, and as far inside other forms as the bound leaves room for; 127 is what serde_json reads.
    let around = 127 - LEVELS - 1;
    let inside = format!("{}{text}{}", "[".repeat(around), "]".repeat(around));
    for stored in [&text, &inside] {
        let read = serde_json::from_str::<Value>(stored);
        assert!(read.is_ok(), "{read:?}");
    }

    let unread = value["unread"]
        .as_object()
        .expect("the fields that are not read");
    assert!(value["doc"].is_object() || unread.is_empty());
    for name in unread.keys() {
        assert!(field(&value, &name.replace('.', "/")).is_none(), "{name}");
    }
    for nip in field(&value, "supported_nips")
        .into_iter()
        .flat_map(|list| list.as_array().unwrap())
    {
        assert!(nip.as_u64().is_some_and(|n| n <= 65_535), "{nip}");
    }

    let word = String::from_utf8_lossy(body);
    assert!(FactName::of_word(&word).is_none_or(|name| name.word() == word));
});
