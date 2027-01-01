use std::collections::BTreeSet;

use bigbrotr_core::Window;
use proptest::prelude::*;

use super::{Compared, Listing, Next};
use crate::reading::Question;

const LIMIT: usize = 50;
const END: u64 = 100_000;

/// What a made relay does with a list.
#[derive(Clone, Copy, Debug)]
enum Lists {
    Whole,
    /// It names so many of the newest, or of the oldest, and says nothing of the others.
    Newest(usize),
    Oldest(usize),
    /// It refuses more than so many, or does not answer.
    AtMost(usize),
    SilentAbove(usize),
    Never,
}

/// `created_at` and a number that makes the event.
type Event = (u64, u32);

#[derive(Clone, Debug)]
struct Relay {
    events: BTreeSet<Event>,
    lists: Lists,
    /// The most events of an answer.
    cut: usize,
}

impl Relay {
    fn within(&self, w: Window) -> Vec<Event> {
        let of = self.events.range((w.t_from, 0)..(w.t_to, 0));
        of.copied().collect()
    }

    fn list(&self, w: Window) -> Result<Vec<Event>, Compared> {
        let mut all = self.within(w);
        match self.lists {
            Lists::Whole => {}
            Lists::Newest(n) => drop(all.drain(..all.len().saturating_sub(n))),
            Lists::Oldest(n) => all.truncate(n),
            Lists::AtMost(n) if all.len() > n => return Err(Compared::TooLarge),
            Lists::SilentAbove(n) if all.len() > n => return Err(Compared::NoAnswer),
            Lists::AtMost(_) | Lists::SilentAbove(_) => {}
            Lists::Never => return Err(Compared::Unknown),
        }
        Ok(all)
    }

    fn answer(&self, q: &Question) -> Vec<Event> {
        let asked = Window {
            t_from: q.since.unwrap_or(0),
            t_to: q.until + 1,
        };
        let all = self.within(asked);
        all.into_iter().rev().take(q.limit.min(self.cut)).collect()
    }
}

/// The times that the lists proved and those that went to pages, each from the top down, and the number of steps.
fn read(relay: &Relay, window: Window, length: u64) -> (Vec<Window>, Vec<Window>, usize) {
    let mut listing = Listing::new(window, None, LIMIT, length);
    let (mut proved, mut paged) = (Vec::new(), Vec::new());
    let mut came = BTreeSet::new();
    let mut top = window.t_to;
    for steps in 0..20_000 {
        match listing.next() {
            Next::Compare(w) => {
                assert_eq!(w.t_to, top);
                listing.compared(match relay.list(w) {
                    Ok(list) => {
                        let oldest = list.first().map(|(at, _)| *at);
                        came.extend(list);
                        Compared::Whole { oldest }
                    }
                    Err(how) => how,
                });
            }
            Next::Ask(q) => {
                for e in relay.answer(&q) {
                    listing.event(e.0, came.contains(&e));
                }
                if let Some(settled) = listing.answered() {
                    let w = settled.window;
                    assert_eq!(w.t_to, top);
                    let all = relay.within(w);
                    assert!(all.iter().all(|e| came.contains(e)), "{w:?} of {relay:?}");
                    top = w.t_from;
                    proved.push(w);
                }
            }
            Next::Pages(w) => {
                assert_eq!(w.t_to, top);
                top = w.t_from;
                paged.push(w);
                listing.settle();
            }
            Next::Done => {
                assert_eq!(top, window.t_from, "all of the time is read");
                return (proved, paged, steps);
            }
        }
    }
    panic!("the reading does not end: {relay:?}");
}

fn lists() -> impl Strategy<Value = Lists> {
    prop_oneof![
        Just(Lists::Whole),
        (1..200_usize).prop_map(Lists::Newest),
        (1..200_usize).prop_map(Lists::Oldest),
        (1..200_usize).prop_map(Lists::AtMost),
        (1..200_usize).prop_map(Lists::SilentAbove),
        Just(Lists::Never),
    ]
}

/// Single events, and seconds that hold many.
fn events() -> impl Strategy<Value = BTreeSet<Event>> {
    let bursts = prop::collection::vec((0..END, 1..90_u32), 0..40);
    let single = prop::collection::vec((0..END, 100..100_000_u32), 0..300);
    (bursts, single).prop_map(|(bursts, single)| {
        let many = bursts
            .iter()
            .flat_map(|&(at, n)| (0..n).map(move |n| (at, n)));
        many.chain(single).collect()
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(20_000))]

    // Property: a time that a list proved has no event that the list lacks, however the relay cuts its lists at an end;
    // the pieces go from the top to the bottom with no hole, and the reading ends. The truth is what the made relay holds.
    #[test]
    fn a_cut_list_proves_nothing(
        events in events(),
        lists in lists(),
        cut in 30..80_usize,
        from in 0..END,
        length in 1..2 * END,
    ) {
        let relay = Relay { events, lists, cut };
        read(&relay, Window { t_from: from, t_to: END }, length);
    }
}

fn spread(n: u64) -> BTreeSet<Event> {
    (0..n).map(|i| (i * END / n, 0)).collect()
}

const ALL: Window = Window {
    t_from: 0,
    t_to: END,
};

// Property: an honest relay is read by its lists alone, one comparison and two questions for all of it; one with no lists
// goes to pages after one question.
#[test]
fn an_honest_relay_costs_three_questions() {
    let relay = |lists| Relay {
        events: spread(3_000),
        lists,
        cut: LIMIT,
    };
    let honest = read(&relay(Lists::Whole), ALL, u64::MAX);
    assert_eq!(honest, (vec![ALL], vec![], 3));
    let without = read(&relay(Lists::Never), ALL, u64::MAX);
    assert_eq!(without, (vec![], vec![ALL], 2));
}

// Property: a relay that compares at most some ids is read by lists all the same, in pieces that fit; one that stays silent
// twice is not asked for a list again.
#[test]
fn a_limit_of_the_relay_makes_the_pieces() {
    let mut relay = Relay {
        events: spread(3_000),
        lists: Lists::AtMost(1_000),
        cut: LIMIT,
    };
    let (proved, paged, steps) = read(&relay, ALL, u64::MAX);
    assert!(paged.is_empty() && proved.len() <= 6 && steps <= 24);
    relay.lists = Lists::SilentAbove(0);
    let (proved, paged, steps) = read(&relay, ALL, u64::MAX);
    assert_eq!((proved, paged, steps), (vec![], vec![ALL], 3));
}
