//! Property: `KindPolicy::new` gives each kind 0 to 65535 the level of the most specific rule, or the error of the
//! rule set, by the precedence of docs/spec/config.md#kinds and #levels; the order of the rules changes nothing.
//! Sources of truth: the case table below, written from config.md#kinds (kind > narrower range > wider range >
//! `encrypted` > class > `default`; partly overlapping ranges are an error; ephemeral kinds `skip` unless named by
//! number or range; `lean` for an ephemeral kind and the class `ephemeral` are errors), the kind table of
//! config.md#encrypted and the set of collect.md#restricted, both copied by hand, and the class rule of NIP-01 as its
//! text states it.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

use bigbrotr_core::policy::{ENCRYPTED, KindClass, PolicyError, RESTRICTED, Selector};
use bigbrotr_core::{Kind, KindPolicy, Level};

use KindClass::{Addressable, Ephemeral, Regular, Replaceable};
use Level::{Full, Lean, Meta, Skip};

fn k(n: u16) -> Selector {
    Selector::Kind(Kind(n))
}

fn r(lo: u16, hi: u16) -> Selector {
    Selector::Range(Kind(lo), Kind(hi))
}

fn c(class: KindClass) -> Selector {
    Selector::Class(class)
}

/// The level of every kind, or the error with its selectors left out: the order of the rules may name either one
/// of two overlapping ranges first.
fn resolve(
    rules: &[(Selector, Level)],
    default: Level,
) -> Result<Vec<Level>, std::mem::Discriminant<PolicyError>> {
    KindPolicy::new(rules, default)
        .map(|p| (0..=u16::MAX).map(|n| p.level(Kind(n))).collect())
        .map_err(|e| std::mem::discriminant(&e))
}

#[test]
fn precedence_table() {
    type Rules = Vec<(Selector, Level)>;
    type Case = (&'static str, Rules, Level, Vec<(u16, Level)>);
    let cases: Vec<Case> = vec![
        (
            "no rule: default, ephemeral skip",
            vec![],
            Full,
            vec![
                (0, Full),
                (1, Full),
                (500, Full),
                (19999, Full),
                (20000, Skip),
                (29999, Skip),
                (30000, Full),
                (45000, Full),
                (65535, Full),
            ],
        ),
        (
            "default lean: ephemeral stays skip",
            vec![],
            Lean,
            vec![(1, Lean), (20001, Skip), (65535, Lean)],
        ),
        (
            "class beats default; a kind of no class gets default",
            vec![(c(Replaceable), Full), (c(Regular), Lean)],
            Meta,
            vec![
                (0, Full),
                (3, Full),
                (10002, Full),
                (1, Lean),
                (44, Lean),
                (45, Meta),
                (999, Meta),
                (1000, Lean),
                (30023, Meta),
                (40000, Meta),
                (24133, Skip),
            ],
        ),
        (
            "range beats class",
            vec![(c(Addressable), Lean), (r(30000, 30099), Full)],
            Full,
            vec![
                (29999, Skip),
                (30000, Full),
                (30099, Full),
                (30100, Lean),
                (39999, Lean),
            ],
        ),
        (
            "kind beats range and class",
            vec![
                (c(Addressable), Skip),
                (r(30000, 30099), Full),
                (k(30023), Meta),
            ],
            Full,
            vec![(30022, Full), (30023, Meta), (30024, Full), (30100, Skip)],
        ),
        (
            "narrower range beats wider range, three deep; a range of one kind",
            vec![
                (r(0, 65535), Meta),
                (r(1000, 1999), Lean),
                (r(1500, 1599), Full),
                (r(1550, 1550), Skip),
                (k(1551), Meta),
            ],
            Full,
            vec![
                (0, Meta),
                (999, Meta),
                (1000, Lean),
                (1499, Lean),
                (1500, Full),
                (1549, Full),
                (1550, Skip),
                (1551, Meta),
                (1599, Full),
                (1600, Lean),
                (1999, Lean),
                (2000, Meta),
                (20001, Meta),
                (65535, Meta),
            ],
        ),
        (
            "a kind of the same span as a range: the kind wins",
            vec![(r(7, 7), Full), (k(7), Meta)],
            Full,
            vec![(7, Meta)],
        ),
        (
            "ephemeral named by number or range, at meta or full",
            vec![(k(24133), Full), (r(20000, 20999), Meta), (k(20500), Skip)],
            Lean,
            vec![
                (20000, Meta),
                (20500, Skip),
                (20999, Meta),
                (21000, Skip),
                (24133, Full),
                (24134, Skip),
            ],
        ),
        (
            "a range at lean that ends below the ephemeral kinds",
            vec![(r(19000, 19999), Lean)],
            Full,
            vec![(19999, Lean), (20000, Skip)],
        ),
        (
            "encrypted beats a class; a kind and a range beat encrypted; a kind outside the group keeps its rule",
            vec![
                (c(Regular), Meta),
                (c(Replaceable), Full),
                (Selector::Encrypted, Lean),
                (r(30000, 30099), Full),
                (k(4), Full),
            ],
            Skip,
            vec![
                (4, Full),
                (13, Lean),
                (14, Meta),
                (445, Lean),
                (1059, Lean),
                (1234, Lean),
                (7374, Lean),
                (7376, Lean),
                (7377, Meta),
                (10013, Lean),
                (17375, Lean),
                (17376, Full),
                (30024, Full),
                (30078, Full),
                (31234, Lean),
                (78, Skip),
            ],
        ),
        (
            "encrypted at skip, and full for every kind of the group",
            vec![(Selector::Encrypted, Skip), (r(1000, 1999), Full)],
            Meta,
            vec![
                (4, Skip),
                (1059, Full),
                (1234, Full),
                (30024, Skip),
                (1, Meta),
            ],
        ),
        (
            "ranges that touch without sharing a kind",
            vec![(r(1000, 1499), Lean), (r(1500, 2500), Meta)],
            Full,
            vec![(1499, Lean), (1500, Meta), (2501, Full)],
        ),
    ];
    for (name, rules, default, want) in cases {
        let levels = resolve(&rules, default).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        for (kind, level) in want {
            assert_eq!(levels[usize::from(kind)], level, "{name}: kind {kind}");
        }
        let reversed: Vec<_> = rules.iter().rev().copied().collect();
        assert_eq!(resolve(&reversed, default), Ok(levels), "{name}: reversed");
    }

    let errors: Vec<(&str, Rules, PolicyError)> = vec![
        (
            "the class ephemeral",
            vec![(c(Ephemeral), Full)],
            PolicyError::EphemeralClass,
        ),
        (
            "lean for an ephemeral kind",
            vec![(k(20001), Lean)],
            PolicyError::EphemeralLean(k(20001)),
        ),
        (
            "lean for a range that holds one ephemeral kind",
            vec![(r(19000, 20000), Lean)],
            PolicyError::EphemeralLean(r(19000, 20000)),
        ),
        (
            "lean for every kind by range",
            vec![(r(0, 65535), Lean)],
            PolicyError::EphemeralLean(r(0, 65535)),
        ),
        (
            "partly overlapping ranges (the config check example)",
            vec![(r(1000, 2000), Meta), (r(1500, 2500), Lean)],
            PolicyError::Overlap(r(1000, 2000), r(1500, 2500)),
        ),
        (
            "ranges that share one end kind",
            vec![(r(1000, 1500), Meta), (r(1500, 2000), Meta)],
            PolicyError::Overlap(r(1000, 1500), r(1500, 2000)),
        ),
        (
            "a reversed range",
            vec![(r(200, 100), Full)],
            PolicyError::ReversedRange(r(200, 100)),
        ),
        (
            "one kind twice",
            vec![(k(7), Full), (k(7), Meta)],
            PolicyError::Repeated(k(7)),
        ),
        (
            "one range twice, same level",
            vec![(r(1, 9), Full), (r(1, 9), Full)],
            PolicyError::Repeated(r(1, 9)),
        ),
        (
            "the group twice",
            vec![(Selector::Encrypted, Lean), (Selector::Encrypted, Full)],
            PolicyError::Repeated(Selector::Encrypted),
        ),
        (
            "one class twice",
            vec![(c(Replaceable), Full), (c(Replaceable), Lean)],
            PolicyError::Repeated(c(Replaceable)),
        ),
    ];
    for (name, rules, want) in errors {
        assert_eq!(KindPolicy::new(&rules, Full).err(), Some(want), "{name}");
        let reversed: Vec<_> = rules.iter().rev().copied().collect();
        assert_eq!(
            resolve(&reversed, Full),
            Err(std::mem::discriminant(&want)),
            "{name}: reversed"
        );
    }
}

/// The group is a storage group only: at each level it moves exactly the kinds of the table of config.md#encrypted, and
/// the restricted set of collect.md#restricted keeps its four kinds, of which 4 and 1059 are in both lists.
#[test]
fn encrypted_group_is_storage_only() {
    let table: [u16; 12] = [
        4, 13, 445, 1059, 1234, 7374, 7375, 7376, 10013, 17375, 30024, 31234,
    ];
    assert_eq!(ENCRYPTED.map(|k| k.0), table);
    for level in [Full, Lean, Meta, Skip] {
        let p = KindPolicy::new(&[(Selector::Encrypted, level)], Full).unwrap();
        let base = KindPolicy::new(&[], Full).unwrap();
        for n in 0..=u16::MAX {
            let want = if table.contains(&n) {
                level
            } else {
                base.level(Kind(n))
            };
            assert_eq!(p.level(Kind(n)), want, "{level:?}: kind {n}");
        }
    }
    let restricted: Vec<u16> = RESTRICTED.iter().map(|k| k.0).collect();
    assert_eq!(restricted, [4, 78, 1059, 30078]);
    let both: Vec<u16> = table
        .into_iter()
        .filter(|n| Kind(*n).is_restricted())
        .collect();
    assert_eq!(both, [4, 1059]);
}

/// NIP-01: regular for `1000 <= n < 10000 || 4 <= n < 45 || n == 1 || n == 2`, replaceable for
/// `10000 <= n < 20000 || n == 0 || n == 3`, ephemeral for `20000 <= n < 30000`, addressable for
/// `30000 <= n < 40000`; every other kind has no class.
#[test]
fn class_follows_nip01() {
    for n in 0..=u16::MAX {
        let want = if (1000..10000).contains(&n) || (4..45).contains(&n) || n == 1 || n == 2 {
            Some(Regular)
        } else if (10000..20000).contains(&n) || n == 0 || n == 3 {
            Some(Replaceable)
        } else if (20000..30000).contains(&n) {
            Some(Ephemeral)
        } else if (30000..40000).contains(&n) {
            Some(Addressable)
        } else {
            None
        };
        assert_eq!(Kind(n).class(), want, "kind {n}");
    }
}

#[test]
fn all_is_one_level_for_every_kind() {
    let p = KindPolicy::all(Full);
    assert!((0..=u16::MAX).all(|n| p.level(Kind(n)) == Full));
    assert_eq!(format!("{p:?}"), "{0-65535: Full}");
    let p = KindPolicy::new(&[(k(7), Meta)], Full).unwrap();
    assert_eq!(
        format!("{p:?}"),
        "{0-6: Full, 7-7: Meta, 8-19999: Full, 20000-29999: Skip, 30000-65535: Full}"
    );
}
