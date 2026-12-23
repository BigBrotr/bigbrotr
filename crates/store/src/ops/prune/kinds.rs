//! The kind list of `--kinds` (docs/spec/cli.md#grammar): numbers and closed ranges, `0,3,10002,30000-30099`.

use std::fmt::Write;

/// A list of kinds: never empty, each kind once, in the order typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KindList {
    typed: String,
    kinds: Vec<u16>,
}

impl KindList {
    /// `0,3,10002` or `30000-30099`, comma-separated: the clap parser of `--kinds`. A list that names no kind is an
    /// error, so an empty variable of a script never asks for every kind.
    pub fn parse(text: &str) -> Result<KindList, String> {
        let mut named = vec![false; usize::from(u16::MAX) + 1];
        let mut kinds = Vec::new();
        for item in text.split(',') {
            let (first, last) = item.split_once('-').unwrap_or((item, item));
            let (first, last) = (kind(first)?, kind(last)?);
            if first > last {
                return Err(format!("the range {item} ends before it starts"));
            }
            for kind in first..=last {
                if !std::mem::replace(&mut named[usize::from(kind)], true) {
                    kinds.push(kind);
                }
            }
        }
        Ok(KindList {
            typed: text.to_owned(),
            kinds,
        })
    }

    /// The list as the person typed it: the name that confirms a prune of it.
    pub fn typed(&self) -> &str {
        &self.typed
    }

    pub fn kinds(&self) -> &[u16] {
        &self.kinds
    }
}

/// One end of an item. `u16::from_str` takes a sign too, which no kind has.
fn kind(text: &str) -> Result<u16, String> {
    if text.is_empty() {
        return Err(
            "an item is empty: write kinds and closed ranges, for example 0,3,30000-30099"
                .to_owned(),
        );
    }
    let digits = text.bytes().all(|b| b.is_ascii_digit());
    match text.parse() {
        Ok(kind) if digits => Ok(kind),
        _ => Err("a kind is a number from 0 to 65535, for example 0,3,30000-30099".to_owned()),
    }
}

/// `4, 1059, 30000-30099`: `kinds` in their order, consecutive ones as a range.
pub(super) fn runs(kinds: &[u16]) -> String {
    let mut out = String::new();
    for run in kinds.chunk_by(|a, b| a.checked_add(1) == Some(*b)) {
        let sep = if out.is_empty() { "" } else { ", " };
        let _ = match run {
            [first, .., last] => write!(out, "{sep}{first}-{last}"),
            _ => write!(out, "{sep}{}", run[0]),
        };
    }
    out
}

/// `kind 4` or `kinds 4, 1059`.
pub fn named_kinds(kinds: &[u16]) -> String {
    let noun = if kinds.len() == 1 { "kind" } else { "kinds" };
    format!("{noun} {}", runs(kinds))
}

#[cfg(test)]
mod tests {
    use super::{KindList, named_kinds, runs};

    // Property: a list gives each kind once, in the order typed, a range with both ends, and keeps the text as typed.
    // Source of truth: docs/spec/cli.md#grammar (numbers and closed ranges), the kinds written out here.
    #[test]
    fn lists_and_ranges() {
        for (typed, kinds) in [
            ("4", &[4][..]),
            ("1059,4", &[1059, 4]),
            ("4,1059,4", &[4, 1059]),
            ("30000-30003", &[30_000, 30_001, 30_002, 30_003]),
            ("30001,30000-30002", &[30_001, 30_000, 30_002]),
            ("0,65535", &[0, 65_535]),
            ("7-7", &[7]),
        ] {
            let list = KindList::parse(typed).unwrap();
            assert_eq!((list.typed(), list.kinds()), (typed, kinds));
        }
        assert_eq!(KindList::parse("0-65535").unwrap().kinds().len(), 65_536);
    }

    // Property: an empty list, an empty item, a number above 65535, a sign, a space, a word and a range that ends
    // before it starts are errors, never another list. Source of truth: a kind is a u16 (NIP-01, "between 0 and
    // 65535"); docs/spec/cli.md#grammar.
    #[test]
    fn no_list() {
        for wrong in [
            "", ",", "4,", ",4", "4,,5", "65536", "-4", "+4", "4-", "9-4", "4 ,5", "4-5-6", "all",
            "0x4",
        ] {
            assert!(KindList::parse(wrong).is_err(), "{wrong}");
        }
    }

    // Property: consecutive kinds read as a closed range, others one by one, in their order. Source of truth: the lists
    // written here.
    #[test]
    fn runs_of_kinds() {
        assert_eq!(runs(&[4, 1059]), "4, 1059");
        assert_eq!(runs(&[30_000, 30_001, 30_002, 7]), "30000-30002, 7");
        assert_eq!(runs(&[65_535, 0]), "65535, 0");
        assert_eq!(named_kinds(&[4]), "kind 4");
        assert_eq!(named_kinds(&[4, 5]), "kinds 4-5");
    }
}
