#![allow(clippy::unwrap_used)]

use bigbrotr_core::questions::COUNTS;
use bigbrotr_store::counted::{self, Counted, Counts};

use super::{Next, Range, next, number};

// Property: a range is cut until each part is one event, no event is in two parts, and none is left out. Source of truth:
// the events written here, with the smallest and the largest value of each side.
#[test]
fn a_range_is_cut_down_to_one_event() {
    let events = [
        (0, 0),
        (7, 1),
        (7, 2),
        (7, u64::MAX),
        (8, 0),
        (u64::MAX, 5),
        (u64::MAX, u64::MAX),
    ];
    let holds = |range: &Range, (second, id): &(u64, u64)| {
        (range.seconds.0..=range.seconds.1).contains(second)
            && (range.ids.0..=range.ids.1).contains(id)
    };
    let (mut waiting, mut alone) = (vec![Range::ALL], Vec::new());
    while let Some(range) = waiting.pop() {
        let inside: Vec<_> = events.iter().filter(|event| holds(&range, event)).collect();
        let Some(middle) = inside.get(inside.len() / 2) else {
            continue;
        };
        match range.halves(middle.0) {
            Some((one, two)) => waiting.extend([two, one]),
            None => alone.push(inside),
        }
    }
    assert_eq!(
        alone,
        events.iter().map(|event| vec![event]).collect::<Vec<_>>()
    );
}

// Property: what a count does next, in each state that a run, a kill or a change of the relay map leaves. The new days go
// first; a count of all goes on with its own map; another map alone begins one count of all for a closed day. Source of
// truth: the states written here.
#[test]
fn the_days_go_before_a_count_of_all_and_a_map_makes_one_a_day() {
    let count = COUNTS[0];
    let of = |day, began, map| Counted {
        day,
        began,
        map,
        rule: counted::rule(count),
        ..Counted::default()
    };
    let old = |of: Counted| Counted { rule: 1, ..of };
    let half = Counted {
        month: Some(202_603),
        ..of(9, 9, 1)
    };
    let does = |stands: Option<Counted>, coming: Option<Counted>, map| {
        let mut counts = Counts::default();
        (counts.stands, counts.coming) = (stands, coming);
        next(count, &counts, 10, map)
    };
    let new = Next::All(of(10, 10, 2));
    assert_eq!(does(None, None, 2), new);
    assert_eq!(does(Some(of(10, 3, 2)), None, 2), Next::Nothing);
    assert_eq!(
        does(Some(of(9, 3, 1)), Some(half.clone()), 2),
        Next::Days(of(9, 3, 1))
    );
    assert_eq!(
        does(Some(of(10, 3, 1)), Some(half.clone()), 2),
        Next::All(half.clone())
    );
    assert_eq!(does(Some(of(10, 3, 1)), None, 2), new);
    assert_eq!(does(Some(of(10, 10, 1)), None, 2), Next::Nothing);
    assert_eq!(does(Some(old(of(10, 10, 2))), Some(old(half)), 2), new);
}

// Property: the number of a statement of an older day is smaller, so a sweep by the number spares what is new. Source of
// truth: the times written here.
#[test]
fn a_number_grows_with_its_day() {
    const DAY: i64 = 86_400_000;
    assert!(number(20_000 * DAY - 1, u64::MAX) < number(20_000 * DAY, 0));
    assert_ne!(number(5, 1 << 20), number(5, 1 << 21));
}
