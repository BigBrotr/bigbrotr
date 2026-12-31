#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range as Of;

use bigbrotr_store::counted::{Asked, Counted, Counts};

use super::{Next, Now, Piece, Range, Taken, Work, all_again, next, same_by};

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

/// An event of the record: the day on which it came first and its month.
type Event = (u16, u32);
const MONTHS: Of<u32> = 1..5;

/// A record, the removals from it and what counts, as plain lists. A row is an event and how it was counted: by the relays
/// that a map gives, and by a rule.
#[derive(Default)]
struct World {
    now: (u16, u32, u64),
    /// The relay maps that changed a number.
    moved: BTreeSet<u32>,
    events: Vec<Event>,
    gone: BTreeSet<u32>,
    /// By the number of the statement.
    rows: BTreeMap<u64, Vec<(usize, (usize, u64))>>,
    copies: BTreeMap<u32, Vec<(usize, (usize, u64))>>,
    counts: Counts,
    writes: u32,
    /// The number of the last statement before the newest request.
    asked_after: u64,
    /// The events that a reader has seen, and that no request took away.
    seen: BTreeSet<usize>,
}

/// What `Counts::read` gives, with the times at which something of it was written and the removals.
#[derive(Clone, PartialEq, Eq)]
struct Look {
    counts: Counts,
    writes: u32,
    gone: BTreeSet<u32>,
}

/// A piece on its way: each step is one read or one write of `Counter::piece`, so anything can come between two of them.
struct Hand {
    from: Look,
    work: Work,
    step: u8,
}

impl World {
    fn new() -> World {
        World {
            now: (10, 1, 1),
            ..World::default()
        }
    }

    fn by(&self, map: u32) -> usize {
        self.moved.range(..=map).count()
    }

    fn rows_of(&self, counted: Option<&Counted>) -> Vec<(usize, (usize, u64))> {
        let fills = counted.iter().flat_map(|counted| &counted.fills);
        fills.flat_map(|fill| self.rows[fill].clone()).collect()
    }

    fn look(&self) -> Look {
        let here = |counted: &Option<Counted>| self.rows_of(counted.as_ref()).len() as u64;
        let (stand, come) = (here(&self.counts.stands), here(&self.counts.coming));
        Look {
            counts: self.counts.clone().whole(stand, come),
            writes: self.writes,
            gone: self.gone.clone(),
        }
    }

    /// `None`: nothing is left to do.
    fn begins(&self) -> Option<Hand> {
        let from = self.look();
        let counts = &from.counts;
        let (closed, map, rule) = self.now;
        let now = Now {
            closed,
            map,
            rule,
            months: MONTHS.collect(),
        };
        let work = match next(counts, &now) {
            Next::Nothing => return None,
            Next::Work(work) => work,
            Next::Map(stands) if self.by(stands.map) != self.by(map) => all_again(counts, &now),
            Next::Map(stands) => same_by(map, stands),
        };
        Some(Hand {
            from,
            work,
            step: 0,
        })
    }

    /// The rows that count.
    fn stands(&self) -> Vec<(usize, (usize, u64))> {
        self.rows_of(self.counts.stands.as_ref())
    }

    fn writes(&mut self, work: &mut Work, rows: Vec<(usize, (usize, u64))>) {
        let fill = self.rows.keys().next_back().map_or(1, |last| last + 1);
        work.to.rows += rows.len() as u64;
        work.to.fills.push(fill);
        self.rows.insert(fill, rows);
    }

    /// The next step of `hand`; what it did, once the piece has ended.
    fn step(&mut self, hand: &mut Hand) -> Option<Piece> {
        let (first, last) = hand.work.days;
        let days = first..=last;
        let is_of = |month: u32| hand.work.month.is_none_or(|of| of == month);
        hand.step += 1;
        match hand.step {
            1 => {
                let how = (self.by(hand.work.to.map), hand.work.to.rule);
                let read = self.events.iter().enumerate();
                let read = read.filter(|(_, (day, month))| {
                    days.contains(day) && is_of(*month) && !self.gone.contains(month)
                });
                let rows = read.map(|(event, _)| (event, how)).collect();
                self.writes(&mut hand.work, rows);
            }
            2 => {
                let copy = hand.work.month.and_then(|month| self.copies.get(&month));
                let mut rows = match hand.work.taken {
                    Some(Taken::Rows) => self.stands(),
                    Some(Taken::Copies) if !days.is_empty() => copy.cloned().unwrap_or_default(),
                    _ => Vec::new(),
                };
                if hand.work.taken == Some(Taken::Rows) {
                    rows.retain(|(event, _)| {
                        let (day, month) = self.events[*event];
                        days.contains(&day) && is_of(month) && self.gone.contains(&month)
                    });
                }
                self.writes(&mut hand.work, rows);
            }
            3 if self.look() != hand.from => return Some(Piece::Again),
            3 => {}
            _ => {
                let piece = hand.work.piece;
                if self.look() != hand.from {
                    // What another piece named since the look is lost, and counted again from what is there then.
                    self.seen.clear();
                }
                let mut counts = hand.from.counts.clone();
                hand.work.clone().done(&mut counts);
                (self.counts.stands, self.counts.coming) = (counts.stands, counts.coming);
                self.writes += 1;
                self.is_right();
                return Some(piece);
            }
        }
        None
    }

    /// Each event of a closed day counts once, by the map and the rule that stand; one that a removal took counts on; and
    /// the numbers that answer a request are of after it, without the months that it takes away.
    fn is_right(&mut self) {
        let Some(stands) = self.look().counts.stands else {
            return;
        };
        let rows = self.stands();
        let mut found = BTreeSet::new();
        for (event, how) in &rows {
            let (_, month) = self.events[*event];
            assert!(found.insert(*event), "{event} counts twice");
            let is_here = !self.gone.contains(&month);
            assert!(!is_here || *how == (self.by(stands.map), stands.rule));
        }
        for (event, (day, month)) in self.events.iter().enumerate() {
            let has_to = *day <= stands.day && !self.gone.contains(month);
            assert!(!has_to || found.contains(&event), "{event} is missing");
        }
        if stands.asked == self.counts.asked.number {
            assert!(stands.fills.iter().all(|fill| *fill > self.asked_after));
            let drops = &self.counts.asked.drops;
            assert!(
                !found
                    .iter()
                    .any(|event| drops.contains(&self.events[*event].1))
            );
            self.seen
                .retain(|event| !drops.contains(&self.events[*event].1));
        }
        assert!(self.seen.is_subset(&found), "a removal took a number");
        self.seen = found;
    }

    fn closes_a_day(&mut self, months: &[u32]) {
        self.now.0 += 1;
        let day = self.now.0;
        self.events.extend(months.iter().map(|month| (day, *month)));
    }

    /// `rebuild`, with `--drop-removed` where there is a month to drop; a kill can end it before it forgets the copies.
    fn asks(&mut self, drops: &[u32], is_killed: bool) {
        let asked = &mut self.counts.asked;
        asked.number += 1;
        asked.drops.extend(drops);
        self.asked_after = self.rows.keys().next_back().copied().unwrap_or(0);
        self.writes += 1;
        if !is_killed {
            self.copies.retain(|month, _| !drops.contains(month));
        }
    }

    fn removes(&mut self, month: u32) {
        let mut copy = self.stands();
        copy.retain(|(event, _)| self.events[*event].1 == month);
        if self.gone.insert(month) {
            self.copies.insert(month, copy);
        }
    }

    /// The disk loses a row that counts or comes. Of the removed months a reader finds again what the copies have.
    fn loses(&mut self, nth: u32) {
        let named = [&self.counts.stands, &self.counts.coming];
        let mut named = named
            .into_iter()
            .flatten()
            .flat_map(|named| named.fills.clone());
        let fill = named.nth(nth.try_into().unwrap());
        if let Some(rows) = fill.and_then(|fill| self.rows.get_mut(&fill)) {
            rows.pop();
        }
        if self.look().counts.stands.is_none() {
            let copies = self.copies.iter();
            let copies = copies.filter(|(month, _)| !self.counts.asked.drops.contains(month));
            let copied = copies.flat_map(|(_, copy)| copy.iter().map(|(event, _)| *event));
            let copied: BTreeSet<usize> = copied.collect();
            self.seen.retain(|event| copied.contains(event));
        }
    }

    fn ends(&mut self) -> Vec<Piece> {
        let mut did = Vec::new();
        while let Some(mut hand) = self.begins() {
            did.push(loop {
                if let Some(piece) = self.step(&mut hand) {
                    break piece;
                }
            });
            assert!(did.len() < 12, "it does not end: {did:?}");
        }
        did
    }
}

/// Numbers that look random, the same ones for the same seed.
struct Dice(u64);

impl Dice {
    fn below(&mut self, end: u32) -> u32 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut n = self.0;
        n = (n ^ (n >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        n = (n ^ (n >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        u32::try_from((n ^ (n >> 31)) % u64::from(end)).unwrap()
    }
}

// Property: an event counts once, whatever comes between two steps of a count: another one that counts at the same time, a
// kill, a removal, a day that closes, another relay map, another rule, a request, a lost row. Once nothing more comes, the
// count ends. Source of truth: the lists of the events and of what a reader saw.
#[test]
fn an_event_counts_once_whatever_comes_between() {
    for seed in 0..4_000 {
        let (mut world, mut dice) = (World::new(), Dice(seed));
        let mut hands: [Option<Hand>; 2] = [None, None];
        for _ in 0..400 {
            let who = usize::from(dice.below(3) == 0);
            let month = dice.below(MONTHS.len().try_into().unwrap()) + MONTHS.start;
            match dice.below(100) {
                0..3 => {
                    let months: Vec<u32> = (0..dice.below(4)).map(|_| dice.below(4) + 1).collect();
                    world.closes_a_day(&months);
                }
                3 => world.removes(month),
                4 => {
                    world.now.1 += 1;
                    if dice.below(2) == 0 {
                        world.moved.insert(world.now.1);
                    }
                }
                5 => {
                    let is_drop = world.gone.contains(&month) && dice.below(2) == 0;
                    let drops: &[u32] = if is_drop { &[month] } else { &[] };
                    world.asks(drops, dice.below(2) == 0);
                }
                6 => hands[who] = None,
                7 if dice.below(4) == 0 => world.now.2 += 1,
                8 => world.loses(dice.below(16)),
                _ => match &mut hands[who] {
                    None => hands[who] = world.begins(),
                    Some(hand) => {
                        if world.step(hand).is_some() {
                            hands[who] = None;
                        }
                    }
                },
            }
        }
        world.ends();
        let stands = world.counts.stands.clone().unwrap();
        assert_eq!((stands.day, stands.map, stands.rule), world.now, "{seed}");
        assert_eq!(stands.asked, world.counts.asked.number, "{seed}");
    }
}

// The fault of 31 December: a piece that had looked said what counts just after a request, so the request was gone, and the
// copies of the month that it drops were forgotten before the count.
#[test]
fn a_request_in_the_last_moment_of_a_piece_is_done() {
    let mut world = World::new();
    world.closes_a_day(&[1, 2]);
    let months = MONTHS.map(Piece::Month);
    let all: Vec<Piece> = months.chain([Piece::All]).collect();
    assert_eq!(world.ends(), all);
    world.removes(1);
    world.closes_a_day(&[2]);
    let mut hand = world.begins().unwrap();
    while hand.step < 3 {
        assert_eq!(world.step(&mut hand), None);
    }
    world.asks(&[1], false);
    assert_eq!(world.step(&mut hand), Some(Piece::Days));
    assert_eq!(world.stands().len(), 3);
    assert_eq!(world.ends(), all);
    let months: Vec<u32> = (world
        .stands()
        .iter()
        .map(|(event, _)| world.events[*event].1))
    .collect();
    assert_eq!(months, [2, 2]);
    let asked = Asked {
        number: 1,
        drops: [1].into(),
    };
    assert_eq!(world.counts.asked, asked);
}
