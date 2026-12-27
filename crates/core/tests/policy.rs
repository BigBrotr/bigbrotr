//! Property: `KindPolicy::new` gives each kind 0 to 65535 the level of the most specific rule, or the error of the
//! rule set, by the precedence of docs/spec/config.md#kinds and #levels; the order of the rules changes nothing.
//! Sources of truth: the case table below, written from config.md#kinds (kind > narrower range > wider range >
//! `encrypted` > class > `default`; partly overlapping ranges are an error; ephemeral kinds `skip` unless named by
//! number or range; `lean` for an ephemeral kind and the class `ephemeral` are errors), the kind table of
//! config.md#encrypted and the set of collect.md#restricted, both copied by hand, and the class rule of NIP-01 as its
//! text states it.
//!
//! `Kinds`: the kinds that a request asks for and the note of a session row, against runs written here by hand from the
//! rules of the policy. `LiveLists`: the lists of known kinds, against the rules of docs/spec/collect.md#live-filter.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{HashMap, HashSet};

use bigbrotr_core::policy::{
    ENCRYPTED, KindClass, KindList, Kinds, LISTED_MAX, LiveLists, PolicyError, RESTRICTED,
    RUNS_MAX, Removed, Selector,
};
use bigbrotr_core::{Event, EventId, Kind, KindPolicy, Level, PubKey};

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

/// `KindPolicy::runs` says what `level` says of each kind: the runs follow one another from 0 to 65535, each has the
/// one level of its kinds and ends where the level changes, and the ephemeral kinds are in runs of their own. Source of
/// truth: `level` of each kind.
#[test]
fn runs_are_the_levels() {
    let sets: [(&[(Selector, Level)], Level); 5] = [
        (&[], Full),
        (&[], Skip),
        (
            &[(k(0), Skip), (k(65_535), Meta), (r(19_990, 30_009), Full)],
            Lean,
        ),
        (
            &[
                (c(Regular), Skip),
                (c(Replaceable), Meta),
                (Selector::Encrypted, Lean),
            ],
            Full,
        ),
        (
            &[
                (r(20_000, 29_999), Full),
                (k(25_000), Meta),
                (c(Addressable), Full),
            ],
            Full,
        ),
    ];
    for (rules, default) in sets {
        let policy = KindPolicy::new(rules, default).unwrap();
        let mut next = 0;
        let mut before = None;
        for (run, level) in policy.runs() {
            assert_eq!(u32::from(*run.start()), next, "{rules:?}");
            next = u32::from(*run.end()) + 1;
            let is_ephemeral = Kind(*run.start()).class() == Some(Ephemeral);
            assert_ne!(before, Some((level, is_ephemeral)), "{rules:?}: {run:?}");
            before = Some((level, is_ephemeral));
            for kind in run.map(Kind) {
                assert_eq!(policy.level(kind), level, "{rules:?}: {kind:?}");
                assert_eq!(kind.class() == Some(Ephemeral), is_ephemeral, "{kind:?}");
            }
        }
        assert_eq!(next, 1 << 16, "{rules:?}");
    }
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

/// `content_max` (docs/spec/config.md#content-max): below the limit and at it an event of a kind that people do not
/// read is `full`, one byte above it `lean`. A kind that people read has no limit, and a kind below `full` keeps its
/// level at any size. Source of truth: the lengths written here, and the kinds with the flag `text` of
/// config/kinds.tsv.
#[test]
fn content_max_limits_what_nobody_reads() {
    let rules = [(k(7), Meta), (k(6300), Lean), (k(9), Skip)];
    let p = KindPolicy::new(&rules, Full).unwrap();
    let limited = p.clone().with_content_max(Some(16_384));
    for (kind, len, want) in [
        (30_078, 0, Full),
        (30_078, 16_384, Full),
        (30_078, 16_385, Lean),
        (30_078, usize::MAX, Lean),
        (65_535, 16_385, Lean),
        (1, 16_385, Full),
        (30_023, 16_385, Full),
        (7, 16_385, Meta),
        (6_300, 1, Lean),
        (9, 16_385, Skip),
    ] {
        let kind = Kind(kind);
        assert_eq!(limited.level_of(kind, len), want, "{kind:?} {len}");
        assert_eq!(p.level_of(kind, len), p.level(kind), "{kind:?} {len}");
        assert_eq!(limited.level(kind), p.level(kind), "{kind:?}");
    }
    let has_limit = |n: u16| limited.content_max(Kind(n)).is_some();
    assert_eq!(
        [30_078, 1, 7, 6_300].map(has_limit),
        [true, false, false, false]
    );
}

/// What a person removed by name (docs/spec/data.md#stays-removed) is stored at no level: the events of an author up to
/// the second of the removal, and an id, whatever its author and its time. Every other event keeps its level, and the
/// levels of the kinds do not change. Source of truth: the events written here.
#[test]
fn what_a_person_removed_is_skip() {
    let event = |id: u8, author: u8, created_at: u64| Event {
        id: EventId([id; 32]),
        pubkey: PubKey([author; 32]),
        created_at,
        kind: Kind(1),
        tags: Vec::new(),
        content: String::new(),
        sig: [0; 64],
    };
    let plain = KindPolicy::new(&[(k(7), Lean)], Full).unwrap();
    assert!(!plain.leaves_out());
    let p = plain.clone().with_removed(Removed {
        authors: HashMap::from([(PubKey([1; 32]), 100)]),
        ids: HashSet::from([EventId([9; 32])]),
    });
    assert!(p.leaves_out());
    for (e, want) in [
        (event(1, 1, 0), Skip),
        (event(2, 1, 100), Skip),
        (event(3, 1, 101), Full),
        (event(4, 2, 50), Full),
        (event(9, 2, u64::MAX), Skip),
    ] {
        assert_eq!(p.level_for(&e, 0), want, "{e:?}");
        assert_eq!(plain.level_for(&e, 0), Full, "{e:?}");
    }
    assert_eq!(p.level(Kind(7)), Lean);
}

/// The kinds of the table of config.md#encrypted.
const ENCRYPTED_TABLE: [u16; 12] = [
    4, 13, 445, 1059, 1234, 7374, 7375, 7376, 10013, 17375, 30024, 31234,
];

/// The two sets that `core::policy` takes from the kind registry are the lists of the specification: under
/// `encrypted = "lean"` a kind is `lean` when it is in the encrypted table and only then, and only 4, 78, 1059 and 30078
/// are restricted, so 4 and 1059 are in both sets and 78 and 30078 keep the default level.
#[test]
fn sets_from_registry() {
    assert_eq!(ENCRYPTED.map(|k| k.0), ENCRYPTED_TABLE);
    assert_eq!(RESTRICTED.map(|k| k.0), [4, 78, 1059, 30078]);
    let p = KindPolicy::new(&[(Selector::Encrypted, Lean)], Full).unwrap();
    for n in 0..=u16::MAX {
        let want = match n {
            _ if ENCRYPTED_TABLE.contains(&n) => Lean,
            20000..=29999 => Skip,
            _ => Full,
        };
        assert_eq!(p.level(Kind(n)), want, "kind {n}");
        let restricted = matches!(n, 4 | 78 | 1059 | 30078);
        assert_eq!(Kind(n).is_restricted(), restricted, "kind {n}");
    }
}

/// The group is a storage group only: at each level it moves exactly the kinds of the table of config.md#encrypted.
#[test]
fn encrypted_group_is_storage_only() {
    for level in [Full, Lean, Meta, Skip] {
        let p = KindPolicy::new(&[(Selector::Encrypted, level)], Full).unwrap();
        let base = KindPolicy::new(&[], Full).unwrap();
        for n in 0..=u16::MAX {
            let want = if ENCRYPTED_TABLE.contains(&n) {
                level
            } else {
                base.level(Kind(n))
            };
            assert_eq!(p.level(Kind(n)), want, "{level:?}: kind {n}");
        }
    }
}

/// The tags of data.md#levels: `full` and `lean` keep every tag as it is; `meta` keeps the first `d` of an addressable
/// kind, then the first `expiration` of any kind, each cut to its name and value, whatever the value is; `skip` keeps
/// none.
#[test]
fn tags_of_a_level() {
    type Tags = Vec<Vec<String>>;
    let tags = |list: &[&[&str]]| -> Tags {
        list.iter()
            .map(|t| t.iter().map(|s| (*s).to_owned()).collect())
            .collect()
    };
    let all = tags(&[
        &["e", "aa"],
        &["expiration", "1796774400", "x"],
        &[],
        &["d", "a", "y", "z"],
        &["d", "b"],
        &["p", "bb"],
        &["expiration", "9"],
    ]);
    for (kind, level, want) in [
        (30023, Full, all.clone()),
        (30023, Lean, all.clone()),
        (
            30023,
            Meta,
            tags(&[&["d", "a"], &["expiration", "1796774400"]]),
        ),
        (
            39999,
            Meta,
            tags(&[&["d", "a"], &["expiration", "1796774400"]]),
        ),
        (1, Meta, tags(&[&["expiration", "1796774400"]])),
        (10002, Meta, tags(&[&["expiration", "1796774400"]])),
        (29999, Meta, tags(&[&["expiration", "1796774400"]])),
        (40000, Meta, tags(&[&["expiration", "1796774400"]])),
        (30023, Skip, tags(&[])),
    ] {
        assert_eq!(level.tags(Kind(kind), &all), want, "{kind} at {level:?}");
    }
    let long = "x".repeat(500_000);
    for (what, list, want) in [
        ("no tag", tags(&[]), tags(&[])),
        ("neither", tags(&[&["e", "aa"], &["D", "a"]]), tags(&[])),
        (
            "a d with no value",
            tags(&[&["d"], &["d", "b"]]),
            tags(&[&["d"]]),
        ),
        ("an empty d", tags(&[&["d", ""]]), tags(&[&["d", ""]])),
        ("a long d", tags(&[&["d", &long]]), tags(&[&["d", &long]])),
        (
            "an expiration that is no number",
            tags(&[&["expiration", "soon"]]),
            tags(&[&["expiration", "soon"]]),
        ),
    ] {
        assert_eq!(Meta.tags(Kind(30000), &list), want, "{what}");
    }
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
        let versions = matches!(n, 0 | 3 | 10_000..20_000 | 30_000..40_000);
        assert_eq!(Kind(n).has_versions(), versions, "kind {n}");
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

/// The policy of collect (`KindPolicy::new(&[], Level::Full)`: the ephemeral kinds 20000 to 29999 at `skip`) gives
/// one run: a note of 25 B, where the list of the 10,000 kinds was 60 KB in each live session row.
#[test]
fn production_note_is_one_run() {
    let kinds = Kinds::of(&KindPolicy::new(&[], Level::Full).unwrap());
    let note = kinds.note();
    assert_eq!(note, r#""skipped":[[20000,29999]]"#);
    assert_eq!(note.len(), 25);
    // A kind named at `skip` and an ephemeral kind named at `full`: the runs around them.
    let rules = [
        (Selector::Kind(Kind(7)), Level::Skip),
        (Selector::Kind(Kind(24_133)), Level::Full),
    ];
    let kinds = Kinds::of(&KindPolicy::new(&rules, Level::Full).unwrap());
    assert_eq!(
        kinds.note(),
        r#""skipped":[[7,7],[20000,24132],[24134,29999]]"#
    );
}

/// Hostile: the rules skip 2,000 single kinds far apart (0, 2, ..., 3998) under an open default, so the skipped kinds
/// make 2,001 runs with the ephemeral one. The note holds `RUNS_MAX` runs: the 1,937 gaps of one kept kind that come
/// first are filled, the wide gap before the ephemeral run stays. So the note can name kept kinds (1, 3, ..., 3873) as
/// skipped, which makes only their absence unknown, and every skipped kind stays inside a run. The bound of any
/// policy: 64 runs of at most 13 B, 63 commas, 2 brackets and the key, 907 B.
#[test]
fn many_runs_merge_to_the_cap() {
    let rules: Vec<(Selector, Level)> = (0..2_000u16)
        .map(|i| (Selector::Kind(Kind(2 * i)), Level::Skip))
        .collect();
    let policy = KindPolicy::new(&rules, Level::Full).unwrap();
    let kinds = Kinds::of(&policy);
    let Kinds::Skipped(runs) = &kinds else {
        panic!("want skipped runs, got {kinds:?}");
    };
    let want: Vec<_> = std::iter::once(0..=3874u16)
        .chain((3876..=3998u16).step_by(2).map(|k| k..=k))
        .chain(std::iter::once(20_000..=29_999))
        .collect();
    assert_eq!(want.len(), RUNS_MAX);
    assert_eq!(runs, &want);
    for k in 0..=u16::MAX {
        if policy.level(Kind(k)) == Level::Skip {
            assert!(runs.iter().any(|r| r.contains(&k)), "kind {k} not in a run");
        }
    }
    assert!(kinds.note().len() <= 907);

    // The worst case of length: 64 runs of 5-digit kinds, kept kinds between them.
    let rules: Vec<(Selector, Level)> = (0..64u16)
        .map(|i| (Selector::Kind(Kind(65_535 - 2 * i)), Level::Skip))
        .collect();
    let kinds = Kinds::of(&KindPolicy::new(&rules, Level::Full).unwrap());
    let Kinds::Skipped(runs) = &kinds else {
        panic!("want skipped runs, got {kinds:?}");
    };
    // The ephemeral run and 64 singles: 65 runs, so the closest pair, 65409 and 65411, becomes one.
    assert_eq!(runs.len(), RUNS_MAX);
    assert_eq!(runs[1], 65_409..=65_411);
    let note = kinds.note();
    // `[20000,29999]`, `[65409,65411]` and 62 singles `[n,n]` of 13 B each, 63 commas, 2 brackets, the key.
    assert_eq!(note.len(), 13 * 64 + 63 + 2 + 10);
    assert_eq!(note.len(), 907);
}

/// History never asks for an ephemeral kind, and an ephemeral kind named at `full` or `meta` is kept from live only:
/// the note of a history row names it skipped, so its history coverage stays unknown. Source of truth:
/// docs/spec/config.md#filters ("A kept ephemeral kind (`"24133" = "full"`) is asked from live only", so "its history
/// has no coverage"); the runs resolved here by hand.
#[test]
fn history_kinds_leave_out_the_ephemeral() {
    // The policy of collect: every ephemeral kind skipped, as for live.
    let policy = KindPolicy::new(&[], Level::Full).unwrap();
    assert_eq!(Kinds::history(&policy), Kinds::of(&policy));

    // An open default with 24133 at `full`: live skips the ephemeral kinds around it, history every one.
    let policy =
        KindPolicy::new(&[(Selector::Kind(Kind(24_133)), Level::Full)], Level::Full).unwrap();
    assert_eq!(
        Kinds::of(&policy).note(),
        r#""skipped":[[20000,24132],[24134,29999]]"#
    );
    let history = Kinds::history(&policy);
    assert_eq!(history.asked(), None);
    assert_eq!(history.note(), r#""skipped":[[20000,29999]]"#);

    // `default = "skip"` and a short list: live lists 24133, history only the kinds that relays store.
    let rules = [
        (Selector::Kind(Kind(1)), Level::Full),
        (Selector::Kind(Kind(7)), Level::Meta),
        (Selector::Kind(Kind(24_133)), Level::Full),
    ];
    let policy = KindPolicy::new(&rules, Level::Skip).unwrap();
    let asked = |k: &Kinds| k.asked().map(|k| k.to_vec());
    assert_eq!(
        asked(&Kinds::of(&policy)),
        Some(vec![Kind(1), Kind(7), Kind(24_133)])
    );
    let history = Kinds::history(&policy);
    assert_eq!(asked(&history), Some(vec![Kind(1), Kind(7)]));
    assert_eq!(history.note(), r#""kept":[[1,1],[7,7]]"#);

    // Only ephemeral kinds kept: history asks for no kind, and its note keeps none.
    let rules = [(Selector::Range(Kind(20_000), Kind(29_999)), Level::Full)];
    let history = Kinds::history(&KindPolicy::new(&rules, Level::Skip).unwrap());
    assert_eq!(asked(&history), Some(Vec::new()));
    assert_eq!(history.note(), r#""kept":[]"#);

    // 65 kinds kept, one of them ephemeral: live asks for all kinds, history lists the other 64.
    let rules: Vec<(Selector, Level)> = (1..=64u16)
        .map(|k| (Selector::Kind(Kind(k)), Level::Full))
        .chain(std::iter::once((Selector::Kind(Kind(24_133)), Level::Full)))
        .collect();
    let policy = KindPolicy::new(&rules, Level::Skip).unwrap();
    assert_eq!(Kinds::of(&policy).asked(), None);
    assert_eq!(
        asked(&Kinds::history(&policy)),
        Some((1..=64u16).map(Kind).collect::<Vec<_>>())
    );
}

/// What a request does not ask for is one set of runs, whichever form its note has: with an open default the runs of
/// the note, joined ones too, and with a list every kind around it, from 0 to 65535. The runs never touch.
#[test]
fn skipped_is_what_the_request_leaves_out() {
    let skipped = |rules: &[(Selector, Level)], default: Level| -> Vec<(u16, u16)> {
        let kinds = Kinds::history(&KindPolicy::new(rules, default).unwrap());
        kinds
            .skipped()
            .into_iter()
            .map(|r| r.into_inner())
            .collect()
    };
    assert_eq!(skipped(&[], Full), [(20_000, 29_999)]);
    assert_eq!(skipped(&[], Skip), [(0, 65_535)]);
    let rules = [(k(7), Skip), (k(20_001), Full)];
    assert_eq!(skipped(&rules, Full), [(7, 7), (20_000, 29_999)]);
    // Both ends of all kinds listed, and two neighbours: no empty run, and none between the two.
    let ends = [(k(0), Full), (k(7), Lean), (k(8), Full), (k(65_535), Meta)];
    assert_eq!(skipped(&ends, Skip), [(1, 6), (9, 65_534)]);
    // The kinds 1, 4, 7, ...: 64 of them are a list, exact, with 65 runs around it; 65 are none, and the runs join.
    let listed =
        |n: u16| -> Vec<(Selector, Level)> { (0..n).map(|i| (k(3 * i + 1), Full)).collect() };
    let around = skipped(&listed(64), Skip);
    assert_eq!((around.len(), around[0], around[1]), (65, (0, 0), (2, 3)));
    assert_eq!(around[64], (191, 65_535));
    let joined = skipped(&listed(65), Skip);
    assert_eq!(
        (joined.len(), joined[0], joined[1]),
        (RUNS_MAX, (0, 6), (8, 9))
    );
}

/// The kinds of a list as numbers.
fn numbers(list: &KindList) -> Vec<u16> {
    list.kinds().iter().map(|k| k.0).collect()
}

/// The lists of `rules` and `default` over a record that holds `record`.
fn lists(rules: &[(Selector, Level)], default: Level, record: &[u16]) -> Option<LiveLists> {
    let policy = KindPolicy::new(rules, default).unwrap();
    LiveLists::of(&policy, record.iter().map(|k| Kind(*k)))
}

/// Live lists the kept kinds of the registry and of the record, and each kept ephemeral kind; the public list has none
/// of the kinds that the relays of the measure refused (4, 13, 14, 15, 444, 445, 1058, 1059, 1060, 10013, 30078). No
/// list when the rules name what they keep, or keep more than 64 ephemeral kinds. Source of truth: the rules and the
/// measured kinds of docs/spec/collect.md#live-filter, resolved here by hand.
#[test]
fn live_lists_of_a_policy() {
    let all = lists(&[], Full, &[48_123, 21_421, 7, 6_999]).unwrap();
    let known = numbers(&all.known);
    assert!(known.is_sorted_by(|a, b| a < b));
    for k in [0, 1, 7, 1_984, 6_999, 10_002, 30_023, 48_123] {
        assert!(known.contains(&k), "{k}");
        assert!(numbers(&all.public).contains(&k), "{k}");
    }
    // 5000 to 6999 are two lines of 1,000 numbers; 21421 is ephemeral, and history can bring such an event.
    for k in [5_000, 6_998, 21_421, 48_124] {
        assert!(!known.contains(&k), "{k}");
    }
    for k in [4, 13, 14, 15, 444, 445, 1058, 1059, 1060, 10_013, 30_078] {
        assert!(!numbers(&all.public).contains(&k), "{k}");
    }
    assert!(known.contains(&4) && known.contains(&1_059));

    // A kind at `skip` is never in a list, and a kept ephemeral kind always.
    let rules = [(k(1), Skip), (k(48_123), Skip), (k(24_133), Full)];
    let some = numbers(&lists(&rules, Full, &[48_123]).unwrap().known);
    assert!(!some.contains(&1) && !some.contains(&48_123) && some.contains(&24_133));
    // 64 ephemeral kinds are listed; with 65 live asks for all.
    assert!(lists(&[(r(20_000, 20_063), Full)], Full, &[]).is_some());
    assert!(lists(&[(r(20_000, 20_064), Full)], Full, &[]).is_none());
    // The rules name what they keep: 27,768 of the 55,536 stored kinds are half of them, one more is an open policy.
    assert!(lists(&[(r(30_000, 57_767), Full)], Skip, &[]).is_none());
    assert!(lists(&[(r(30_000, 57_768), Full)], Skip, &[]).is_some());
}

/// The largest list has 2,000 kinds and its `REQ` stays below 16,384 B: the kinds of the registry come first, then those
/// of the record in the order it gives. One set of kinds has one name, whatever the order of the record; another set has
/// another. Source of truth: the bound of docs/spec/collect.md#live-filter; the sha256 of `sha256sum`.
#[test]
fn live_lists_are_bounded_and_named() {
    let record: Vec<u16> = (40_000..50_000).rev().collect();
    let of_registry = numbers(&lists(&[], Full, &[]).unwrap().known);
    let full = numbers(&lists(&[], Full, &record).unwrap().known);
    assert_eq!(full.len(), LISTED_MAX);
    assert!(of_registry.iter().all(|k| full.contains(k)));
    // The first of the record are in, the last are not.
    assert!(full.contains(&49_999) && !full.contains(&40_001));
    let text: Vec<String> = full.iter().map(u16::to_string).collect();
    assert!(text.join(",").len() + 64 < 16_384);

    let name = |record: &[u16]| {
        let l = lists(&[], Full, record).unwrap();
        (l.known.name().to_owned(), l.public.name().to_owned())
    };
    assert_eq!(name(&[48_123, 48_124]), name(&[48_124, 48_123, 7]));
    assert_ne!(name(&[48_123]).0, name(&[48_124]).0);
    assert_ne!(name(&[48_123]).0, name(&[48_123]).1);
    // Kept: 30000 to 65535 and 1; the registry gives 1 and its kinds from 30000 on.
    let one = lists(&[(r(1, 29_999), Skip), (k(0), Skip)], Full, &[48_123]).unwrap();
    assert!(numbers(&one.known).iter().all(|k| *k >= 30_000));
    assert_eq!(one.known.name().len(), 16);
}
