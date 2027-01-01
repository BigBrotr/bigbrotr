use bigbrotr_core::keep::Stored;
use bigbrotr_core::policy::Selector;
use bigbrotr_core::time::Date;
use proptest::prelude::*;

use super::*;

const GB: u64 = 1_000_000_000;

fn day(text: &str) -> Date {
    Date::parse_day(text).unwrap()
}

fn seconds(text: &str) -> u64 {
    u64::try_from(day(text).start_ms() / 1_000).unwrap()
}

/// `takes` on 15 January 2027, where the size in force and the one that is wished leave the record from January 2022 on, and
/// the installation began in May 2026.
fn on(rule: &Keep, file: &Keep) -> Takes {
    let floors = |keep: &Keep| {
        let events = match keep.events {
            Events::New => seconds("2026-05-09"),
            Events::Size(_) => seconds("2022-01-01"),
            Events::Since(_) => 0,
        };
        Floors { events, text: 0 }.on(keep, day("2027-01-15"))
    };
    takes((rule, floors(rule)), (file, floors(file))).unwrap()
}

// Property: a rule that can take an event away, now or as time passes, is told from one that cannot. Source of truth: the
// table.
#[test]
fn a_shorter_time_takes() {
    use Events::{New, Size};
    use Since::{All, Months};
    let from = |text| Since::Day(day(text));
    let months = |n| Events::Since(Months(n));
    for (rule, file, is_taken) in [
        (Events::Since(All), months(120), true),
        (Events::Since(All), New, true),
        (Events::Since(All), Size(900 * GB), true),
        (months(18), New, true),
        (months(6), New, false),
        (New, months(120), true),
        (New, Events::Since(All), false),
        (New, New, false),
        (New, Size(900 * GB), true),
        (Size(500 * GB), Size(400 * GB), true),
        (Size(500 * GB), Size(600 * GB), false),
        (Size(500 * GB), Events::Since(from("2022-01-01")), false),
        (Size(500 * GB), Events::Since(from("2022-02-01")), true),
        (Size(500 * GB), Events::Since(All), false),
        (Size(500 * GB), months(120), true),
    ] {
        let keep = |events| Keep {
            events,
            ..Keep::ALL
        };
        let takes = Takes {
            events: is_taken,
            ..Takes::default()
        };
        assert_eq!(on(&keep(rule), &keep(file)), takes, "{rule:?} to {file:?}");
    }
    for (rule, file, is_taken) in [
        (All, Months(120), true),
        (All, from("2024-01-01"), true),
        (Months(18), Months(17), true),
        (Months(18), Months(18), false),
        (Months(18), Months(19), false),
        (Months(18), All, false),
        (Months(18), from("2025-07-31"), false),
        (Months(18), from("2025-08-01"), true),
        (from("2024-01-01"), from("2023-12-31"), false),
        (from("2024-01-01"), from("2024-02-01"), true),
        // it keeps more today, and less in two years
        (from("2024-01-01"), Months(60), true),
    ] {
        let events = |since| Keep {
            events: Events::Since(since),
            ..Keep::ALL
        };
        let takes = Takes {
            events: is_taken,
            ..Takes::default()
        };
        assert_eq!(
            on(&events(rule), &events(file)),
            takes,
            "{rule:?} to {file:?}"
        );
        let text = |text| Keep { text, ..Keep::ALL };
        let takes = Takes {
            text: is_taken,
            ..Takes::default()
        };
        assert_eq!(
            on(&text(rule), &text(file)),
            takes,
            "text, {rule:?} to {file:?}"
        );
    }
}

fn stored() -> impl Strategy<Value = Stored> {
    prop_oneof![
        Just(Stored::Nothing),
        Just(Stored::WithoutText),
        Just(Stored::Whole)
    ]
}

fn any_keep() -> impl Strategy<Value = Keep> {
    let kinds = prop::collection::btree_map(0_u16..14, stored(), 0..5);
    let text_max = prop::option::of(0_u32..3);
    (kinds, stored(), text_max).prop_map(|(kinds, others, text_max)| Keep {
        kinds: (kinds.into_iter())
            .map(|(kind, stored)| (Selector::Kind(Kind(kind)), stored))
            .collect(),
        others,
        text_max,
        ..Keep::ALL
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    // Property: what a rule takes away by kind and by length is what the old one keeps and the new one does not, kind by
    // kind. Source of truth: the line of each kind in both files, and `others` without one.
    #[test]
    fn what_goes_by_kind(rule in any_keep(), file in any_keep()) {
        let takes = on(&rule, &file);
        let holds = |runs: &[RangeInclusive<u16>], kind| runs.iter().any(|run| run.contains(&kind));
        for kind in (0..20).chain([u16::MAX]) {
            let of = |keep: &Keep| {
                let line = keep.kinds.iter().find(|(s, _)| *s == Selector::Kind(Kind(kind)));
                line.map_or(keep.others, |(_, stored)| *stored)
            };
            let (old, new) = (of(&rule), of(&file));
            let (gone, bare) = (holds(&takes.kinds, kind), holds(&takes.text_of, kind));
            prop_assert_eq!(gone, new == Stored::Nothing && old != Stored::Nothing);
            prop_assert_eq!(bare, new == Stored::WithoutText && old == Stored::Whole);
        }
        let max = |keep: &Keep| keep.text_max.unwrap_or(u32::MAX);
        prop_assert_eq!(takes.long_text, max(&file) < max(&rule));
        prop_assert!(!takes.events && !takes.text);
    }
}
