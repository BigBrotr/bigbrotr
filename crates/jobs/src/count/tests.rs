#![allow(clippy::unwrap_used)]

use bigbrotr_core::questions::COUNTS;
use bigbrotr_store::counted::{self, Counted, Counts};

use super::{Next, Range, next};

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
// first; a count of all goes on with its own map; another map is looked at last. Nothing that stands, another rule and a
// request that no count answers begin one, also when another one is half done. Source of truth: the states written here.
#[test]
fn the_days_go_before_a_count_of_all() {
    let count = COUNTS[0];
    let of = |day, map| Counted {
        day,
        map,
        rule: counted::rule(count),
        ..Counted::default()
    };
    let old = |of: Counted| Counted { rule: 1, ..of };
    let half = Counted {
        month: Some(202_603),
        ..of(9, 1)
    };
    let does = |stands: Option<Counted>, coming: Option<Counted>, map| {
        let mut counts = Counts::default();
        (counts.stands, counts.coming) = (stands, coming);
        next(count, &counts, 10, map)
    };
    let new = Next::All(of(10, 2));
    assert_eq!(does(None, None, 2), new);
    assert_eq!(does(Some(of(10, 2)), None, 2), Next::Nothing);
    assert_eq!(
        does(Some(of(9, 1)), Some(half.clone()), 2),
        Next::Days(of(9, 1))
    );
    assert_eq!(
        does(Some(of(10, 1)), Some(half.clone()), 2),
        Next::All(half.clone())
    );
    assert_eq!(does(Some(of(10, 1)), None, 2), Next::Map(of(10, 1)));
    assert_eq!(does(Some(old(of(10, 2))), Some(old(half.clone())), 2), new);

    let asked = |of: Counted| Counted { asked: 7, ..of };
    let does = |stands: Counted, coming: Option<Counted>| {
        let mut counts = Counts::default();
        counts.asked.number = 7;
        (counts.stands, counts.coming) = (Some(stands), coming);
        next(count, &counts, 10, 2)
    };
    let new = Next::All(asked(of(10, 2)));
    assert_eq!(does(of(10, 2), None), new);
    assert_eq!(does(of(10, 2), Some(half.clone())), new);
    assert_eq!(does(of(9, 2), None), Next::Days(of(9, 2)));
    let half = asked(half);
    assert_eq!(does(of(10, 2), Some(half.clone())), Next::All(half));
    assert_eq!(does(asked(of(10, 2)), None), Next::Nothing);
    assert_eq!(does(asked(of(10, 1)), None), Next::Map(asked(of(10, 1))));
}
