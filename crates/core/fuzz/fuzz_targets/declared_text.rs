//! `declared` (docs/spec/code.md#fuzz): the name in any content that a profile can have. No panic; a name is one line of at
//! most 64 characters and the mark of a cut, with a word in it, and a profile with that name gives the same one.
#![no_main]

use bigbrotr_core::doc::declared;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|content: &str| {
    let Some(name) = declared(content, "name") else {
        return;
    };
    assert!(!name.trim().is_empty() && name.trim() == name, "{name:?}");
    assert!(!name.contains(['\n', '\r', '\t']), "{name:?}");
    let count = name.chars().count();
    assert!(
        count <= 64 || count == 65 && name.ends_with('…'),
        "{name:?}"
    );
    // a name that needs no escape in JSON
    if count <= 64 && !name.contains(|c: char| c.is_control() || matches!(c, '"' | '\\')) {
        let again = format!(r#"{{"name":"{name}"}}"#);
        assert_eq!(declared(&again, "name").as_deref(), Some(&*name));
    }
});
