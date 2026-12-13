//! Property: `RESTRICTED` holds the kinds of the table of docs/spec/collect.md#restricted, and `is_restricted` is
//! true for those kinds and false for every other kind 0 to 65535.
//! Source of truth: the table rows of collect.md#restricted, read from the file, not a copy kept here.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;

use bigbrotr_core::Kind;
use bigbrotr_core::policy::RESTRICTED;

/// The first cell of each table row of the section, as kinds.
fn table_of_collect_md() -> Vec<u16> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/spec/collect.md");
    let text = std::fs::read_to_string(path).unwrap();
    let start = text.find("<a id=\"restricted\"></a>").unwrap();
    let section = &text[start..];
    let section = &section[..section[1..].find("<a id=").unwrap()];
    let mut kinds: Vec<u16> = section
        .lines()
        .filter_map(|l| l.strip_prefix("| ")?.split(" |").next()?.parse().ok())
        .collect();
    kinds.sort_unstable();
    kinds
}

#[test]
fn set_is_4_78_1059_30078() {
    let table = table_of_collect_md();
    assert_eq!(table, [4, 78, 1059, 30078]);
    let mut set: Vec<u16> = RESTRICTED.iter().map(|k| k.0).collect();
    set.sort_unstable();
    assert_eq!(set, table);
    for n in 0..=u16::MAX {
        assert_eq!(Kind(n).is_restricted(), table.contains(&n), "kind {n}");
    }
}
