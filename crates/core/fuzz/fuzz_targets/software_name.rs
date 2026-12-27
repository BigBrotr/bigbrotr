//! `software_name` (docs/spec/code.md#fuzz): the name of any text that a relay states as its software. No panic; the name
//! is a part of the text, and empty only for an empty text; a text that is no URL is its own name; a name that is
//! shorter has no `/` and no `.git` at its end; the name of a name is itself.
#![no_main]

use bigbrotr_core::doc::software_name;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|stated: &str| {
    let name = software_name(stated);
    assert!(stated.contains(name));
    assert_eq!(name.is_empty(), stated.is_empty());
    if !stated.contains("://") {
        assert_eq!(name, stated);
    }
    if name != stated {
        assert!(!name.contains('/') && !name.ends_with(".git"), "{name:?}");
    }
    assert_eq!(software_name(name), name);
});
