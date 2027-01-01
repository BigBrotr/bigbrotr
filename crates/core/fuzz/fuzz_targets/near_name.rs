//! `near_name` (docs/spec/code.md#fuzz): the name that is meant by any word of a person, among any names. No panic; the
//! answer is one of the names, its length is that of the word but for the characters that may be added or left out, and a
//! word that is one of the names has itself. The level of a word is the one with that name, and no other word has one.
#![no_main]

use bigbrotr_core::Level;
use bigbrotr_core::near::near;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|text: &str| {
    let mut lines = text.split('\n');
    let word = lines.next().unwrap_or_default();
    let names: Vec<&str> = lines.collect();
    let length = word.chars().count();
    let is_word = (2..=64).contains(&length);
    let found = near(word, names.iter().copied());
    if let Some(name) = found {
        assert!(is_word && names.contains(&name), "{word:?}: {name:?}");
        let slips = name.chars().count().abs_diff(length);
        assert!(slips <= (length / 3).max(1), "{word:?}: {name:?}");
    }
    let itself = near(word, names.into_iter().chain([word]));
    assert_eq!(itself, is_word.then_some(word));
    let is_level = ["full", "lean", "meta", "skip"].contains(&word);
    assert_eq!(
        Level::named(word).map(Level::as_str),
        is_level.then_some(word)
    );
});
