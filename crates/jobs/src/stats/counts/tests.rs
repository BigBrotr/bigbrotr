use bigbrotr_core::keep::{Keep, Removed, Rule, Stored};
use bigbrotr_core::policy::{STANDING, Selector};
use bigbrotr_core::{Kind, KindRuns};

use super::{
    Count, Last, Old, Slice, Standing, Taken, as_text, due_count, mirrors, most_events, slices,
};

/// The second in which 2026-12 begins, and that of 2026-11.
const DECEMBER: u64 = 1_796_083_200;
const NOVEMBER: u64 = 1_793_491_200;

/// Counted up to the day 100 from the day 90 on, with the removal 7, and two months that can be counted again.
fn counted() -> Standing {
    Standing {
        last: Some(Last {
            day: 100,
            removal: 7,
            first_day: 90,
            ..Last::default()
        }),
        open: None,
        is_old: true,
        days: None,
        closed: Some(100),
        removal: Some(7),
        old: None,
        months: vec![0, 202_611, 202_612],
        closed_months: Vec::new(),
        cut_months: Vec::new(),
        opened: Vec::new(),
        taken: Vec::new(),
    }
}

// Property: the next count is the next closed day; then old numbers become one; then a month that a wider rule opened, the
// newest first; then, a week after the last month, the one after it; no month with a removal that the nights do not know.
// Source of truth: the rule written by hand, case by case.
#[test]
fn which_count_is_due() {
    let with = |change: &dyn Fn(&mut Standing, &mut Last)| {
        let mut s = counted();
        let mut last = s.last.clone().unwrap();
        change(&mut s, &mut last);
        s.last = Some(last);
        due_count(&s)
    };
    let old = || {
        Some(Old {
            numbers: vec![1, 2],
            day: 60,
        })
    };
    let after = |month_day, month| {
        with(&|_, last| (last.month_day, last.month) = (Some(month_day), Some(month)))
    };
    let cases = [
        ("nothing is there", due_count(&Standing::default()), None),
        (
            "nothing is counted, the record begins at 90",
            due_count(&Standing {
                last: None,
                days: Some((90, 101)),
                ..counted()
            }),
            Some(Count::Night(90)),
        ),
        (
            "nothing is counted, the first day is open",
            due_count(&Standing {
                last: None,
                days: Some((101, 101)),
                ..counted()
            }),
            Some(Count::Open(101)),
        ),
        (
            "no day is closed yet, and the second has begun",
            due_count(&Standing {
                last: None,
                days: Some((101, 102)),
                closed: None,
                ..counted()
            }),
            Some(Count::Open(102)),
        ),
        (
            "the open day was counted some minutes ago",
            due_count(&Standing {
                last: None,
                days: Some((101, 101)),
                is_old: false,
                ..counted()
            }),
            None,
        ),
        (
            "the open day was counted some minutes ago, and is closed now",
            due_count(&Standing {
                last: None,
                days: Some((101, 102)),
                is_old: false,
                closed: Some(101),
                ..counted()
            }),
            Some(Count::Night(101)),
        ),
        (
            "one day waits",
            with(&|s, _| s.closed = Some(101)),
            Some(Count::Night(101)),
        ),
        (
            "five days wait",
            with(&|s, _| s.closed = Some(105)),
            Some(Count::Night(101)),
        ),
        ("no day is closed", with(&|s, _| s.closed = None), None),
        (
            "a removal is at work",
            with(&|s, _| (s.closed, s.removal) = (Some(101), None)),
            None,
        ),
        (
            "old numbers",
            with(&|s, _| s.old = old()),
            Some(Count::Fold(60)),
        ),
        (
            "old numbers, and a day waits",
            with(&|s, _| (s.old, s.closed) = (old(), Some(101))),
            Some(Count::Night(101)),
        ),
        ("the first month", with(&|_, _| ()), Some(Count::Month(0))),
        ("the first week", with(&|_, last| last.first_day = 94), None),
        (
            "a week after a month",
            after(93, 0),
            Some(Count::Month(202_611)),
        ),
        ("six days after a month", after(94, 0), None),
        (
            "after the last month, the first",
            after(93, 202_612),
            Some(Count::Month(0)),
        ),
        (
            "after a month that is closed now",
            after(93, 202_610),
            Some(Count::Month(202_611)),
        ),
        (
            "a removal that no night knows",
            with(&|s, _| s.removal = Some(8)),
            None,
        ),
        (
            "no month can be counted",
            with(&|s, _| s.months.clear()),
            None,
        ),
        (
            "a wider rule opened two months, on the day after a month",
            with(&|s, last| (s.opened, last.month_day) = (vec![202_609, 202_610], Some(99))),
            Some(Count::Month(202_610)),
        ),
        (
            "a wider rule opened a month, and a day waits",
            with(&|s, _| (s.opened, s.closed) = (vec![202_610], Some(101))),
            Some(Count::Night(101)),
        ),
        (
            "a wider rule opened a month, and a removal that no night knows",
            with(&|s, _| (s.opened, s.removal) = (vec![202_610], Some(8))),
            None,
        ),
    ];
    for (case, is, want) in cases {
        assert_eq!(is, want, "{case}");
    }
}

// Property: what the rule took stays out as long as the rule would take some of it again, for its age or for its kind.
// Source of truth: the cases by hand.
#[test]
fn what_is_out() {
    let standing: KindRuns = STANDING.into_iter().collect();
    let aging = KindRuns::all().without(&standing);
    let reactions: KindRuns = [Kind(7)].into_iter().collect();
    let all = |floor| Rule::new(&Keep::ALL, floor, 0, Removed::default()).unwrap();
    let no_reactions = Keep {
        kinds: vec![(Selector::Kind(Kind(7)), Stored::Nothing)],
        ..Keep::ALL
    };
    let no_reactions = Rule::new(&no_reactions, 0, 0, Removed::default()).unwrap();
    for (kinds, rule, is_out) in [
        (&aging, all(NOVEMBER), false),
        (&aging, all(NOVEMBER + 1), true),
        (&aging, no_reactions.clone(), true),
        (&reactions, all(0), false),
        (&reactions, no_reactions, true),
        (&standing, all(DECEMBER), false),
    ] {
        let taken = Taken {
            month: 202_611,
            since: NOVEMBER,
            until: DECEMBER,
            kinds: kinds.clone(),
            is_whole: false,
        };
        assert_eq!(taken.is_out(&rule), is_out, "{kinds:?}");
    }
}

// Property: months that touch are one time for each statement, and two sorts of kinds are two. Source of truth: the text by
// hand.
#[test]
fn what_was_taken_as_text() {
    let of = |since, until, kind| Taken {
        month: 0,
        since,
        until,
        kinds: [Kind(kind)].into_iter().collect(),
        is_whole: false,
    };
    assert_eq!(as_text(&[]), "[]");
    let all = [of(0, 10, 1), of(0, 10, 7), of(10, 20, 1), of(30, 40, 1)];
    assert_eq!(
        as_text(&all),
        "[(0,20,[(1,1)]),(0,10,[(7,7)]),(30,40,[(1,1)])]"
    );
}

// Property: the slices have every hour once, in order, with at most `most` rows together, but for an hour that has more:
// that one is cut by its ids. Source of truth: the cases by hand.
#[test]
fn slices_hold_every_hour() {
    let one = |a, b| Slice {
        a,
        b,
        part: 0,
        parts: 1,
    };
    type Hours = &'static [(u64, u64)];
    let cases: [(Hours, Vec<Slice>); 5] = [
        (&[], vec![]),
        (&[(0, 10)], vec![one(0, 3_599)]),
        (
            &[(0, 4), (7_200, 6), (10_800, 1)],
            vec![one(0, 10_799), one(10_800, 14_399)],
        ),
        (
            &[(0, 21), (3_600, 1)],
            vec![
                Slice {
                    a: 0,
                    b: 3_599,
                    part: 0,
                    parts: 3,
                },
                Slice {
                    a: 0,
                    b: 3_599,
                    part: 1,
                    parts: 3,
                },
                Slice {
                    a: 0,
                    b: 3_599,
                    part: 2,
                    parts: 3,
                },
                one(3_600, 7_199),
            ],
        ),
        (
            &[(u64::MAX / 3_600 * 3_600, 1)],
            vec![one(u64::MAX / 3_600 * 3_600, u64::MAX)],
        ),
    ];
    for (hours, want) in cases {
        assert_eq!(slices(hours, 10), want, "{hours:?}");
    }
}

// Property: the relay with most events comes first, then always the one that adds most to those before it, of two that add the
// same the one with the lower number, and none that adds nothing. Source of truth: the sets, by hand.
#[test]
fn each_relay_adds_what_those_before_it_lack() {
    let sets = [
        (vec![1, 2], 10),
        (vec![2, 3], 5),
        (vec![3], 4),
        (vec![4, 5], 4),
        (vec![1], 1),
    ];
    assert_eq!(most_events(&sets), (vec![2, 3, 4, 1], vec![15, 4, 4, 1]));
    assert_eq!(most_events(&[]), (Vec::new(), Vec::new()));
}

// Property: relays that are mirrors of each other, also by way of a third one, are all of the one with the lowest number.
// Source of truth: the pairs, by hand.
#[test]
fn mirrors_of_mirrors_are_one() {
    let pairs = [(3, 9), (2, 5), (5, 9), (7, 8)];
    assert_eq!(mirrors(&pairs), (vec![3, 5, 8, 9], vec![2, 2, 7, 2]));
}
