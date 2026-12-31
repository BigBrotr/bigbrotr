use std::collections::HashSet;

use bigbrotr_core::EventId;
use proptest::prelude::*;

use super::{BROKE, ById, Found, Next};

fn id(n: u32) -> EventId {
    let mut id = [0; 32];
    id[..4].copy_from_slice(&n.to_be_bytes());
    EventId(id)
}

/// How a made relay answers: each answer is of the next one of `turns`, and from the last one on it is good.
#[derive(Clone, Copy, Debug)]
enum Answers {
    Well,
    /// With nothing, whatever it has.
    Empty,
    /// With some events, and no end.
    Breaks,
}

struct Relay {
    has: HashSet<EventId>,
    /// Its newest event: another one each time.
    newest: u32,
    cut: usize,
    /// It does not know a question by id, and gives its newest events.
    ignores: bool,
}

/// Asks `relay` for `ids`: what came, how many questions that took, and whether it ended in trouble.
fn asks(
    relay: &mut Relay,
    ids: &[EventId],
    most: usize,
    broke: u32,
    turns: &[Answers],
) -> (Found, usize, bool) {
    let mut by_id = ById::new(ids.to_vec(), most, None, broke);
    let mut turns = turns.iter().copied();
    for n in 0.. {
        assert!(n < 10_000, "it does not end");
        let asked = match by_id.next() {
            Next::Ask(ids) => {
                assert!(ids.len() <= most.max(2) && !ids.is_empty());
                ids
            }
            Next::Newest => {
                relay.newest += 1;
                relay.has.insert(id(relay.newest));
                vec![id(relay.newest)]
            }
            end => return (by_id.found(), n, end == Next::Trouble),
        };
        let has = relay.has.iter().copied();
        let mut came: Vec<EventId> = has
            .filter(|id| relay.ignores || asked.contains(id))
            .collect();
        came.sort_unstable_by(|a, b| b.cmp(a));
        came.truncate(relay.cut);
        match turns.next().unwrap_or(Answers::Well) {
            Answers::Empty => by_id.answered(),
            Answers::Well => {
                came.iter().for_each(|id| _ = by_id.event(*id));
                by_id.answered();
            }
            Answers::Breaks => {
                came.iter().skip(1).for_each(|id| _ = by_id.event(*id));
                by_id.broken();
            }
        }
    }
    unreachable!()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(5_000))]

    /// Whatever the answers are and wherever they are cut, down to one event each, and also when they are answers to nothing
    /// that was asked: what counts as given the relay has, and what counts as not given it has not. When every answer is
    /// good, no id is left.
    #[test]
    fn what_is_not_given_the_relay_has_not(
        has in prop::collection::vec(any::<bool>(), 0..60),
        most in 1..20_usize,
        cut in 1..15_usize,
        ignores in any::<bool>(),
        turns in prop::collection::vec(prop_oneof![
            2 => Just(Answers::Well), 1 => Just(Answers::Empty), 1 => Just(Answers::Breaks)
        ], 0..40),
    ) {
        let ids: Vec<EventId> = (0..60).take(has.len()).map(id).collect();
        let of = ids.iter().zip(&has).filter(|(_, has)| **has);
        let mut relay = Relay { has: of.map(|(id, _)| *id).collect(), newest: 1_000, cut, ignores };
        // One event and now and then none is all that such a relay shows of itself: nothing tells its two faults apart.
        let is_told = |t: &Answers| cut > 1 || !matches!(t, Answers::Empty);
        let turns: Vec<Answers> = turns.into_iter().filter(is_told).collect();
        let (found, questions, is_trouble) = asks(&mut relay, &ids, most, 0, &turns);
        prop_assert!(found.given.iter().all(|id| relay.has.contains(id)));
        prop_assert!(!found.not_given.iter().any(|id| relay.has.contains(id)));
        let known = found.given.len() + found.not_given.len();
        prop_assert!(known <= ids.len());
        if !ignores && turns.iter().all(|t| matches!(t, Answers::Well)) {
            prop_assert!(known == ids.len() && !is_trouble && found.is_answered());
            let a_question = most.max(2) - 1;
            prop_assert!(questions <= 2 + 2 * ids.len().div_ceil(a_question) + ids.len().div_ceil(cut.min(a_question)));
        }
    }
}

/// It gives its newest event each time and no answer to a question by id: that is found out once, then each time with one
/// question. An answer makes it one that answers again.
#[test]
fn a_relay_that_does_not_answer_by_id_is_soon_left() {
    let relay = || Relay {
        has: HashSet::new(),
        newest: 0,
        cut: 500,
        ignores: false,
    };
    let turns: Vec<Answers> = (0..40)
        .map(|n| {
            if n % 2 == 1 {
                Answers::Well
            } else {
                Answers::Breaks
            }
        })
        .collect();
    let ids: Vec<EventId> = (100..2_000).map(id).collect();
    let (found, questions, is_trouble) = asks(&mut relay(), &ids, 500, 0, &turns);
    assert!(found.not_given.is_empty() && !found.is_answered() && !is_trouble);
    assert_eq!(
        (found.broke, questions),
        (BROKE, 2 * usize::try_from(BROKE).unwrap() - 1)
    );
    let (found, questions, _) = asks(&mut relay(), &ids, 500, found.broke, &turns);
    assert_eq!((found.not_given.len(), questions), (0, 1));
    let (found, questions, _) = asks(&mut relay(), &ids, 500, found.broke, &[]);
    assert_eq!(
        (found.not_given.len(), found.broke, questions),
        (1_900, 0, 10)
    );
}
