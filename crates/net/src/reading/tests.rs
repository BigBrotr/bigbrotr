use std::collections::HashSet;
use std::ops::Range;

use bigbrotr_core::reading::Reason;
use bigbrotr_core::{EventId, Kind, Window};
use proptest::prelude::*;

use super::{EVENTS, FEW, Fate, MORE, Next, Question, Reading};

const DAY: u64 = 86_400;
const TOP: u64 = 400 * DAY;

/// How an answer ends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ends {
    Whole,
    Breaks,
    Refused,
}

/// How a made relay answers. It gives the newest events first and never more than `cut`.
#[derive(Clone, Debug)]
struct Relay {
    /// `created_at`, kind and a number that makes the id: the newest first.
    events: Vec<(u64, u16, u32)>,
    cut: usize,
    /// An answer that would have this event breaks off before it.
    corrupt: Option<usize>,
    /// Every so many answers, one is empty or has no end.
    empties: usize,
    breaks: usize,
    /// One event of another time goes with each answer.
    foreign: bool,
    /// It gives the oldest events first.
    rises: bool,
    /// It gives its newest events, whatever time and kinds are asked.
    ignores: bool,
    /// It refuses each question that begins, or that ends, before these seconds.
    refuses: (u64, u64),
    asked: usize,
}

impl Relay {
    fn of(mut events: Vec<(u64, u16, u32)>, cut: usize) -> Relay {
        events.sort_unstable_by(|a, b| b.cmp(a));
        events.dedup();
        Relay {
            events,
            cut,
            corrupt: None,
            empties: usize::MAX,
            breaks: usize::MAX,
            foreign: false,
            rises: false,
            ignores: false,
            refuses: (0, 0),
            asked: 0,
        }
    }

    fn answer(&mut self, q: &Question) -> (Vec<(u64, u16, u32)>, Ends) {
        self.asked += 1;
        if self.asked.is_multiple_of(self.breaks) {
            return (Vec::new(), Ends::Breaks);
        }
        if self.asked.is_multiple_of(self.empties) {
            return (Vec::new(), Ends::Whole);
        }
        let (since, until) = self.refuses;
        if q.since.is_some_and(|at| at < since) || q.until < until {
            return (Vec::new(), Ends::Refused);
        }
        let mut came = Vec::new();
        let mut events: Vec<_> = self.events.iter().enumerate().collect();
        if self.rises {
            events.reverse();
        }
        for (n, e) in events {
            let of_kind = q.kinds.as_ref().is_none_or(|k| k.contains(&Kind(e.1)));
            let is_of = e.0 <= q.until && e.0 >= q.since.unwrap_or(0) && of_kind;
            if !is_of && !self.ignores {
                continue;
            }
            if came.len() >= q.limit.min(self.cut) {
                break;
            }
            if self.corrupt == Some(n) {
                return (came, Ends::Breaks);
            }
            came.push(*e);
        }
        (came, Ends::Whole)
    }
}

fn id(n: u32) -> EventId {
    let mut id = [0; 32];
    id[..4].copy_from_slice(&n.to_le_bytes());
    EventId(id)
}

fn kinds(of: &[u16]) -> Option<std::sync::Arc<[Kind]>> {
    Some(of.iter().map(|k| Kind(*k)).collect())
}

/// What a reading came to: the times read, the seconds of them that were named, what came, and why it came to no end.
struct Got {
    read: Vec<Window>,
    named: Vec<u64>,
    came: HashSet<u32>,
    trouble: Option<Reason>,
    questions: usize,
}

fn read(r: &mut Relay, w: Window, of: Option<&[u16]>) -> Got {
    let mut reading = Reading::new(w, of.and_then(kinds), EVENTS, TOP);
    let mut got = Got {
        read: Vec::new(),
        named: Vec::new(),
        came: HashSet::new(),
        trouble: None,
        questions: 0,
    };
    let mut top = w.t_to;
    loop {
        let q = match reading.next() {
            Next::Ask(q) => q.clone(),
            Next::Done => break,
            Next::Trouble | Next::Stuck => {
                got.trouble = Some(reading.why());
                break;
            }
        };
        got.questions += 1;
        assert!(got.questions < 6_000, "the reading does not end: {r:?}");
        let (came, ends) = r.answer(&q);
        if r.foreign {
            assert_eq!(
                reading.event(id(u32::MAX), q.until + 1, Some(Kind(1))),
                Fate::Wrong
            );
        }
        for (at, kind, n) in came {
            match reading.event(id(n), at, Some(Kind(kind))) {
                Fate::Wrong => assert!(r.ignores),
                Fate::New | Fate::Again => _ = got.came.insert(n),
            }
        }
        let settled = match ends {
            Ends::Whole => reading.answered(),
            Ends::Breaks => {
                reading.broken();
                None
            }
            Ends::Refused => {
                reading.refused();
                None
            }
        };
        if let Some(s) = settled {
            assert_eq!(
                s.window.t_to, top,
                "each settled time goes on under the last"
            );
            assert!(s.window.t_from < top && s.window.t_from >= w.t_from);
            assert!(s.unread.iter().all(|at| s.window.contains(*at)));
            top = s.window.t_from;
            got.read.push(s.window);
            got.named.extend(s.unread);
        }
    }
    assert!(
        got.trouble.is_some() || top == w.t_from || w.is_empty(),
        "all is settled"
    );
    got
}

/// The events of `r` in the time that the reading says it read, and that did not come.
fn lacks(r: &Relay, got: &Got, of: Option<&[u16]>) -> Vec<(u64, u16, u32)> {
    let is_read = |at: u64| got.read.iter().any(|w| w.contains(at)) && !got.named.contains(&at);
    let events = r
        .events
        .iter()
        .filter(|e| of.is_none_or(|k| k.contains(&e.1)));
    let lacks = events.filter(|e| is_read(e.0) && !got.came.contains(&e.2));
    lacks.copied().collect()
}

fn w(t_from: u64, t_to: u64) -> Window {
    Window { t_from, t_to }
}

/// `n` events of one second.
fn second(at: u64, kind: u16, from: u32, n: u32) -> impl Iterator<Item = (u64, u16, u32)> {
    (from..from + n).map(move |n| (at, kind, n))
}

#[test]
fn a_quiet_time_costs_two_questions() {
    let mut r = Relay::of(vec![(TOP - 30 * DAY, 1, 1), (TOP - DAY, 1, 2)], 500);
    let got = read(&mut r, w(TOP - 20 * DAY, TOP - 2 * DAY), None);
    assert_eq!(got.read, [w(TOP - 20 * DAY, TOP - 2 * DAY)]);
    assert_eq!(
        got.questions, 2,
        "nothing came, and one event below shows that it is true"
    );
}

/// 999 events: two answers, the oldest second of them, and what is below it.
#[test]
fn the_second_at_the_edge_of_an_answer_is_asked_again() {
    let events = (0..999).map(|n| (TOP - 10 - u64::from(n / 4), 1, n));
    let mut r = Relay::of(events.collect(), 500);
    let got = read(&mut r, w(TOP - 10_000, TOP), None);
    assert_eq!((got.came.len(), got.named.len()), (999, 0));
    assert!(lacks(&r, &got, None).is_empty());
}

#[test]
fn a_second_larger_than_an_answer_is_read_by_kind_or_named() {
    let at = TOP - 100;
    let events: Vec<_> = second(at, 1, 0, 400)
        .chain(second(at, 7, 1_000, 400))
        .collect();
    let older = [(at - 50, 1, 5_000)];
    let mut r = Relay::of([&events[..], &older].concat(), 500);
    let time = w(at - 40, TOP);
    let got = read(&mut r, time, Some(&[1, 6, 7]));
    assert_eq!(
        (got.came.len(), got.named.len()),
        (801, 0),
        "each kind fits in one answer"
    );
    let got = read(&mut r, time, None);
    assert_eq!(
        got.named,
        [at],
        "a kind that no answer showed can be there too"
    );
    assert!(got.came.len() >= 800);

    let mut r = Relay::of(second(at, 1, 0, 900).chain(older).collect(), 500);
    let got = read(&mut r, time, Some(&[1]));
    assert_eq!((got.named, got.trouble), (vec![at], None));
}

/// The one second of a relay with nothing below it: only how many came tells whether it was cut.
#[test]
fn the_oldest_second_of_a_relay() {
    let time = w(TOP - 100 * DAY, TOP);
    let at = TOP - 40 * DAY;
    let few = u32::try_from(FEW).unwrap();
    for (n, larger, is_named) in [
        (1, 0, false),
        (few - 1, 0, false),
        (few, 0, true),
        (60, 200, false),
    ] {
        let above = (0..larger).map(|n| (TOP - DAY - u64::from(n), 1, 10_000 + n));
        let mut r = Relay::of(second(at, 1, 0, n).chain(above).collect(), 500);
        let got = read(&mut r, time, Some(&[1]));
        assert_eq!(
            got.named == [at],
            is_named,
            "{n} events, {larger} in another answer"
        );
        assert!(got.trouble.is_none());
        assert!(lacks(&r, &got, None).is_empty());
    }
}

#[test]
fn an_empty_answer_counts_only_from_a_relay_that_answers() {
    let mut r = Relay::of(Vec::new(), 500);
    let got = read(&mut r, w(0, TOP), None);
    assert!(got.trouble.is_some() && got.read.is_empty());
    assert_eq!(got.questions, 3, "the time, below it, and the proof");

    // It has an event of a minute ago alone: each empty answer proves twice the time of the one before.
    let mut r = Relay::of(vec![(TOP - 60, 1, 1)], 500);
    let got = read(&mut r, w(0, TOP - 2 * DAY), None);
    let days: Vec<u64> = got.read.iter().map(|w| (w.t_to - w.t_from) / DAY).collect();
    assert_eq!(days, [1, 2, 4, 8, 16, 32, 64, 128, 143]);
}

#[test]
fn a_foreign_event_in_each_answer_hides_nothing_and_many_end_it() {
    let mut r = Relay::of(
        (0..900).map(|n| (TOP - 5 - u64::from(n), 1, n)).collect(),
        100,
    );
    r.foreign = true;
    let got = read(&mut r, w(TOP - 2_000, TOP), None);
    // No answer shows that nothing is under the oldest event.
    assert_eq!(
        (got.came.len(), got.trouble),
        (900, Some(Reason::GaveOthers))
    );
    assert_eq!(lacks(&r, &got, None), []);

    let mut reading = Reading::new(w(0, TOP), None, EVENTS, TOP);
    for n in 0..30 {
        reading.event(id(n), TOP + 5, Some(Kind(1)));
    }
    assert_eq!(reading.answered(), None);
    assert_eq!(*reading.next(), Next::Trouble);
}

/// The relay cannot give one event, and each answer that would have it has no end: only its second is lost.
/// It shows its newest events, whatever is asked: that says of no other time that it is empty, and the reading says why.
#[test]
fn a_relay_that_ignores_the_times_has_no_empty_time() {
    let events = (1..40).map(|n| (TOP - 60 * u64::from(n), 1, n));
    let events: Vec<_> = events.collect();
    for (time, cut) in [(w(0, TOP), 1), (w(0, TOP - 600), 1), (w(0, TOP), 30)] {
        let mut r = Relay::of(events.clone(), cut);
        r.ignores = true;
        let got = read(&mut r, time, None);
        assert_eq!(lacks(&r, &got, None), []);
        assert!(got.questions < 60, "{}", got.questions);
        assert_eq!(got.trouble, Some(Reason::GaveOthers));
    }
}

#[test]
fn a_question_that_breaks_is_halved_down_to_the_second() {
    let events: Vec<_> = (0..3_000)
        .map(|n| (TOP - 7 - 60 * u64::from(n), 1, n))
        .collect();
    let mut r = Relay::of(events, 500);
    r.corrupt = Some(1_700);
    let time = w(TOP - 200_000, TOP);
    let got = read(&mut r, time, None);
    let lost = r.events[1_700].0;
    assert_eq!(got.named, [lost]);
    assert!(got.trouble.is_none());
    assert!(got.came.len() >= 2_999 && lacks(&r, &got, None).is_empty());
    assert!(got.questions < 200, "{} questions", got.questions);
}

/// It takes no old first second: the same time is asked without one, and is read to its end. One that refuses what is old
/// however it is asked is read down to there, and left after a few questions.
#[test]
fn a_question_that_is_refused_is_asked_in_another_form() {
    let events: Vec<_> = (0..3_000)
        .map(|n| (TOP - 7 - 60 * u64::from(n), 1, n))
        .collect();
    let (time, old) = (w(TOP - 200_000, TOP), TOP - 60_000);
    let mut r = Relay::of(events.clone(), 500);
    r.refuses = (old, 0);
    let got = read(&mut r, time, None);
    assert_eq!((got.came.len(), got.trouble), (3_000, None));
    assert!(got.questions < 15, "{}", got.questions);

    let mut r = Relay::of(events, 500);
    r.refuses = (old, old);
    let got = read(&mut r, time, None);
    assert!(got.trouble.is_some() && got.named.is_empty());
    assert!(got.read.last().is_some_and(|w| w.t_from <= old));
    assert!(lacks(&r, &got, None).is_empty());
    assert!(got.questions < 15, "{}", got.questions);
}

#[test]
fn a_relay_that_answers_only_the_proof_is_left_soon() {
    let mut r = Relay::of(vec![(TOP - DAY, 1, 1)], 500);
    let mut reading = Reading::new(w(0, TOP), None, EVENTS, TOP);
    let mut questions = 0;
    while let Next::Ask(q) = reading.next().clone() {
        questions += 1;
        if q.limit == 1 {
            let (came, _) = r.answer(&q);
            reading.event(id(1), came[0].0, Some(Kind(1)));
            reading.answered();
        } else {
            reading.broken();
        }
    }
    assert_eq!(*reading.next(), Next::Stuck);
    assert!(questions < 70, "{questions}");
}

#[test]
fn nothing_is_asked_of_no_time_and_of_no_kind() {
    for (time, of) in [(w(5, 5), None), (w(0, 0), None), (w(0, 9), Some(&[][..]))] {
        assert_eq!(
            *Reading::new(time, of.and_then(kinds), 5, 9).next(),
            Next::Done
        );
    }
    let mut r = Relay::of(vec![(0, 1, 1), (3, 1, 2)], 500);
    let got = read(&mut r, w(0, 4), None);
    assert_eq!(
        (got.came.len(), got.named.len()),
        (2, 0),
        "the first second of all"
    );
}

/// `sorts`: 0 breaks off now and then, 1 has an event that it cannot give, 2 adds foreign events, 3 is good, 4 gives the
/// oldest events first, 5 refuses an old first second, 6 an old last one, 7 has answers that are empty and false.
fn relays(sorts: Range<u8>) -> impl Strategy<Value = (Relay, Window, Option<Vec<u16>>)> {
    let bulk = prop::collection::vec((0..3_000_u64, 0..4_u16, 0..40_u32), 0..60);
    let of = prop::option::of(Just(vec![0, 1, 2, 3]));
    let cut = prop_oneof![Just(30), 30..90_usize, Just(500), Just(2_000)];
    let scale = prop_oneof![Just(1_u64), Just(60), Just(9_000)];
    let odd = (1..9_usize, sorts, any::<prop::sample::Index>());
    (bulk, of, cut, scale, odd, 0..2_500_u64, 1..3_000_u64).prop_map(
        |(bulk, of, cut, scale, (every, sort, place), from, length)| {
            let mut n = 0;
            let mut events = Vec::new();
            for (at, kind, copies) in bulk {
                events.extend(second(TOP - 9 - at * scale, kind, n, copies));
                n += copies;
            }
            let mut r = Relay::of(events, cut);
            let at =
                |place: prop::sample::Index| u64::try_from(place.index(3_000)).unwrap() * scale;
            match sort {
                0 => r.breaks = every + 1,
                1 if n > 0 => r.corrupt = Some(place.index(r.events.len())),
                2 => r.foreign = true,
                4 => r.rises = true,
                5 => r.refuses.0 = TOP - at(place),
                6 => r.refuses.1 = TOP - at(place),
                7 => r.empties = every + 1,
                _ => {}
            }
            let t_to = TOP - from * scale;
            (r, w(t_to.saturating_sub(length * scale), t_to), of)
        },
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(5_000))]

    /// Whatever the limit of the relay and wherever it breaks: what is read has every event that the relay shows, and
    /// what is not read is named or left.
    #[test]
    fn no_time_is_read_that_lacks_an_event((mut r, time, of) in relays(0..7)) {
        let got = read(&mut r, time, of.as_deref());
        prop_assert_eq!(lacks(&r, &got, of.as_deref()), vec![]);
    }

    /// Any answer at all: the reading ends, and what it settles goes on without a hole.
    #[test]
    fn every_relay_comes_to_an_end((mut r, time, of) in relays(0..8)) {
        let got = read(&mut r, time, of.as_deref());
        prop_assert!(got.questions < 20_000);
    }
}

#[test]
fn a_question_below_a_second_asks_a_few_more_than_it_has() {
    let mut reading = Reading::new(w(0, TOP), None, EVENTS, TOP);
    for n in 0..7 {
        reading.event(id(n), TOP - 1, Some(Kind(1)));
    }
    assert_eq!(reading.answered(), None);
    let Next::Ask(q) = reading.next() else {
        panic!("a question")
    };
    assert_eq!((q.since, q.until, q.limit), (None, TOP - 1, 7 + MORE));
}
