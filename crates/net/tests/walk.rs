//! Properties of the paged REQ walk (docs/spec/collect.md#req-walk, docs/spec/code.md#unit): over a window a walk
//! returns every event of the relay or names its second in a `saturated` gap, and it never loops.
//! Source of truth: generated relay content served by `FakeRelay` with the NIP-01 rules. The actor runs the walk over
//! real sockets against the replay server (docs/spec/collect.md#req-walk, rules 5 to 8); there the sources of truth
//! are the replay corpus, the tap that logs the wire (`common::tap`), and the same walk driven by `FakeRelay`.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bigbrotr_core::doc::Limitation;
use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::policy::{KindPolicy, LiveLists};
use bigbrotr_core::refusal::{Closed, Pause};
use bigbrotr_core::session::Status;
use bigbrotr_core::time::Partition;
use bigbrotr_core::{Class, EventId, Kind, Level, Method, SessionId, Window};
use bigbrotr_net::actor::{HistoryAsks, IdOutcome, Limits, LocalSet, Report};
use bigbrotr_net::addr::Part;
use bigbrotr_net::proof::{FEW, Seen};
use bigbrotr_net::walk::{
    Broke, CHECK_EVERY, CheckResult, EVENT_BYTES_START, Fate, Filter, Gap, Outcome, PAGE_MAX,
    PAGE_START, Step, Walk,
};
use bigbrotr_replay::Hostile;
use bigbrotr_replay::fixtures::{self, SYNTHETIC_BASE, SYNTHETIC_KINDS};
use common::actor::{
    Counter, POOL_BYTES, Run, hold_clock, limits, most_in_a_minute, replay, roomy, spawn, spawn_at,
    spawn_in, spawn_kept, spawn_with, turn,
};
use common::tap::{Frame, Play, Tap, Up, lower_limit};
use common::{
    DAY, Ev, FakeRelay, KNOWN, Stop, asked, config, drive, kinds, page, rejects, relay_content,
    times, window,
};
use proptest::collection;
use proptest::prelude::*;

/// An id whose order among the events of one second is `n`.
fn nth(n: u64) -> EventId {
    let mut id = [0u8; 32];
    id[..8].copy_from_slice(&n.to_be_bytes());
    EventId(id)
}

fn ev(n: u64, created_at: u64, kind: u16) -> Ev {
    Ev {
        id: nth(n),
        created_at,
        kind: Kind(kind),
    }
}

fn request(walk: &Walk) -> Filter {
    match walk.next() {
        Step::Request(f) => f,
        other => panic!("not a request: {other:?}"),
    }
}

fn page_of(events: &[Ev]) -> Vec<(EventId, u64, Kind)> {
    events
        .iter()
        .map(|e| (e.id, e.created_at, e.kind))
        .collect()
}

/// The most answers that one break by chance costs over a month (docs/spec/collect.md#broken-answer).
const CHANCE: u32 = 40;

/// Where a relay breaks off an answer: it sends what comes before, no `EOSE`, and closes.
#[derive(Clone, Copy, Debug)]
enum Breaks {
    /// After so many events.
    Events(usize),
    /// Before the event with which the answer is larger than so many bytes (`size`).
    Bytes(u64),
    /// At one event in so many, wherever it comes.
    At(u64),
    /// At a question of more than so many seconds, before it sends anything: every second question, as nothing but a break
    /// shows such a limit.
    Broad(u64),
    /// At a question for more than so many events, before it sends anything: its limit, and from so many walks on another one.
    Limit(usize, u32, usize),
    /// One answer in three, anywhere.
    Chance,
}

fn breaks() -> impl Strategy<Value = Breaks> {
    prop_oneof![
        (0..=600_usize).prop_map(Breaks::Events),
        (0..=600_u64).prop_map(|n| Breaks::Bytes(n * 5_000)),
        (2..=600_u64).prop_map(Breaks::At),
        (600..=DAY).prop_map(Breaks::Broad),
        // Under 500 no page is one that such a relay takes (docs/spec/collect.md#broken-answer).
        (PAGE_START..=PAGE_MAX, 0..200_u32, PAGE_START..=PAGE_MAX)
            .prop_map(|(before, at, then)| Breaks::Limit(before, at, then)),
        Just(Breaks::Chance),
    ]
}

/// SplitMix64.
fn mixed(n: u64) -> u64 {
    let z = (n ^ (n >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// A number of the event, the same each time.
fn of_event(id: &EventId) -> u64 {
    mixed(
        id.0.iter()
            .fold(0, |n, b| n.wrapping_mul(257).wrapping_add(u64::from(*b))),
    )
}

impl Breaks {
    /// How many events of `answer` to `f`, a question of the walk `walks`, come when it breaks off; `None`: it comes whole.
    fn after(self, f: &Filter, answer: &[Got], walks: u32, draw: &mut u64) -> Option<usize> {
        match self {
            Self::Events(n) => Some(n).filter(|n| answer.len() > *n),
            Self::Bytes(most) => {
                let mut sent = 0;
                answer.iter().position(|e| {
                    // From 300 B to 60 KB.
                    sent += 300 + of_event(&e.0) % 60_000;
                    sent > most
                })
            }
            Self::At(one_in) => answer
                .iter()
                .position(|e| of_event(&e.0).is_multiple_of(one_in)),
            Self::Broad(most) => (f.until - f.since + 1 > most).then_some(0),
            Self::Limit(before, at, then) => {
                let most = if walks < at { before } else { then };
                (f.limit > most).then_some(0)
            }
            Self::Chance => {
                *draw = draw.wrapping_add(0x9e37_79b9_7f4a_7c15);
                let n = mixed(*draw);
                let at = usize::try_from(n / 3).unwrap() % (answer.len() + 1);
                n.is_multiple_of(3).then_some(at)
            }
        }
    }
}

/// An event of an answer, as a walk reads it.
type Got = (EventId, u64, Kind);

/// Walks of one window that each go on from where the one before stopped, as an actor gives them.
struct Walks {
    relay: FakeRelay,
    left: Window,
    broke: Option<Broke>,
    page: usize,
    /// A cut that a walk found, or one before this window.
    kept: Option<usize>,
    /// The events that a walk called new, and the seconds that one named.
    ids: HashSet<EventId>,
    named: BTreeSet<u64>,
    /// The time that an answer with its `EOSE` showed: down to its oldest event when it can be cut, else all that it was asked.
    shown: Vec<(u64, u64)>,
    /// The breaks in a row of each second that was asked alone, up to now and at most.
    alone: HashMap<u64, (u32, u32)>,
    walks: u32,
    answers: u32,
    broken: u32,
}

impl Walks {
    fn new(relay: FakeRelay, w: Window, kept: Option<usize>) -> Self {
        Self {
            relay,
            left: w,
            broke: None,
            page: PAGE_START,
            kept,
            ids: HashSet::new(),
            named: BTreeSet::new(),
            shown: Vec::new(),
            alone: HashMap::new(),
            walks: 0,
            answers: 0,
            broken: 0,
        }
    }

    /// The next walk; `breaks`: how many events of the answer come when the relay breaks it off.
    fn walk(&mut self, mut breaks: impl FnMut(&Filter, &[Got]) -> Option<usize>) -> Outcome {
        let mut walk = Walk::new(self.left, None, self.kept.unwrap_or(self.page));
        if self.kept.is_none() {
            walk = walk.up_to(PAGE_MAX);
        }
        walk = walk.knows(KNOWN).after(self.broke);
        let end = loop {
            match walk.next() {
                Step::Request(f) => {
                    let answer = self.relay.answer(&f);
                    let came = breaks(&f, &answer);
                    self.answers += 1;
                    if f.since == f.until {
                        let (now, most) = self.alone.entry(f.until).or_default();
                        *now = came.map_or(0, |_| *now + 1);
                        *most = (*most).max(*now);
                    }
                    let got = &answer[..came.unwrap_or(answer.len())];
                    let fates = walk.on_page(got, came.is_none());
                    let new = got.iter().zip(fates).filter(|(_, fate)| *fate == Fate::New);
                    self.ids.extend(new.map(|(e, _)| e.0));
                    if came.is_some() {
                        walk.on_break();
                        self.broken += 1;
                    } else {
                        let can_be_cut = got.len() >= f.limit.min(self.relay.cut);
                        let oldest = got.last().filter(|_| can_be_cut).map(|e| e.1);
                        self.shown.push((oldest.unwrap_or(f.since), f.until));
                    }
                }
                Step::Check { .. } => walk.on_check(CheckResult::Passed),
                Step::Done(end) => break end,
            }
        };
        self.walks += 1;
        self.named.extend(end.saturated.iter().map(|g| g.second));
        self.left.t_to = end.window.t_from;
        self.broke = end.broke;
        if self.kept.is_none() {
            (self.page, self.kept) = (end.page, end.cut);
        }
        end
    }

    /// The first second of `w` that the walks claim, with no answer that shows it and no name of it as a gap.
    fn unseen(&mut self, w: Window) -> Option<u64> {
        self.shown
            .extend(self.named.iter().map(|second| (*second, *second)));
        self.shown.sort_unstable();
        let mut at = w.t_from;
        for (from, until) in &self.shown {
            if *from > at {
                break;
            }
            at = at.max(until + 1);
        }
        Some(at).filter(|at| *at < w.t_to)
    }
}

proptest! {
    #![proptest_config(config("proptest-regressions/walk.txt"))]

    /// Also with a page that grows, up to `grow` times the first one, at a relay that cuts it somewhere on the way, at 20 or
    /// more (docs/spec/collect.md#proof), and with a first page of at most `first` events (`Walk::starts_at`): it makes no gap,
    /// and the next walk asks no less for it.
    #[test]
    fn boundary_second_not_lost(
        events in relay_content(),
        page in page(),
        (grow, more) in (1usize..9, 0usize..12),
        first in 0usize..40,
        w in window(),
        kinds in kinds(),
    ) {
        let kinds = kinds.as_deref();
        let relay = FakeRelay::new(&events, (page + more).max(20));
        let walk = Walk::new(w, kinds.map(<[Kind]>::to_vec), page).up_to(page * grow);
        let run = drive(
            walk.starts_at(first),
            &relay,
            kinds,
            &events,
            None,
        );
        let gaps: Vec<u64> = run.outcome.saturated.iter().map(|g| g.second).collect();
        for e in events.iter().filter(|e| asked(e, w, kinds)) {
            prop_assert!(
                run.ids.contains(&e.id) || gaps.contains(&e.created_at),
                "lost {:?}", e
            );
        }
        for s in &gaps {
            let n = events
                .iter()
                .filter(|e| e.created_at == *s && asked(e, w, kinds))
                .count();
            prop_assert!(n >= page.min(20), "the gap {} holds {} events, page {}", s, n, page);
        }
        // Every known id that the walk did not return is in a gap, so every check passes and the walk covers all.
        let status = if gaps.is_empty() {
            Status::Ok
        } else {
            Status::Saturated
        };
        prop_assert_eq!((run.outcome.status, run.outcome.window), (status, w));
        prop_assert!(run.outcome.cut.is_some() || run.outcome.page >= page);
    }

    /// Rule 7: walks that the credit stops after one whole page each, each from where the one before stopped, end: each covers
    /// one second at least, and every event of the window came or its second is named. The bound of the walks is two for
    /// each second with events, the time above it and that second, and the last one.
    #[test]
    fn one_page_a_walk_gets_on(events in relay_content(), page in 2..=500usize, w in window()) {
        let seconds: BTreeSet<u64> = events.iter().map(|e| e.created_at).collect();
        let relay = FakeRelay::new(&events, page);
        let (mut left, mut seen) = (w, KNOWN);
        let (mut ids, mut gaps, mut walks) = (HashSet::new(), HashSet::new(), 0);
        while !left.is_empty() {
            let mut walk = Walk::new(left, None, page).knows(seen);
            let mut went = false;
            let end = loop {
                match walk.next() {
                    Step::Request(_) if went => walk.on_no_credit(),
                    Step::Request(f) => {
                        let page = relay.answer(&f);
                        ids.extend(page.iter().map(|e| e.0));
                        walk.on_page(&page, true);
                        went = true;
                    }
                    Step::Check { .. } => walk.on_check(CheckResult::Passed),
                    Step::Done(end) => break end,
                }
            };
            prop_assert!(!end.window.is_empty(), "nothing covered at {:?}", left);
            gaps.extend(end.saturated.iter().map(|g| g.second));
            left.t_to = end.window.t_from;
            seen = end.seen;
            walks += 1;
            prop_assert!(walks <= 2 * seconds.len() + 1);
        }
        for e in events.iter().filter(|e| asked(e, w, None)) {
            prop_assert!(ids.contains(&e.id) || gaps.contains(&e.created_at), "lost {:?}", e);
        }
    }

    /// Whatever the relay cuts its answers at (unknown to the first walk), and wherever the credit stops each walk, after some
    /// whole pages or in the middle of one, what the walks cover is read or named: every event of a covered second came, or
    /// its second is a gap. A restart of collect forgets, at random, what the relay was seen to do. A walk that nothing stops
    /// covers all of its window, also when its first second has events (`at_event`).
    #[test]
    fn stopped_walks_claim_what_they_read(
        events in relay_content(),
        cut in 20..=600usize,
        (w, at_event) in (window(), any::<bool>()),
        stops in collection::vec((0..5usize, proptest::option::of(0..600usize), any::<bool>()), 40),
    ) {
        let relay = FakeRelay::new(&events, cut);
        let first = events.iter().filter(|e| asked(e, w, None)).map(|e| e.created_at).min();
        let w = Window { t_from: first.filter(|_| at_event).unwrap_or(w.t_from), ..w };
        let (mut left, mut ids, mut gaps) = (w, HashSet::new(), HashSet::new());
        let (mut page, mut kept, mut came, mut seen) = (PAGE_START, None, None, KNOWN);
        for (pages, half, restarts) in stops {
            let mut walk = Walk::new(left, None, kept.unwrap_or(page));
            if kept.is_none() {
                walk = walk.up_to(PAGE_MAX);
            }
            walk = walk.starts_at(came.unwrap_or(usize::MAX)).knows(seen);
            let (mut whole, mut stopped) = (0, false);
            let end = loop {
                match walk.next() {
                    Step::Request(f) if whole >= pages => {
                        stopped = true;
                        if let Some(half) = half {
                            let got = relay.answer(&f);
                            let got = &got[..half.min(got.len().saturating_sub(1))];
                            walk.on_page(got, false);
                            came = Some(got.len());
                        }
                        walk.on_no_credit();
                    }
                    Step::Request(f) => {
                        let got = relay.answer(&f);
                        ids.extend(got.iter().map(|e| e.0));
                        came = came.filter(|_| got.is_empty());
                        walk.on_page(&got, true);
                        whole += 1;
                    }
                    Step::Check { .. } => walk.on_check(CheckResult::Passed),
                    Step::Done(end) => break end,
                }
            };
            prop_assert!(stopped || end.window == left, "{:?} covers {:?}", left, end);
            gaps.extend(end.saturated.iter().map(|g| g.second));
            for e in events.iter().filter(|e| end.window.contains(e.created_at)) {
                prop_assert!(
                    ids.contains(&e.id) || gaps.contains(&e.created_at),
                    "{:?} covers {:?}, which did not come", end.window, e
                );
            }
            if kept.is_none() {
                (page, kept) = (end.page, end.cut);
            }
            left.t_to = end.window.t_from;
            seen = if restarts { KNOWN } else { end.seen };
            if left.is_empty() {
                break;
            }
        }
    }

    /// Rule 8, at a relay that breaks its answers off (`Breaks`), and at first is not there at all, for `gone` walks, with a cut
    /// that a walk of before kept, above or below what it takes now: the walks come to the end of the window. A restart
    /// forgets at random what the walk before knew. Every event came or its second is named, and an answer showed every other
    /// second. While the relay is gone nothing is claimed and nothing is named. A second is named only when its own answer
    /// broke off twice in a row and another second came, or when it holds so many events that its answer can be a cut: so by
    /// chance too, one break costs no second. At a relay that breaks off by a rule a walk that covers nothing halves the time
    /// that is asked, or asks a second again, or its witness, each time twice as far away: so there is no longer row of them
    /// than the halves of the window and three for each of a few witnesses. Source of truth: the generated content.
    #[test]
    fn a_relay_that_breaks_off_is_read_to_the_end(
        events in relay_content(),
        breaks in breaks(),
        (w, gone) in (window(), prop_oneof![Just(0_u32), 0..40_u32]),
        kept in proptest::option::of(FEW..=PAGE_MAX),
        seed in any::<u64>(),
    ) {
        let mut all = Walks::new(FakeRelay::new(&events, PAGE_MAX), w, kept);
        let halves = u64::BITS - (w.t_to - w.t_from).leading_zeros() + 1;
        let (mut draw, mut of_nothing) = (seed, 0);
        while !all.left.is_empty() {
            let walks = all.walks;
            let end = all.walk(|f, answer| match walks < gone {
                true => Some(0),
                false => breaks.after(f, answer, walks, &mut draw),
            });
            prop_assert!(walks >= gone || end.window.is_empty() && end.saturated.is_empty());
            of_nothing = match end.window.is_empty() {
                true => of_nothing + 1,
                false => 0,
            };
            let by_chance = matches!(breaks, Breaks::Chance);
            prop_assert!(by_chance || of_nothing <= gone + halves + 12, "{:?} at {:?}", breaks, all.left);
            // One walk in twenty, each time by chance: restarts at fixed places could all come before the last of the walks that a
            // second needs.
            if mixed(seed ^ u64::from(walks)).is_multiple_of(20) {
                (all.broke, all.page, all.kept, of_nothing) = (None, PAGE_START, kept, 0);
            }
            prop_assert!(walks < 50_000, "no end above {}", all.left.t_to);
        }
        for e in events.iter().filter(|e| asked(e, w, None)) {
            prop_assert!(all.ids.contains(&e.id) || all.named.contains(&e.created_at), "lost {:?}", e);
        }
        prop_assert_eq!(all.unseen(w), None, "claimed, and no answer showed it");
        for second in all.named {
            let held = events.iter().filter(|e| e.created_at == second).count();
            let broken = all.alone.get(&second).map_or(0, |(_, most)| *most);
            prop_assert!(broken >= 2 || held >= FEW, "{} is named: {} {}", second, broken, held);
        }
    }

    /// Rule 12: the walks of a range of five months, each from where the one before ended, down to its bottom. A walk
    /// asks in the end the newest months of its range, whole months but at the bottom, returns every event of them or
    /// names its second in a gap, and covers exactly them, so the range of the next one leaves no event out. The answer
    /// is whole exactly when the events of the range are fewer than a page; then the walk asks the range as it is. A
    /// walk that is no range asks all of its window. The events lie near the borders of the months, on both sides.
    #[test]
    fn range_ends_at_the_month_it_reached(
        events in relay_content(),
        page in page(),
        from in 0_u64..40 * 86_400,
    ) {
        let start = |n: u64| Partition::new(202_001 + u32::try_from(n).unwrap()).unwrap().start();
        let events: Vec<Ev> = events
            .iter()
            .map(|e| {
                let (n, second) = (e.created_at % 5, e.created_at % 86_400 / 5);
                let at = if second.is_multiple_of(2) { start(n) + second } else { start(n + 1) - second };
                Ev { created_at: at, ..*e }
            })
            .collect();
        let relay = FakeRelay::new(&events, page);
        let whole = Window { t_from: start(0) + from, t_to: start(5) };
        let (mut left, mut ids) = (whole, HashSet::new());
        let mut gaps = HashSet::new();
        while !left.is_empty() {
            let run = drive(Walk::new(left, None, page).by_month(), &relay, None, &events, None);
            let asked_window = run.outcome.asked;
            prop_assert_eq!((run.outcome.window, asked_window.t_to), (asked_window, left.t_to));
            let bottom = asked_window.t_from;
            prop_assert!(bottom == left.t_from || (0..5).any(|n| bottom == start(n)), "{}", bottom);
            let held = events.iter().filter(|e| asked(e, left, None)).count();
            prop_assert_eq!(run.outcome.whole, held < page);
            prop_assert!(!run.outcome.whole || asked_window == left);
            ids.extend(run.ids);
            gaps.extend(run.outcome.saturated.iter().map(|g| g.second));
            left.t_to = bottom;
        }
        for e in events.iter().filter(|e| asked(e, whole, None)) {
            prop_assert!(ids.contains(&e.id) || gaps.contains(&e.created_at), "lost {:?}", e);
        }
        let of_window = drive(Walk::new(whole, None, page), &relay, None, &events, None);
        prop_assert_eq!(of_window.outcome.asked, whole);
    }

    /// A relay that cuts its answers at 20 to 60 events, which the walk does not know: also in a window of few seconds,
    /// where no page below the cut one shows it, every event is read or its second is named. Source of truth: the
    /// generated content.
    #[test]
    fn unknown_cut_loses_nothing_in_silence(
        seconds in proptest::collection::vec(0_u64..90, 1..5),
        cut in 20_usize..60,
        (kinds, below) in (1_u16..5, any::<bool>()),
    ) {
        let ids = (0_u64..).map(|n| n.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let events: Vec<Ev> = (100_u64..)
            .zip(&seconds)
            .flat_map(|(at, n)| std::iter::repeat_n(at, usize::try_from(*n).unwrap()))
            .zip(ids)
            .map(|(at, n)| ev(n, at, u16::try_from(n % u64::from(kinds)).unwrap()))
            .collect();
        let w = Window { t_from: if below { 0 } else { 100 }, t_to: 1_000 };
        let relay = FakeRelay::new(&events, cut);
        let run = drive(Walk::new(w, None, PAGE_START).up_to(5_000), &relay, None, &events, None);
        for e in &events {
            let named = run.outcome.saturated.iter().any(|g| g.second == e.created_at);
            prop_assert!(run.ids.contains(&e.id) || named, "lost {:?}: {:?}", e, run.outcome);
        }
    }

    #[test]
    fn no_infinite_loop(
        events in relay_content(),
        (page, cut) in (page(), page()),
        w in window(),
        kinds in kinds(),
    ) {
        // A relay that cuts below the page it is asked for.
        let relay = FakeRelay::new(&events, cut.min(page));
        // drive panics past MAX_REQUESTS.
        let run = drive(
            Walk::new(w, kinds.clone(), page),
            &relay,
            kinds.as_deref(),
            &events,
            None,
        );
        prop_assert!(
            matches!(
                run.outcome.status,
                Status::Ok | Status::Saturated | Status::Inconsistent
            ),
            "{:?}", run.outcome
        );
    }

    /// The events of a kind at `skip` page as copies do (rules 2 and 3), and the walk never asks their kind. A
    /// walk over every kind that gets some kinds as skipped copies keeps none of them, returns every event of the
    /// other kinds in its window or names its second in a gap of at least a page, and covers the whole window, as in
    /// `boundary_second_not_lost`. With a relay that cuts below its page it still ends. Source of truth: the generated
    /// relay content, with the NIP-01 rules of `FakeRelay`.
    #[test]
    fn skipped_kinds_page_as_copies(
        events in relay_content(),
        (page, cut) in (page(), page()),
        w in window(),
        skip in any::<[bool; 6]>(),
    ) {
        let skipped: Vec<Kind> = (0..6u16).filter(|k| skip[usize::from(*k)]).map(Kind).collect();
        let kept: Vec<Ev> = events.iter().copied().filter(|e| !skipped.contains(&e.kind)).collect();
        let relay = FakeRelay::new(&events, page).skip(skipped.clone());
        let run = drive(Walk::new(w, None, page), &relay, None, &kept, None);
        let gaps: Vec<u64> = run.outcome.saturated.iter().map(|g| g.second).collect();
        for e in &events {
            let skip = skipped.contains(&e.kind);
            prop_assert!(!(skip && run.ids.contains(&e.id)), "kept a skipped copy {:?}", e);
            if !skip && asked(e, w, None) {
                prop_assert!(
                    run.ids.contains(&e.id) || gaps.contains(&e.created_at),
                    "lost {:?}", e
                );
            }
        }
        for s in &gaps {
            let n = events.iter().filter(|e| e.created_at == *s && asked(e, w, None)).count();
            prop_assert!(n >= page.min(20), "the gap {} holds {} events, page {}", s, n, page);
        }
        let status = if gaps.is_empty() {
            Status::Ok
        } else {
            Status::Saturated
        };
        prop_assert_eq!((run.outcome.status, run.outcome.window), (status, w));
        let named = |f: &Filter| f.kinds.iter().flatten().any(|k| skipped.contains(k));
        prop_assert!(!run.requests.iter().any(named), "asked a skipped kind");

        let relay = FakeRelay::new(&events, cut.min(page)).skip(skipped);
        let run = drive(Walk::new(w, None, page), &relay, None, &kept, None);
        prop_assert!(
            matches!(
                run.outcome.status,
                Status::Ok | Status::Saturated | Status::Inconsistent
            ),
            "{:?}", run.outcome
        );
    }
}

#[test]
fn saturated_second() {
    // 600 events in second 1,000, 550 of them of kind 1; a page of 500.
    let s = 1_000;
    let mut events: Vec<Ev> = (0..600)
        .map(|n| ev(n, s, if n % 12 == 0 { 7 } else { 1 }))
        .collect();
    events.extend((0..5).map(|n| ev(1_000 + n, 1_500 + n, 1)));
    events.extend((0..10).map(|n| ev(2_000 + n, 500 + n, 3)));
    let relay = FakeRelay::new(&events, 500);
    let w = Window {
        t_from: 0,
        t_to: 2_000,
    };
    let run = drive(Walk::new(w, None, 500), &relay, None, &events, None);

    let first = run
        .requests
        .iter()
        .position(|f| f.since == s && f.until == s)
        .unwrap();
    let full = relay.answer(&run.requests[first - 1]);
    assert_eq!(full.len(), 500);
    assert!(
        full.iter().all(|e| e.1 == s),
        "the page before the split is full inside one second"
    );
    let present: Vec<Kind> = full
        .iter()
        .map(|e| e.2)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let split: Vec<&Filter> = run.requests[first..]
        .iter()
        .take_while(|f| f.since == s && f.until == s)
        .collect();
    assert_eq!(
        split.iter().map(|f| f.kinds.clone()).collect::<Vec<_>>(),
        present.iter().map(|k| Some(vec![*k])).collect::<Vec<_>>()
    );
    assert_eq!(
        run.requests[first + split.len()].until,
        s - 1,
        "the walk goes on below the second"
    );
    assert_eq!(run.outcome.status, Status::Saturated);
    assert_eq!(
        run.outcome.saturated,
        vec![Gap {
            second: s,
            kinds: vec![Kind(1)]
        }]
    );
    assert_eq!(run.outcome.window, w);
    assert!(
        events
            .iter()
            .filter(|e| e.created_at != s || e.kind == Kind(7))
            .all(|e| run.ids.contains(&e.id))
    );

    // With a kinds list the kinds that were on no page are asked together; when no request fills a page, the second
    // is complete and no gap stays. Kind 9 has the last ids of the second, so the full page holds kinds 1 and 7 only.
    let mut events: Vec<Ev> = (0..300).map(|n| ev(n, s, 1)).collect();
    events.extend((300..550).map(|n| ev(n, s, 7)));
    events.extend((550..590).map(|n| ev(n, s, 9)));
    let relay = FakeRelay::new(&events, 500);
    let kinds = [Kind(1), Kind(7), Kind(9)];
    let run = drive(
        Walk::new(w, Some(kinds.to_vec()), 500),
        &relay,
        Some(&kinds),
        &events,
        None,
    );
    let split: Vec<Option<Vec<Kind>>> = run
        .requests
        .iter()
        .filter(|f| f.since == s)
        .map(|f| f.kinds.clone())
        .collect();
    assert_eq!(
        split,
        vec![
            Some(vec![Kind(1)]),
            Some(vec![Kind(7)]),
            Some(vec![Kind(9)])
        ]
    );
    assert_eq!(
        (run.outcome.status, run.outcome.saturated.len()),
        (Status::Ok, 0)
    );
    assert_eq!(run.ids.len(), 590);

    // The same second in a walk over every kind: kind 9 cannot be asked apart, so the second stays a gap.
    let run = drive(Walk::new(w, None, 500), &relay, None, &events, None);
    assert_eq!(run.outcome.status, Status::Saturated);
    assert_eq!(
        run.outcome.saturated,
        vec![Gap {
            second: s,
            kinds: vec![]
        }]
    );
}

/// A second with 20 events or more, and no larger answer before, can be one that the relay cut. Its kinds are asked one by
/// one, and the second is named: a walk over every kind cannot ask the kinds that it has not seen. No request more goes out
/// when the relay gave a larger answer before, or for fewer events. Source of truth: docs/spec/collect.md#req-walk ("The
/// saturated second"); the events by hand.
#[test]
fn last_second_in_doubt() {
    let s = 1_000;
    let of = |n: u64, kinds: u16| -> Vec<Ev> {
        let kind = |n: u64| u16::try_from(n % u64::from(kinds)).unwrap();
        (0..n).map(|n| ev(n, s, kind(n))).collect()
    };
    let w = Window {
        t_from: 0,
        t_to: 2_000,
    };
    let from_s = Window { t_from: s, ..w };
    let gap = |kinds: &[u16]| {
        vec![Gap {
            second: s,
            kinds: kinds.iter().map(|k| Kind(*k)).collect(),
        }]
    };
    let mut after_more = of(30, 1);
    after_more.extend((0..40).map(|n| ev(1_000 + n, 1_500, 1)));
    let cases = [
        ("cut, two kinds", w, of(50, 2), 30, gap(&[]), 5),
        ("cut, one kind", w, of(50, 1), 30, gap(&[0]), 4),
        ("cut at the bottom", from_s, of(50, 2), 30, gap(&[]), 4),
        ("whole, two kinds", w, of(30, 2), 500, gap(&[]), 5),
        ("whole, one kind", w, of(30, 1), 500, gap(&[0]), 4),
        ("a larger answer", w, after_more, 500, Vec::new(), 3),
        ("19 events", w, of(19, 1), 500, Vec::new(), 3),
    ];
    for (name, w, events, cut, gaps, requests) in cases {
        let walk = Walk::new(w, None, PAGE_START).up_to(5_000);
        let run = drive(walk, &FakeRelay::new(&events, cut), None, &events, None);
        assert_eq!(run.outcome.saturated, gaps, "{name}");
        assert_eq!(run.requests.len(), requests, "{name}: {:?}", run.requests);
        assert_eq!((run.outcome.page, run.outcome.cut), (500, None), "{name}");
        if name == "cut, two kinds" {
            assert_eq!(run.ids.len(), 50, "{name}");
        }
    }
}

/// A relay that ignores `kinds` answers each kind of a split with the whole second: that says nothing of the second and
/// is no forged data, so the walk names the second, reads on below it and ends `saturated` with every event, where its
/// first pages hold no event out of the filter. Events of another second in the answer to a split are out of the filter
/// as in any page. Source of truth: docs/spec/collect.md#req-walk, rule 9; the events by hand.
#[test]
fn ignored_kinds_name_the_second() {
    let s = 1_000;
    let w = Window {
        t_from: 0,
        t_to: 2_000,
    };
    let of = |n: u64| (0..n).map(|n| ev(n, s, if n % 2 == 0 { 1 } else { 7 }));
    let below = (0..3).map(|n| ev(1_000 + n, 500 + n, 1));
    let named = vec![Gap {
        second: s,
        kinds: Vec::new(),
    }];
    // In doubt: 30 events of two kinds, nothing below. Then a full second in the middle of the walk.
    let doubt: Vec<Ev> = of(30).collect();
    let full: Vec<Ev> = of(500).chain(below).collect();
    for (events, walk) in [
        (&doubt, Walk::new(w, None, PAGE_START).up_to(5_000)),
        (&full, Walk::new(w, None, 500)),
    ] {
        let relay = FakeRelay::new(events, 500).any_kind();
        let run = drive(walk, &relay, None, events, None);
        let out = &run.outcome;
        assert_eq!((out.status, out.window), (Status::Saturated, w));
        assert_eq!(out.saturated, named);
        assert_eq!(run.ids.len(), events.len());
        let splits = run.requests.iter().filter(|f| f.kinds.is_some()).count();
        assert_eq!(splits, 1, "one answer shows it: {:?}", run.requests);
    }

    let mut walk = Walk::new(w, None, 500);
    walk.on_page(&page_of(&full[..500]), true);
    walk.on_page(&page_of(&full[..500]), true);
    assert_eq!(request(&walk).kinds, Some(vec![Kind(1)]));
    let others: Vec<Ev> = (0..20).map(|n| ev(2_000 + n, 500, 1)).collect();
    walk.on_page(&page_of(&others), true);
    let Step::Done(out) = walk.next() else {
        panic!("{:?}", walk.next())
    };
    assert_eq!(out.status, Status::Violation);
}

/// Relays that cut at 300, 500, 1,000 and 5,000: a walk of 20,000 seconds finds the page of each from the answers alone,
/// with at most two requests above it, and returns every event. The next walk asks that page at once and no more; one
/// that knows no cut goes on from the last page. Source of truth: docs/spec/collect.md#req-walk, rule 4, the pages by
/// hand; the generated content.
#[test]
fn page_grows_to_what_comes() {
    let events: Vec<Ev> = (0..20_000).map(|n| ev(n, n, 1)).collect();
    let w = Window {
        t_from: 0,
        t_to: 20_000,
    };
    let walk = |cut: usize, first: usize, most: usize| {
        let relay = FakeRelay::new(&events, cut);
        let run = drive(
            Walk::new(w, None, first).up_to(most),
            &relay,
            None,
            &events,
            None,
        );
        assert_eq!((run.outcome.status, run.ids.len()), (Status::Ok, 20_000));
        let limits: Vec<usize> = run.requests.iter().map(|f| f.limit).collect();
        (limits, run.outcome.page, run.outcome.cut)
    };
    let cases: [(usize, &[usize], usize, Option<usize>); 4] = [
        (300, &[500, 500, 300], 300, Some(300)),
        (500, &[500, 1_000, 1_000, 500], 500, Some(500)),
        (
            1_000,
            &[500, 1_000, 2_000, 2_000, 1_000],
            1_000,
            Some(1_000),
        ),
        (5_000, &[500, 1_000, 2_000, 4_000, 5_000], 5_000, None),
    ];
    for (cut, first, page, found) in cases {
        let (limits, next, got) = walk(cut, PAGE_START, 5_000);
        assert_eq!(
            (&limits[..first.len()], next, got),
            (first, page, found),
            "{cut}"
        );
        assert!(
            limits[first.len()..].iter().all(|l| *l == page),
            "{cut}: {limits:?}"
        );
        let (limits, next, _) = walk(cut, page, if found.is_some() { page } else { 5_000 });
        assert!(
            limits.iter().all(|l| *l == page),
            "{cut}, the next walk: {limits:?}"
        );
        assert_eq!(next, page, "{cut}");
    }
    // A probe forgets the cut: one request above it finds it again.
    let (limits, page, cut) = walk(1_000, 1_000, 5_000);
    assert_eq!(
        (&limits[..4], page, cut),
        (&[1_000, 2_000, 2_000, 1_000][..], 1_000, Some(1_000))
    );
}

/// A relay that gives no answer to a page above 500: it goes silent, or it refuses the request. The page that came full is
/// the one that the next walk asks, and it asks no more; a relay whose first request gets no answer shows no cut, and the
/// next walk starts at 500 again. Source of truth: docs/spec/collect.md#req-walk, rule 4.
#[test]
fn larger_page_with_no_answer() {
    let events: Vec<Ev> = (0..5_000).map(|n| ev(n, n, 1)).collect();
    let w = Window {
        t_from: 0,
        t_to: 5_000,
    };
    let relay = FakeRelay::new(&events, 5_000);
    let ends = [Stop::Silence, Stop::Closed("invalid: limit too high")];
    for end in ends {
        for (first, at, page, cut) in [
            (500, 1, 500, Some(500)),
            (500, 2, 1_000, Some(1_000)),
            (500, 0, 500, None),
            (4_000, 0, 500, None),
        ] {
            let walk = Walk::new(w, None, first).up_to(5_000);
            let out = drive(walk, &relay, None, &events, Some((at, end))).outcome;
            assert_eq!(
                (out.status, out.page, out.cut),
                (Status::Interrupted, page, cut),
                "{end:?} at the request {at} of a walk from {first}"
            );
        }
    }
    // A refusal says nothing of the page.
    let walk = Walk::new(w, None, 500).up_to(5_000);
    let out = drive(walk, &relay, None, &events, Some((1, Stop::Refused))).outcome;
    assert_eq!(
        (out.status, out.page, out.cut),
        (Status::Refused, 1_000, None)
    );
}

#[test]
fn short_page_is_not_end() {
    // One event a second; the relay cuts at 300, the walk asks 500.
    let events: Vec<Ev> = (0..2_000).map(|n| ev(n, n, 1)).collect();
    let w = Window {
        t_from: 0,
        t_to: 2_000,
    };
    let run = drive(
        Walk::new(w, None, 500),
        &FakeRelay::new(&events, 300),
        None,
        &events,
        None,
    );
    assert_eq!(run.requests[0].limit, 500);
    assert_eq!(
        run.requests[1].until, 1_700,
        "the short first page goes on from its oldest second"
    );
    assert!(
        run.requests[2..].iter().all(|f| f.limit == 300),
        "the page after the cut is the measured one"
    );
    assert_eq!((run.outcome.page, run.outcome.cut), (300, Some(300)));
    assert_eq!((run.outcome.status, run.outcome.window), (Status::Ok, w));
    assert_eq!(run.ids.len(), 2_000);

    // A short page that reaches the bottom of the relay's content shows no cut.
    let run = drive(
        Walk::new(w, None, 500),
        &FakeRelay::new(&events[..10], 300),
        None,
        &events,
        None,
    );
    assert_eq!((run.outcome.status, run.outcome.cut), (Status::Ok, None));

    // A relay that cuts at 300 and a top second of 400 events (350 of kind 1, 50 of kind 2, last in id order): its
    // first page is 300 events of that second, and it gave no larger answer, so the second is asked by kind.
    let mut events: Vec<Ev> = (0..400)
        .map(|n| ev(n, 1_999, if n < 350 { 1 } else { 2 }))
        .collect();
    events.extend((0..1_000).map(|n| ev(1_000 + n, 1_998 - n, 1)));
    let relay = FakeRelay::new(&events, 300);
    let kinds = [Kind(1), Kind(2)];
    let run = drive(
        Walk::new(w, Some(kinds.to_vec()), 500),
        &relay,
        Some(&kinds),
        &events,
        None,
    );
    let asked: Vec<(u64, u64, Option<Vec<Kind>>)> = run
        .requests
        .iter()
        .take(4)
        .map(|f| (f.since, f.until, f.kinds.clone()))
        .collect();
    let all = Some(kinds.to_vec());
    assert_eq!(
        asked,
        vec![
            (0, 1_999, all.clone()),
            (1_999, 1_999, Some(vec![Kind(1)])),
            (1_999, 1_999, Some(vec![Kind(2)])),
            (0, 1_998, all),
        ]
    );
    assert_eq!(run.outcome.status, Status::Saturated);
    assert_eq!(
        run.outcome.saturated,
        vec![Gap {
            second: 1_999,
            kinds: vec![Kind(1)]
        }]
    );
    assert_eq!(run.outcome.cut, Some(300));
    assert!(
        events
            .iter()
            .filter(|e| e.created_at < 1_999 || e.kind == Kind(2))
            .all(|e| run.ids.contains(&e.id))
    );

    // The same with 300 events in that second, 250 of kind 1: asked kind by kind, no kind fills a page, so the second
    // is complete.
    let relay = FakeRelay::new(&events[100..], 300);
    let run = drive(
        Walk::new(w, Some(kinds.to_vec()), 500),
        &relay,
        Some(&kinds),
        &events[100..],
        None,
    );
    assert_eq!(
        (run.outcome.status, run.outcome.cut),
        (Status::Ok, Some(300))
    );
    assert_eq!(run.ids.len(), 1_300);
}

#[test]
fn out_of_filter_counted() {
    let w = Window {
        t_from: 100,
        t_to: 300,
    };
    let mut walk = Walk::new(w, Some(vec![Kind(1)]), 500);
    assert_eq!(
        request(&walk),
        Filter {
            since: 100,
            until: 299,
            kinds: Some(vec![Kind(1)]),
            limit: 500
        }
    );
    let mut events: Vec<Ev> = (0..200).map(|n| ev(n, 299 - n / 2, 1)).collect();
    let below = ev(900, 50, 1); // below since: it must not move the boundary
    let other = ev(901, 200, 2); // a kind not asked
    events.extend([below, other]);
    let keep = walk.on_page(&page_of(&events), true);
    assert_eq!(keep.iter().filter(|k| **k == Fate::Out).count(), 2);
    assert_eq!(keep[200..], [Fate::Out, Fate::Out]);
    assert_eq!(
        request(&walk).until,
        200,
        "the boundary is the oldest event inside the filter"
    );
    walk.on_page(&page_of(&events[198..200]), true);
    walk.on_page(&[], true);
    walk.on_check(CheckResult::Passed);
    let Step::Done(out) = walk.next() else {
        panic!()
    };
    assert_eq!(
        (out.status, out.out_of_filter, out.window),
        (Status::Ok, 2, w)
    );

    // Fewer than 20 are counted; with more, and above 1% of the page, the session is a violation and covers nothing.
    for (out_count, status) in [(19, Status::Ok), (20, Status::Violation)] {
        let mut walk = Walk::new(w, None, 500);
        let mut events: Vec<Ev> = (0..100 - out_count).map(|n| ev(n, 250, 1)).collect();
        events.extend((0..out_count).map(|n| ev(900 + n, 400, 1)));
        walk.on_page(&page_of(&events), true);
        if status == Status::Ok {
            assert!(matches!(walk.next(), Step::Request(_)));
            continue;
        }
        let Step::Done(out) = walk.next() else {
            panic!()
        };
        assert_eq!(
            (out.status, out.out_of_filter, out.window),
            (
                status,
                20,
                Window {
                    t_from: 300,
                    t_to: 300
                }
            )
        );
    }

    // A relay's limit counts every event it sends, a stray one too, so a page fills with the events sent. A relay holds
    // 600 events of kind 1 at second 1000 and answers each request that covers that second with `limit - 1` of them
    // and 1 event of kind 2 (under 1%). The walk cannot tell this relay from one that holds 499: only the gap is safe
    // for both, and the walk must not end `ok` with 101 events taken as absent.
    let w = Window {
        t_from: 0,
        t_to: 2_000,
    };
    let mut walk = Walk::new(w, Some(vec![Kind(1)]), 500);
    let mut pages = 0;
    let out = loop {
        match walk.next() {
            Step::Request(f) => {
                pages += 1;
                assert!(pages < 20, "the walk loops");
                let mut events = Vec::new();
                if f.since <= 1_000 && 1_000 <= f.until {
                    let sent = u64::try_from(f.limit).unwrap() - 1;
                    events.extend((0..sent).map(|n| ev(n, 1_000, 1)));
                    events.push(ev(600, 1_000, 2));
                }
                walk.on_page(&page_of(&events), true);
            }
            Step::Check { .. } => walk.on_check(CheckResult::Passed),
            Step::Done(out) => break out,
        }
    };
    assert_eq!(
        (out.status, out.saturated, out.window),
        (
            Status::Saturated,
            vec![Gap {
                second: 1_000,
                kinds: vec![Kind(1)]
            }],
            w
        )
    );

    // The measured page counts the events sent too: a relay that cuts at 300 sends 299 events inside the filter and
    // 1 outside, and the page that shows the cut measures 300.
    let mut walk = Walk::new(w, Some(vec![Kind(1)]), 500);
    let mut events: Vec<Ev> = (0..299).map(|n| ev(n, 1_999 - n, 1)).collect();
    events.push(ev(299, 1_999, 2));
    walk.on_page(&page_of(&events), true);
    let mut next: Vec<Ev> = (298..597).map(|n| ev(n, 1_999 - n, 1)).collect();
    next.push(ev(597, 1_999, 2));
    walk.on_page(&page_of(&next), true);
    assert_eq!(request(&walk).limit, 300);
}

#[test]
fn absence_spot_check() {
    let w = Window {
        t_from: 0,
        t_to: 100,
    };
    for (result, status, window) in [
        (CheckResult::Passed, Status::Ok, w),
        (
            CheckResult::Served,
            Status::Inconsistent,
            Window {
                t_from: 100,
                t_to: 100,
            },
        ),
    ] {
        let mut walk = Walk::new(w, None, 500).knows(KNOWN);
        walk.on_page(&[], true);
        assert_eq!(
            walk.next(),
            Step::Check {
                stretch: w,
                saturated: vec![]
            },
            "an empty page is never the end alone"
        );
        walk.on_check(result);
        let Step::Done(out) = walk.next() else {
            panic!()
        };
        assert_eq!((out.status, out.window), (status, window));
    }

    // An until below since ends the walk the same way.
    let mut walk = Walk::new(
        Window {
            t_from: 10,
            t_to: 100,
        },
        None,
        500,
    );
    let at_since = [(nth(1), 10, Kind(1))];
    walk.on_page(&at_since, true);
    assert_eq!(request(&walk).until, 10);
    walk.on_page(&at_since, true);
    assert!(matches!(walk.next(), Step::Check { .. }));

    // A relay that leaves an event out of its pages and serves it by id.
    let events: Vec<Ev> = (0..50).map(|n| ev(n, n, 1)).collect();
    let relay = FakeRelay::new(&events, 500).hide([events[20].id]);
    let run = drive(Walk::new(w, None, 500), &relay, None, &events, None);
    assert_eq!(run.checks, vec![(w, CheckResult::Served)]);
    assert_eq!(
        (run.outcome.status, run.outcome.window),
        (
            Status::Inconsistent,
            Window {
                t_from: 100,
                t_to: 100
            }
        )
    );
}

#[test]
fn refused_ends_at_point_reached() {
    // One event a second and a page of 5: each page moves 4 seconds, a checkpoint comes every 100 pages.
    let events: Vec<Ev> = (0..1_000).map(|n| ev(n, n, 1)).collect();
    let w = Window {
        t_from: 0,
        t_to: 1_000,
    };
    let relay = FakeRelay::new(&events, 5);
    let full = drive(Walk::new(w, None, 5), &relay, None, &events, None);
    let stretch = full.checks[0].0;
    assert_eq!(stretch.t_to, 1_000);
    assert!(stretch.t_from > 0 && stretch.t_from < 1_000);
    assert_eq!(
        full.requests
            .iter()
            .take_while(|f| f.until >= stretch.t_from)
            .count(),
        usize::try_from(CHECK_EVERY).unwrap()
    );

    let cases = [
        (Stop::Refused, Status::Refused, true),
        (
            Stop::Closed("rate-limited: slow down"),
            Status::Refused,
            true,
        ),
        (Stop::Silence, Status::Interrupted, true),
        (
            Stop::Closed("error: shutting down"),
            Status::Interrupted,
            true,
        ),
        // No `:`: no NIP-01 prefix.
        (Stop::Closed("auth-required"), Status::Interrupted, true),
        // A page of only rejected events: not an empty page, and it is not covered.
        (Stop::Rejected(5), Status::Interrupted, true),
        (Stop::Rejected(1), Status::Interrupted, true),
        (
            Stop::Closed("auth-required: sign in"),
            Status::RefusedAuth,
            false,
        ),
        (Stop::Closed("restricted:"), Status::RefusedAuth, false),
    ];
    for (stop, status, covers) in cases {
        // What the pages read since the last checkpoint gets its check before the end, so every whole page is written: the
        // request that the stop met asked the second above which everything was read. One step of the 150 is a check.
        for (at, asked) in [(50, 50), (150, 149)] {
            let run = drive(
                Walk::new(w, None, 5),
                &relay,
                None,
                &events,
                Some((at, stop)),
            );
            let read = full.requests[asked].until + 1;
            let from = if covers { read } else { 1_000 };
            assert_eq!(
                (run.outcome.status, run.outcome.window),
                (
                    status,
                    Window {
                        t_from: from,
                        t_to: 1_000
                    }
                ),
                "{stop:?} at {at}"
            );
            assert!(
                events[usize::try_from(from).unwrap()..]
                    .iter()
                    .all(|e| run.ids.contains(&e.id))
            );
        }
    }
}

/// The credit stops the next page: the stretch walked since the last spot check gets its check, which goes out at
/// credit 0 (docs/spec/collect.md#spot-checks), and the walk ends `no_credit` with it; a failed check covers nothing.
/// Source of truth: the `until` of the request that the credit stopped, from the same walk run to its end: every
/// second above it is read.
#[test]
fn no_credit_checks_the_walked_stretch() {
    // One event a second and a page of 5: each page moves 4 seconds, a checkpoint comes every 100 pages.
    let events: Vec<Ev> = (0..1_000).map(|n| ev(n, n, 1)).collect();
    let w = Window {
        t_from: 0,
        t_to: 1_000,
    };
    let relay = FakeRelay::new(&events, 5);
    let full = drive(Walk::new(w, None, 5), &relay, None, &events, None);
    // Step 150 comes after the checkpoint, which took step 100: its request is the 150th.
    for (at, request) in [(50, 50), (150, 149)] {
        let stopped = full.requests[request].until;
        let run = drive(
            Walk::new(w, None, 5),
            &relay,
            None,
            &events,
            Some((at, Stop::NoCredit)),
        );
        let walked = Window {
            t_from: stopped + 1,
            t_to: 1_000,
        };
        assert_eq!(
            (run.outcome.status, run.outcome.window),
            (Status::NoCredit, walked),
            "no_credit at {at}"
        );
        assert_eq!(run.checks.last().unwrap().0.t_from, walked.t_from);
        assert_eq!(run.requests.len(), request, "no page after the credit drop");
        assert!(
            events[usize::try_from(walked.t_from).unwrap()..]
                .iter()
                .all(|e| run.ids.contains(&e.id))
        );
    }

    // A hidden event in the walked stretch, served by id: the check fails and the session covers nothing.
    let hidden = FakeRelay::new(&events, 5).hide(vec![events[990].id]);
    let run = drive(
        Walk::new(w, None, 5),
        &hidden,
        None,
        &events,
        Some((50, Stop::NoCredit)),
    );
    assert_eq!(
        (run.outcome.status, run.outcome.window),
        (
            Status::Inconsistent,
            Window {
                t_from: 1_000,
                t_to: 1_000
            }
        )
    );

    // Nothing walked: no check, nothing covered.
    let run = drive(
        Walk::new(w, None, 5),
        &relay,
        None,
        &events,
        Some((0, Stop::NoCredit)),
    );
    assert!(run.checks.is_empty() && run.requests.is_empty());
    assert_eq!(
        (run.outcome.status, run.outcome.window),
        (
            Status::NoCredit,
            Window {
                t_from: 1_000,
                t_to: 1_000
            }
        )
    );
}

/// The credit stops a walk inside a saturated second, which is asked kind by kind: the second is named, as the next walk
/// can have the credit of one page too, and the check asks no id of it; a silence leaves it to the next walk. Source of
/// truth: the `since` of the first request of the split in the full run; the hidden ids of that second, which a check that
/// included them would find served.
#[test]
fn no_credit_in_a_split_second() {
    // 600 events in second 1,000 and a page of 500, as in `saturated_second`.
    let s = 1_000;
    let mut events: Vec<Ev> = (0..600)
        .map(|n| ev(n, s, if n % 12 == 0 { 7 } else { 1 }))
        .collect();
    events.extend((0..5).map(|n| ev(1_000 + n, 1_500 + n, 1)));
    let relay = FakeRelay::new(&events, 500);
    let w = Window {
        t_from: 0,
        t_to: 2_000,
    };
    let full = drive(Walk::new(w, None, 500), &relay, None, &events, None);
    let first = full
        .requests
        .iter()
        .position(|f| f.since == f.until)
        .unwrap();
    assert_eq!(full.requests[first].since, s);

    let named = Gap {
        second: s,
        kinds: Vec::new(),
    };
    for (stop, status, t_from, saturated) in [
        (Stop::NoCredit, Status::NoCredit, s, vec![named]),
        (Stop::Silence, Status::Interrupted, s + 1, Vec::new()),
    ] {
        let walk = Walk::new(w, None, 500);
        let run = drive(walk, &relay, None, &events, Some((first, stop)));
        let walked = Window { t_from, ..w };
        assert_eq!(run.requests.len(), first, "no request of the split");
        assert_eq!(run.checks, [(walked, CheckResult::Passed)]);
        assert_eq!((run.outcome.status, run.outcome.window), (status, walked));
        assert_eq!(run.outcome.saturated, saturated);
    }
}

#[test]
fn rejected_event_fills_the_page() {
    // A relay with a page of 500 sends 500 events of one second, and again up to it; one fails admission. The page is
    // still full, so the second is saturated.
    let w = Window {
        t_from: 0,
        t_to: 2_000,
    };
    let mut walk = Walk::new(w, None, 500);
    let events: Vec<Ev> = (0..499).map(|n| ev(n, 1_000, 1)).collect();
    for _ in 0..2 {
        walk.on_page(&page_of(&events), false);
        walk.on_rejected(rejects(&request(&walk), &[None]));
        walk.on_page(&[], true);
    }
    assert_eq!(
        request(&walk),
        Filter {
            since: 1_000,
            until: 1_000,
            kinds: Some(vec![Kind(1)]),
            limit: 500
        }
    );

    // The same 499 events without the rejected one: a short page, and the walk asks the second again.
    let mut walk = Walk::new(w, None, 500);
    walk.on_page(&page_of(&events), true);
    assert_eq!(request(&walk).until, 1_000);
    assert_eq!(request(&walk).kinds, None);
}

/// Rule 13: an event that fails admission is an event of its page: the walk goes on from the oldest second that one of them
/// states inside the question. When none states one, fewer than 20 of them say nothing and the page is an empty one; 20 or
/// more hide the place, and so does any page with nothing of a second in which the relay has an event. The walk then ends
/// `interrupted`, covers what it read above, and names the place that no one covers. Source of truth: the pages, by hand.
#[test]
fn rejected_page_names_its_place() {
    let w = Window {
        t_from: 100,
        t_to: 2_000,
    };
    let span = |t_from, t_to| Window { t_from, t_to };
    let rejected = |walk: &mut Walk, stated: &[Option<u64>]| {
        walk.on_rejected(rejects(&request(walk), stated));
        walk.on_page(&[], true);
    };
    for (stated, down_to) in [
        // A relay of page 500, and one that cuts at 300: the least second, wherever it comes.
        ((0..500).map(|n| Some(1_900 - n % 7)).collect(), 1_894),
        ((0..300).map(|n| Some(1_200 + n)).collect(), 1_200),
        (vec![Some(1_900), None, Some(1_800)], 1_800),
        (vec![Some(1_900), Some(99)], 1_900),
        (vec![Some(2_000), Some(1_900)], 1_900),
        (vec![Some(100)], 100),
    ] {
        let mut walk = Walk::new(w, None, 500).knows(KNOWN);
        rejected(&mut walk, &stated);
        assert_eq!(request(&walk).until, down_to, "{stated:?}");
    }
    let done = |walk: &Walk| match walk.next() {
        Step::Done(out) => (out.status, out.window, out.unclaimed),
        other => panic!("the walk goes on: {other:?}"),
    };
    for few in [vec![None], vec![Some(2_000); 19]] {
        let mut walk = Walk::new(w, None, 500).knows(KNOWN);
        rejected(&mut walk, &few);
        walk.on_check(CheckResult::Passed);
        assert_eq!(done(&walk), (Status::Ok, w, None), "{few:?}");
    }
    let mut walk = Walk::new(w, None, 500).knows(KNOWN);
    rejected(&mut walk, &[None; 20]);
    let nothing = span(2_000, 2_000);
    assert_eq!(done(&walk), (Status::Interrupted, nothing, Some(w)));

    let mut walk = Walk::new(w, None, 500).knows(KNOWN);
    let page: Vec<Ev> = (0..500).map(|n| ev(n, 1_950 + n % 50, 1)).collect();
    walk.on_page(&page_of(&page), true);
    assert_eq!(request(&walk).until, 1_950);
    rejected(&mut walk, &[None]);
    let Step::Check { stretch, .. } = walk.next() else {
        panic!("no check of what is read: {:?}", walk.next())
    };
    assert_eq!(stretch, span(1_951, 2_000));
    walk.on_check(CheckResult::Passed);
    let place = Some(span(100, 1_951));
    assert_eq!(done(&walk), (Status::Interrupted, stretch, place));

    // In a saturated second, asked by kind: the second stays a gap, and the walk goes below it.
    let kinds = vec![Kind(1), Kind(2), Kind(3)];
    let mut walk = Walk::new(w, Some(kinds.clone()), 500);
    let full: Vec<Ev> = (0..500).map(|n| ev(n, 1_500, 1)).collect();
    walk.on_page(&page_of(&full), true);
    walk.on_page(&page_of(&full), true);
    assert_eq!(request(&walk).kinds, Some(vec![Kind(1)]));
    walk.on_page(&page_of(&full), true);
    assert_eq!(request(&walk).kinds, Some(vec![Kind(2), Kind(3)]));
    rejected(&mut walk, &[Some(1_500); 500]);
    let next = request(&walk);
    assert_eq!((next.until, next.kinds.as_ref()), (1_499, Some(&kinds)));
    walk.on_page(&[], true);
    walk.on_check(CheckResult::Passed);
    let Step::Done(out) = walk.next() else {
        panic!("the walk goes on after its last check: {:?}", walk.next())
    };
    assert_eq!((out.status, out.window), (Status::Saturated, w));
    let second = Gap {
        second: 1_500,
        kinds,
    };
    assert_eq!((out.saturated, out.unclaimed), (vec![second], None));
}

/// Rules 6 to 8: whatever stops a walk between two checks, what its pages read gets its check first: passed, the session
/// covers it; not answered, the session covers only what was checked before; an id that comes shows a relay that left events
/// out, and the session covers nothing. The end of the row is the first cause, or that of the check; the credit is no word of
/// the relay, so it takes the place of none. Source of truth: the pages, by hand.
#[test]
fn a_stop_keeps_what_the_pages_read() {
    let w = Window {
        t_from: 0,
        t_to: 2_000,
    };
    type Ends = (fn(&mut Walk), Status);
    let ends: [Ends; 6] = [
        (Walk::on_break, Status::Interrupted),
        (Walk::on_unsent, Status::Interrupted),
        (Walk::on_refused, Status::Refused),
        (Walk::on_notice, Status::Refused),
        (Walk::on_no_credit, Status::NoCredit),
        (
            |walk| walk.on_closed(Closed::parse("rate-limited: slow down")),
            Status::Refused,
        ),
    ];
    for (stop, status) in ends {
        let stopped = || {
            let mut walk = Walk::new(w, None, 500);
            let page: Vec<Ev> = (0..500).map(|n| ev(n, 1_500 + n, 1)).collect();
            walk.on_page(&page_of(&page), true);
            assert_eq!(request(&walk).until, 1_500);
            stop(&mut walk);
            let Step::Check { stretch, .. } = walk.next() else {
                panic!("{status:?}: no check of what is read: {:?}", walk.next())
            };
            assert_eq!((stretch.t_from, stretch.t_to), (1_501, 2_000));
            walk
        };
        let end = |walk: &Walk| {
            let Step::Done(out) = walk.next() else {
                panic!("the walk goes on: {:?}", walk.next())
            };
            (out.status, out.window.t_from)
        };
        let mut walk = stopped();
        walk.on_check(CheckResult::Passed);
        assert_eq!(end(&walk), (status, 1_501));
        let mut walk = stopped();
        walk.on_check(CheckResult::Served);
        assert_eq!(end(&walk), (Status::Inconsistent, 2_000));
        let unanswered: [Ends; 3] = [
            (Walk::on_unsent, Status::Interrupted),
            (Walk::on_refused, Status::Refused),
            (Walk::on_no_credit, status),
        ];
        for (again, status) in unanswered {
            let mut walk = stopped();
            again(&mut walk);
            assert_eq!(end(&walk), (status, 2_000));
        }
        let mut walk = stopped();
        walk.on_violation();
        assert_eq!(end(&walk), (Status::Violation, 2_000));
    }
}

/// Rule 8 in numbers, over a month of 20,000 events. A relay that breaks off after 148 events, as one of staging did 100 times
/// at one place (31 December 2026), is read to the end, with fewer than one answer in three broken off. One that takes no question
/// of more than a day breaks off every second one at most, also when it cuts its answers at a few events. One that takes what it is
/// asked and breaks off one answer by chance, whichever it is and wherever in it, costs a few answers more. None names a second.
#[test]
fn a_relay_that_breaks_off_costs_few_answers_more() {
    /// By the number of the question.
    type BreaksOff<'a> = &'a dyn Fn(u32, &Filter, &[Got]) -> Option<usize>;
    let w = Window {
        t_from: 0,
        t_to: 30 * 86_400,
    };
    let events: Vec<Ev> = (0..20_000).map(|n| ev(n, mixed(n) % w.t_to, 1)).collect();
    let read = |cut: Option<usize>, breaks: BreaksOff<'_>| {
        let relay = FakeRelay::new(&events, cut.unwrap_or(PAGE_MAX));
        let (mut all, mut n) = (Walks::new(relay, w, cut), 0);
        while !all.left.is_empty() {
            all.walk(|f, answer| {
                n += 1;
                breaks(n, f, answer)
            });
        }
        assert_eq!((all.ids.len(), all.named.len()), (events.len(), 0));
        (all.answers, all.broken)
    };
    let (answers, broken) = read(None, &|_, _, answer| {
        Some(148).filter(|n| answer.len() > *n)
    });
    assert!(
        broken * 3 < answers,
        "{answers} answers, {broken} broken off"
    );
    for cut in [None, Some(100)] {
        let of_a_day = |_, f: &Filter, _: &[Got]| (f.until - f.since >= DAY).then_some(0);
        let (answers, broken) = read(cut, &of_a_day);
        assert!(
            broken * 2 <= answers,
            "cut {cut:?}: {answers} answers, {broken} broken off"
        );
    }
    let (sound, _) = read(None, &|_, _, _| None);
    for at in 1..=sound {
        for part in [0, 2, 1] {
            let came = |answer: &[Got]| answer.len().checked_div(part).unwrap_or(0);
            let (answers, _) = read(None, &|n, _, answer| (n == at).then(|| came(answer)));
            assert!(
                answers <= sound + CHANCE,
                "answer {at}, 1/{part} of it: {answers} for {sound}"
            );
        }
    }
}

/// Property: whatever a relay takes less than a cut that it was once seen to have, the walks, which begin with a page of that
/// size, read all that it gives. It closes at one event, whose second is named; or it lowered its limit since and closes each
/// question for more, and nothing is named. Source of truth: the events, one a second, by hand.
#[test]
fn a_relay_that_no_longer_takes_its_cut_is_read_to_the_end() {
    type BreaksOff<'a> = &'a dyn Fn(&Filter, &[Got]) -> Option<usize>;
    const AT: u64 = 1_300;
    let w = Window {
        t_from: 0,
        t_to: 6_000,
    };
    let events: Vec<Ev> = (0..w.t_to).map(|n| ev(n, n, 1)).collect();
    let closes_at = |_: &Filter, answer: &[Got]| answer.iter().position(|e| e.1 == AT);
    let lowered = |f: &Filter, _: &[Got]| (f.limit > 2_450).then_some(0);
    let cases: [(&str, usize, BreaksOff<'_>, &[u64]); 2] = [
        ("one event", 1_000, &closes_at, &[AT]),
        ("a limit below the cut", 4_116, &lowered, &[]),
    ];
    for (case, kept, breaks, gaps) in cases {
        let mut all = Walks::new(FakeRelay::new(&events, kept), w, Some(kept));
        while !all.left.is_empty() {
            assert!(all.walks < 60, "{case}: no end above {}", all.left.t_to);
            all.walk(breaks);
        }
        assert!(all.named.iter().eq(gaps), "{case}: {:?}", all.named);
        let lost = events.iter().filter(|e| !all.ids.contains(&e.id));
        assert!(lost.map(|e| &e.created_at).eq(gaps), "{case}");
    }
}

/// A page of only copies of a kind at `skip`, below the last kept event of the window, moves `until` below them, and
/// the walk ends at the empty page `ok` with its whole window (rules 2 and 3). No skipped copy is a copy of the run,
/// and one that the request before returned at the boundary second is `Seen`, so the session counts it once. Source of
/// truth: rules 2 and 3 of docs/spec/collect.md#req-walk applied here by hand.
#[test]
fn skipped_page_moves_until() {
    let w = Window {
        t_from: 1_000,
        t_to: 2_000,
    };
    // F of a kept kind; E1 and E2 of kind 30024, at `skip`.
    let f = ev(0, 1_503, 1);
    let (e1, e2) = (ev(1, 1_500, 30_024), ev(2, 1_400, 30_024));
    let relay = FakeRelay::new(&[f, e1, e2], 2).skip([Kind(30_024)]);
    let run = drive(Walk::new(w, None, 2), &relay, None, &[f], None);
    // Page 1: F and E1. Page 2 at 1_500: E1 seen and E2, only skipped copies. Page 3 at 1_400: E2 seen, a complete
    // second. Page 4 at 1_399: empty.
    let untils: Vec<u64> = run.requests.iter().map(|f| f.until).collect();
    assert_eq!(untils, [1_999, 1_500, 1_400, 1_399]);
    assert_eq!(run.checks, [(w, CheckResult::Passed)]);
    assert_eq!(
        (
            run.outcome.status,
            run.outcome.window,
            run.outcome.out_of_filter
        ),
        (Status::Ok, w, 0)
    );
    assert_eq!(run.ids, HashSet::from([f.id]));

    // The sequence of the issue, at a page of 500: E at the oldest second of the relay, F 3 s above it.
    let mut walk = Walk::new(w, None, 500);
    assert_eq!(walk.on_page(&page_of(&[f]), false), [Fate::New]);
    assert_eq!(walk.on_skipped(e1.id, e1.created_at), Fate::New);
    walk.on_page(&[], true);
    assert_eq!(request(&walk).until, 1_500);
    assert_eq!(walk.on_skipped(e1.id, e1.created_at), Fate::Seen);
    walk.on_page(&[], true);
    assert_eq!(request(&walk).until, 1_499);
    walk.on_page(&[], true);
    assert_eq!(
        walk.next(),
        Step::Check {
            stretch: w,
            saturated: Vec::new()
        }
    );
    walk.on_check(CheckResult::Passed);
    let Step::Done(out) = walk.next() else {
        panic!("the walk goes on after its last check: {:?}", walk.next())
    };
    assert_eq!((out.status, out.window), (Status::Ok, w));
}

/// A skipped copy in the second of a kept one is an id of that second as the kept one is (rule 2): asked again at the
/// boundary it is `Seen`, so a short page of the two completes the second at once. In a full second the walk asks the
/// kept kind alone, never the skipped one, and over every kind the second stays a gap. Source of truth: rule 2 and "The
/// saturated second" of docs/spec/collect.md#req-walk by hand.
#[test]
fn skipped_copy_shares_its_second() {
    let w = Window {
        t_from: 1_000,
        t_to: 2_000,
    };
    let f = ev(0, 1_503, 1);
    let (k, e) = (ev(1, 1_500, 1), ev(2, 1_500, 30_024));
    let relay = FakeRelay::new(&[f, k, e], 3).skip([Kind(30_024)]);
    let run = drive(Walk::new(w, None, 3), &relay, None, &[f, k], None);
    let untils: Vec<u64> = run.requests.iter().map(|f| f.until).collect();
    assert_eq!(untils, [1_999, 1_500, 1_499]);
    assert_eq!((run.outcome.status, run.outcome.window), (Status::Ok, w));
    assert_eq!(run.ids, HashSet::from([f.id, k.id]));

    // A second copy of kind 30024 fills the page of the second.
    let e2 = ev(3, 1_500, 30_024);
    let relay = FakeRelay::new(&[f, k, e, e2], 3).skip([Kind(30_024)]);
    let run = drive(Walk::new(w, None, 3), &relay, None, &[f, k], None);
    let asked: Vec<(u64, Option<Vec<Kind>>)> = run
        .requests
        .iter()
        .map(|f| (f.until, f.kinds.clone()))
        .collect();
    assert_eq!(
        asked,
        [
            (1_999, None),
            (1_500, None),
            (1_500, Some(vec![Kind(1)])),
            (1_499, None)
        ]
    );
    assert_eq!(
        (
            run.outcome.status,
            run.outcome.window,
            run.outcome.saturated
        ),
        (
            Status::Saturated,
            w,
            vec![Gap {
                second: 1_500,
                kinds: Vec::new()
            }]
        )
    );
}

/// Hostile: a skipped copy outside the window of the request, above `until` or below `since`, moves no boundary and is
/// no event out of the filter: it is counted `skipped` (rule 9 reads the copies). Beside a kept event the walk goes on
/// below that one, never back above `until`; a page of only one such copy is an empty one. Source of truth: rules 2 and 9 of docs/spec/collect.md#req-walk
/// by hand.
#[test]
fn skipped_copy_outside_the_request() {
    let w = Window {
        t_from: 1_000,
        t_to: 2_000,
    };
    let mut walk = Walk::new(w, None, 500);
    let f = ev(0, 1_503, 1);
    let (above, below) = (ev(1, 2_500, 30_024), ev(2, 900, 30_024));
    assert_eq!(walk.on_skipped(above.id, above.created_at), Fate::Out);
    assert_eq!(walk.on_page(&page_of(&[f]), false), [Fate::New]);
    assert_eq!(walk.on_skipped(below.id, below.created_at), Fate::Out);
    walk.on_page(&[], true);
    assert_eq!(request(&walk).until, 1_503);
    // F seen, and a copy 1 s above the `until` of the request: the second of F is complete.
    walk.on_page(&page_of(&[f]), false);
    assert_eq!(walk.on_skipped(above.id, 1_504), Fate::Out);
    walk.on_page(&[], true);
    assert_eq!(request(&walk).until, 1_502);
    assert_eq!(walk.on_skipped(above.id, above.created_at), Fate::Out);
    walk.on_page(&[], true);
    walk.on_check(CheckResult::Passed);
    let Step::Done(out) = walk.next() else {
        panic!("the walk goes on: {:?}", walk.next())
    };
    assert_eq!(
        (out.status, out.window, out.out_of_filter),
        (Status::Ok, w, 0)
    );
}

/// Hostile: a relay that ignores `kinds` answers a walk of kind 1 with copies of kind 7, at `skip`, page after page.
/// They page as copies do, so the walk reads down through them and ends `ok` with its whole window; none is out of the
/// filter, and no request asks kind 7. A second full of such copies would come back at each ask of its kinds, so it is
/// a gap of each kind asked with no request for it; over every kind it is a gap of the whole second. Source of truth:
/// rules 2 and 3 and "The saturated second" of docs/spec/collect.md#req-walk by hand.
#[test]
fn skipped_copies_of_a_relay_that_ignores_kinds() {
    let w = Window {
        t_from: 1_000,
        t_to: 2_000,
    };
    let one = [Kind(1)];
    // Kind 1 at 1_900, then 40 copies of kind 7, one each 10 s from 1_400 down to 1_010.
    let mut events = vec![ev(0, 1_900, 1)];
    events.extend((1..=40).map(|n| ev(n, 1_000 + 10 * n, 7)));
    let relay = FakeRelay::new(&events, 5).skip([Kind(7)]).any_kind();
    let run = drive(
        Walk::new(w, Some(one.to_vec()), 5),
        &relay,
        Some(&one),
        &events[..1],
        None,
    );
    assert_eq!(
        (
            run.outcome.status,
            run.outcome.window,
            run.outcome.out_of_filter
        ),
        (Status::Ok, w, 0)
    );
    assert_eq!(run.ids, HashSet::from([events[0].id]));
    // Page 1 holds kind 1 and 4 copies, pages 2 to 10 a seen copy and 4 new ones, page 11 the last copy seen, which
    // completes its second, and page 12 is empty.
    assert_eq!(run.requests.len(), 12);
    assert!(run.requests.iter().all(|f| f.kinds == Some(one.to_vec())));

    let full: Vec<Ev> = (0..6).map(|n| ev(n, 1_500, 7)).collect();
    let listed = [Kind(1), Kind(2)];
    let relay = FakeRelay::new(&full, 5).skip([Kind(7)]).any_kind();
    let run = drive(
        Walk::new(w, Some(listed.to_vec()), 5),
        &relay,
        Some(&listed),
        &[],
        None,
    );
    let untils: Vec<u64> = run.requests.iter().map(|f| f.until).collect();
    assert_eq!(untils, [1_999, 1_500, 1_499]);
    assert_eq!(
        (run.outcome.status, run.outcome.saturated),
        (
            Status::Saturated,
            vec![Gap {
                second: 1_500,
                kinds: listed.to_vec()
            }]
        )
    );
    let relay = FakeRelay::new(&full, 5).skip([Kind(7)]);
    let run = drive(Walk::new(w, None, 5), &relay, None, &[], None);
    let asked: Vec<(u64, Option<Vec<Kind>>)> = run
        .requests
        .iter()
        .map(|f| (f.until, f.kinds.clone()))
        .collect();
    assert_eq!(asked, [(1_999, None), (1_500, None), (1_499, None)]);
    assert_eq!(
        run.outcome.saturated,
        [Gap {
            second: 1_500,
            kinds: Vec::new()
        }]
    );
}

/// Hostile, in a saturated second asked by kind: kinds 2 and 3 come back as a full page of only skipped copies, which
/// the same ask would get again. They stay a gap with kind 1, which filled a page alone, and the walk goes below the
/// second. Source of truth: "The saturated second" of docs/spec/collect.md#req-walk by hand.
#[test]
fn skipped_page_in_a_split_second() {
    let w = Window {
        t_from: 1_000,
        t_to: 2_000,
    };
    let mut walk = Walk::new(w, Some(vec![Kind(1), Kind(2), Kind(3)]), 3);
    let ones: Vec<Ev> = (0..3).map(|n| ev(n, 1_500, 1)).collect();
    walk.on_page(&page_of(&ones), true);
    walk.on_page(&page_of(&ones), true);
    assert_eq!(request(&walk).kinds, Some(vec![Kind(1)]));
    walk.on_page(&page_of(&ones), true);
    assert_eq!(request(&walk).kinds, Some(vec![Kind(2), Kind(3)]));
    for n in 3..6 {
        assert_eq!(walk.on_skipped(nth(n), 1_500), Fate::New);
    }
    walk.on_page(&[], true);
    assert_eq!(
        request(&walk),
        Filter {
            since: 1_000,
            until: 1_499,
            kinds: Some(vec![Kind(1), Kind(2), Kind(3)]),
            limit: 3
        }
    );
    walk.on_page(&[], true);
    walk.on_check(CheckResult::Passed);
    let Step::Done(out) = walk.next() else {
        panic!("the walk goes on after its last check: {:?}", walk.next())
    };
    assert_eq!(
        (out.status, out.saturated),
        (
            Status::Saturated,
            vec![Gap {
                second: 1_500,
                kinds: vec![Kind(1), Kind(2), Kind(3)]
            }]
        )
    );
}

/// Race: a `CLOSED` or the end of the socket comes on the page of only skipped copies, before its `EOSE`. The page
/// moves nothing, and the walk ends `interrupted` with the page above it, once that page has its check. A next walk
/// of the window reads it whole (`skipped_page_moves_until`). Source of truth: the status table of
/// docs/spec/collect.md#sessions.
#[test]
fn closed_on_a_skipped_page() {
    let w = Window {
        t_from: 1_000,
        t_to: 2_000,
    };
    let f = ev(0, 1_503, 1);
    let (e1, e2) = (ev(1, 1_500, 30_024), ev(2, 1_400, 30_024));
    for closed in [true, false] {
        let mut walk = Walk::new(w, None, 2);
        walk.on_page(&page_of(&[f]), false);
        walk.on_skipped(e1.id, e1.created_at);
        walk.on_page(&[], true);
        assert_eq!(walk.on_skipped(e1.id, e1.created_at), Fate::Seen);
        assert_eq!(walk.on_skipped(e2.id, e2.created_at), Fate::New);
        if closed {
            walk.on_closed(Closed::parse("error: shutting down"));
        } else {
            walk.on_break();
        }
        walk.on_check(CheckResult::Passed);
        let Step::Done(out) = walk.next() else {
            panic!("the walk goes on after its page ended: {:?}", walk.next())
        };
        assert_eq!(
            (out.status, out.window),
            (
                Status::Interrupted,
                Window {
                    t_from: 1_501,
                    t_to: 2_000
                }
            )
        );
    }
}

#[test]
fn violation_covers_nothing() {
    let w = Window {
        t_from: 0,
        t_to: 2_000,
    };
    let mut walk = Walk::new(w, None, 500);
    walk.on_page(&page_of(&[ev(0, 1_500, 1)]), true);
    walk.on_violation();
    let Step::Done(out) = walk.next() else {
        panic!("the walk goes on after a violation")
    };
    assert_eq!(
        (out.status, out.window),
        (
            Status::Violation,
            Window {
                t_from: 2_000,
                t_to: 2_000
            }
        )
    );
}

/// A status that covers nothing covers nothing also after a spot check passed: the stretch read and checked before a
/// `violation` or an `inconsistent` end is not written, while a `refused` end keeps it (`refused_auth` after a check:
/// `refused_ends_at_point_reached`). The walk is the one place of this rule for a `req` row: collect moves the history
/// cursor to the window that the walk reports. Source of truth: the status table and "Partial coverage, one rule" of
/// docs/spec/collect.md#sessions; the checks of the run, which `drive` answers from the relay content.
#[test]
fn covers_nothing_after_a_passed_check() {
    // One event a second and a page of 5: each page moves 4 seconds, a checkpoint comes every 100 pages.
    let events: Vec<Ev> = (0..1_000).map(|n| ev(n, n, 1)).collect();
    let w = Window {
        t_from: 0,
        t_to: 1_000,
    };
    let nothing = Window {
        t_from: 1_000,
        t_to: 1_000,
    };
    let relay = FakeRelay::new(&events, 5);
    for (stop, status, covers) in [
        (Stop::Refused, Status::Refused, true),
        (Stop::Violation, Status::Violation, false),
    ] {
        let run = drive(
            Walk::new(w, None, 5),
            &relay,
            None,
            &events,
            Some((150, stop)),
        );
        // The one of the 100th page, and that of the pages after it for an end that covers something.
        assert!(run.checks.iter().all(|c| c.1 == CheckResult::Passed));
        assert_eq!(run.checks.len(), 1 + usize::from(covers), "{stop:?}");
        let window = Window {
            t_from: run.checks.last().unwrap().0.t_from,
            t_to: w.t_to,
        };
        let window = if covers { window } else { nothing };
        assert_eq!((run.outcome.status, run.outcome.window), (status, window));
    }
    // The relay hides an event below the first stretch and serves it by id: the last check finds it.
    let hidden = FakeRelay::new(&events, 5).hide([events[100].id]);
    let run = drive(Walk::new(w, None, 5), &hidden, None, &events, None);
    assert_eq!(run.checks[0].1, CheckResult::Passed);
    assert_eq!(run.checks.last().unwrap().1, CheckResult::Served);
    assert_eq!(
        (run.outcome.status, run.outcome.window),
        (Status::Inconsistent, nothing)
    );
}

/// A walk of no kind asks no page: `kinds: []` gets every kind from some relays, which would all be out of the filter.
/// Its end check tests the whole window, and the row of such a walk notes every kind skipped (`"kept":[]`), so it
/// claims no absence (docs/spec/collect.md#levels: history asks only for the kept kinds that relays store, and with
/// only ephemeral kinds kept that is none). A served id still makes it `inconsistent`; an empty window asks nothing.
/// Source of truth: the window given.
#[test]
fn no_kind_asks_nothing() {
    let w = Window {
        t_from: 0,
        t_to: 2_000,
    };
    for (result, status, window) in [
        (CheckResult::Passed, Status::Ok, w),
        (
            CheckResult::Served,
            Status::Inconsistent,
            Window {
                t_from: 2_000,
                t_to: 2_000,
            },
        ),
    ] {
        let mut walk = Walk::new(w, Some(Vec::new()), 500);
        assert_eq!(
            walk.next(),
            Step::Check {
                stretch: w,
                saturated: Vec::new()
            }
        );
        walk.on_check(result);
        let Step::Done(out) = walk.next() else {
            panic!("a walk of no kind asks: {:?}", walk.next())
        };
        assert_eq!(
            (out.status, out.window, out.saturated, out.out_of_filter),
            (status, window, Vec::new(), 0)
        );
    }
    let empty = Window {
        t_from: 2_000,
        t_to: 2_000,
    };
    let Step::Done(out) = Walk::new(empty, Some(Vec::new()), 500).next() else {
        panic!("an empty window asks")
    };
    assert_eq!((out.status, out.window), (Status::Ok, empty));
}

/// Hostile: a relay that ignores `kinds` and stores ephemeral events fills second 1500 with a kind 1 event and one of a
/// kept ephemeral kind (20001, NIP-01: 20000 <= kind < 30000). History never asks an ephemeral kind by name
/// (docs/spec/collect.md#levels), so the split of the saturated second asks only the kinds that a walk may name: the
/// listed kinds of a walk of a list, the non-ephemeral kinds of its page for a walk over every kind. Source of truth:
/// the NIP-01 range of ephemeral kinds; "The saturated second" of docs/spec/collect.md#req-walk by hand.
#[test]
fn split_never_asks_an_ephemeral_kind() {
    let w = Window {
        t_from: 1_000,
        t_to: 2_000,
    };
    let full = [ev(0, 1_500, 1), ev(1, 1_500, 20_001)];
    let listed = vec![Kind(1), Kind(7)];
    for (kinds, want) in [
        (
            Some(listed.clone()),
            vec![
                Some(listed.clone()),
                // up to the second
                Some(listed.clone()),
                Some(vec![Kind(1)]),
                Some(vec![Kind(7)]),
                // below the second, which the answer to kind 7 named
                Some(listed.clone()),
            ],
        ),
        (None, vec![None, None, Some(vec![Kind(1)]), None]),
    ] {
        let mut walk = Walk::new(w, kinds.clone(), 2);
        let mut asked = Vec::new();
        loop {
            match walk.next() {
                Step::Request(f) => {
                    assert!(asked.len() < 10, "in a loop: {asked:?}");
                    asked.push(f.kinds.clone());
                    let page: Vec<Ev> = full
                        .iter()
                        .filter(|e| (f.since..=f.until).contains(&e.created_at))
                        .cloned()
                        .collect();
                    walk.on_page(&page_of(&page), false);
                    walk.on_page(&[], true);
                }
                Step::Check { .. } => walk.on_check(CheckResult::Passed),
                Step::Done(_) => break,
            }
        }
        let ephemeral = asked
            .iter()
            .flatten()
            .flatten()
            .any(|k| (20_000..30_000).contains(&k.0));
        assert!(!ephemeral, "{kinds:?}: {asked:?}");
        assert_eq!(asked, want, "{kinds:?}");
    }
}

/// Whether a `REQ` text that the tap logged asks `id` by id.
fn asks_ids(text: &str, id: EventId) -> bool {
    text.contains(r#""ids":["#) && text.contains(&hex::encode(id.0))
}

/// The reports of the history session `session` up to its end; each checkpoint is answered with `check`.
async fn walk_to_end(
    run: &mut Run,
    session: SessionId,
    check: &[EventId],
) -> (Vec<Report>, Vec<Window>, bigbrotr_net::actor::SessionEnd) {
    let mut reports = Vec::new();
    let mut checkpoints = Vec::new();
    loop {
        match run.next().await {
            Report::Checkpoint {
                session: of,
                stretch,
                ..
            } if of == session => {
                checkpoints.push(stretch);
                run.actor.check(session, check.to_vec());
            }
            Report::SessionEnd(e) if e.session == session => return (reports, checkpoints, e),
            other => reports.push(other),
        }
    }
}

/// A window of 50,000 replay events, through a relay that cuts its pages at 300 and holds 600 events in one second
/// (150 of each of 4 kinds): over real sockets the walk gives every event once, but the events of that second, whose
/// second is a `saturated` gap; each spot check asks its id by id; the row writes the window that the same walk
/// writes over the same content with `FakeRelay`, and the next request asks the cut as its page.
#[tokio::test(start_paused = true)]
async fn against_replay() {
    let corpus = fixtures::synthetic(50_000);
    let net = replay(config_replay(
        corpus.clone(),
        vec![Hostile::SameSecond { events: 600 }],
    ))
    .await;
    let tap = Tap::spawn(net.addr(0), Some(300)).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);

    let second = SYNTHETIC_BASE - 1;
    let w = Window {
        t_from: second,
        t_to: SYNTHETIC_BASE + 50_000,
    };
    // An id that no relay holds: each check asks it and gets nothing, so each check passes.
    let unknown = EventId([0xee; 32]);
    run.actor.history(w, Class::Paged, SessionId(101), None);
    let (reports, checkpoints, end) = walk_to_end(&mut run, SessionId(101), &[unknown]).await;

    let mut copies: HashMap<EventId, (u64, usize)> = HashMap::new();
    for r in &reports {
        if let Report::Copy { copy, .. } = r {
            assert_eq!(copy.session(), SessionId(101));
            copies
                .entry(copy.event().id)
                .or_insert((copy.event().created_at, 0))
                .1 += 1;
        }
    }
    for e in &corpus {
        assert_eq!(copies.get(&e.id).map(|c| c.1), Some(1), "{:?}", e.id);
    }
    assert_eq!(
        copies.len() - corpus.len(),
        copies.values().filter(|c| c.0 == second).count(),
        "every copy beside the corpus is of the saturated second"
    );

    // The same walk over the same content, by FakeRelay: 600 events of the second, the kinds in turn.
    let mut content: Vec<Ev> = corpus
        .iter()
        .map(|e| Ev {
            id: e.id,
            created_at: e.created_at,
            kind: e.kind,
        })
        .collect();
    content.extend((0..600).map(|n| {
        let kind = SYNTHETIC_KINDS[usize::try_from(n % 4).unwrap()];
        ev(100_000 + n, second, kind)
    }));
    let pure = drive(
        Walk::new(w, None, 500),
        &FakeRelay::new(&content, 300),
        None,
        &content,
        None,
    );
    assert_eq!(
        (pure.outcome.status, pure.outcome.window),
        (Status::Saturated, w)
    );
    assert_eq!(
        (end.status, end.window.t_from, end.window.t_to),
        (
            Status::Saturated,
            pure.outcome.window.t_from,
            pure.outcome.window.t_to
        )
    );
    assert!(
        end.filter.contains(&format!(
            r#""saturated":[{{"second":{second},"kinds":[]}}]"#
        )),
        "{}",
        end.filter
    );

    // The checked stretches follow each other down from t_to to t_from.
    assert!(checkpoints.len() >= 2, "{checkpoints:?}");
    assert_eq!(checkpoints[0].t_to, w.t_to);
    assert_eq!(checkpoints[checkpoints.len() - 1].t_from, w.t_from);
    for pair in checkpoints.windows(2) {
        assert_eq!(pair[1].t_to, pair[0].t_from);
    }
    let history = tap.history();
    let asked: Vec<&str> = history
        .iter()
        .filter(|f| f.out && f.head().0 == "REQ")
        .map(|f| f.text.as_str())
        .collect();
    assert_eq!(
        asked.iter().filter(|t| asks_ids(t, unknown)).count(),
        checkpoints.len()
    );
    // The first page asks 500; once a page shows the cut, every page asks 300.
    let limits: Vec<&str> = asked
        .iter()
        .filter(|t| !t.contains(r#""ids":"#))
        .filter_map(|t| t.split(r#""limit":"#).nth(1))
        .collect();
    assert!(limits[0].starts_with("500"));
    assert!(
        limits.iter().skip(2).all(|l| l.starts_with("300")),
        "{limits:?}"
    );
}

/// Rule 13 on the wire. A message above the size limit does not end its page: the walk reads past it, covers the window, and
/// the row names the gap, also when nothing else is there. An event with a false signature is placed by the time that it
/// states, and the walk goes on below it. Source of truth: the events that the relay holds.
#[tokio::test(start_paused = true)]
async fn an_event_that_is_not_kept_stands_in_no_way() {
    let mut huge = fixtures::synthetic(1).remove(0);
    huge.id = EventId([0xee; 32]);
    huge.created_at = SYNTHETIC_BASE + 700;
    huge.content = "x".repeat(limits().message_max);
    let mut forged = huge.clone();
    forged.content = String::new();
    let corpus = fixtures::synthetic(1_200);
    let w = Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 1_200,
    };
    let beside: Vec<_> = corpus.iter().cloned().chain([huge.clone()]).collect();
    for (events, kept, gap) in [
        (beside, corpus.len(), true),
        (vec![huge], 0, true),
        (vec![forged], 0, false),
    ] {
        let net = replay(config_replay(events, Vec::new())).await;
        let mut run = spawn_at(Some(net.addr(0)), None);
        assert_eq!(run.open().await.method, Method::Live);
        run.actor.history(w, Class::Paged, SessionId(101), None);
        let (reports, _, end) = walk_to_end(&mut run, SessionId(101), &[]).await;
        let copies = reports
            .iter()
            .filter(|r| matches!(r, Report::Copy { .. }))
            .count();
        assert_eq!(copies, kept);
        assert_eq!((end.status, end.window), (Status::Ok, w));
        assert_eq!(end.unclaimed, None);
        let gapped = end.filter.contains(r#""gap":"message_limit""#);
        assert_eq!(gapped, gap, "{}", end.filter);
    }
}

/// Rule 8: a relay that sends an event every 20 s and never an `EOSE` is never silent for 30 s, and its answer ends all the
/// same, ten minutes after the request; the page before it, which came whole, is covered once its check passes. Source of
/// truth: the frames that the tap sends in place of the relay, and docs/spec/collect.md#req-walk, rule 8.
#[tokio::test(start_paused = true)]
async fn an_answer_without_end_ends() {
    let corpus = fixtures::synthetic(3_000);
    let net = replay(config_replay(corpus.clone(), Vec::new())).await;
    let one = String::from_utf8(corpus[0].to_json()).unwrap();
    let pages = AtomicUsize::new(0);
    let play = Play {
        up: Box::new(move |text| {
            let page = text.starts_with(r#"["REQ""#) && text.contains(r#""until":"#);
            if !page || pages.fetch_add(1, Ordering::SeqCst) != 1 {
                return Up::Pass(text.to_owned());
            }
            let sub = text.split('"').nth(3).unwrap();
            let event = format!(r#"["EVENT","{sub}",{one}]"#);
            let at = (1..=180).map(|n| Duration::from_secs(20 * n));
            Up::Later(at.map(|at| (at, event.clone())).collect())
        }),
        ..Play::pass()
    };
    let tap = Tap::play(net.addr(0), play).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);
    let w = Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 3_000,
    };
    run.actor.history(w, Class::Paged, SessionId(101), None);
    let unknown = EventId([0xee; 32]);
    let (_, checks, end) = walk_to_end(&mut run, SessionId(101), &[unknown]).await;
    let history = tap.history();
    let asked = history.iter().filter(|f| f.out && f.head().0 == "REQ");
    let mut second = asked
        .map(|f| f.text.as_str())
        .filter(|t| t.contains(r#""until":"#));
    let second = second.next_back().unwrap();
    let until = second.split(r#""until":"#).nth(1).unwrap();
    let until: u64 = until.split(',').next().unwrap().parse().unwrap();
    let read = Window {
        t_from: until + 1,
        t_to: w.t_to,
    };
    assert_eq!((end.status, end.window), (Status::Interrupted, read));
    assert_eq!(checks, [read]);
    let took = end.ended_ms - end.started_ms;
    assert!((600_000..630_000).contains(&took), "{took} ms");
}

/// While the walk waits at its spot check, a fetch and a second window wait in the queue: the tap never sees two
/// history requests in flight, nor two history subscriptions open, on the relay. Each request has a subscription id
/// of its own and goes out after the `CLOSE` of the request before (docs/spec/collect.md#req-walk, rule 5): the fetch
/// goes out only after the `CLOSE` of the walk, and the second window after the `CLOSE` of the fetch.
#[tokio::test(start_paused = true)]
async fn one_request_in_flight() {
    let corpus = fixtures::synthetic(2_000);
    let net = replay(config_replay(corpus.clone(), Vec::new())).await;
    let tap = Tap::spawn(net.addr(0), Some(300)).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);

    let w = Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 2_000,
    };
    let fetched: Vec<EventId> = corpus[..3].iter().map(|e| e.id).collect();
    let unknown = EventId([0xee; 32]);
    run.actor.history(w, Class::Paged, SessionId(101), None);
    let mut copies = Vec::new();
    let end = loop {
        match run.next().await {
            Report::Checkpoint { session, .. } => {
                run.actor.fetch(fetched.clone(), SessionId(101));
                run.actor.history(w, Class::Paged, SessionId(102), None);
                run.actor.check(session, vec![unknown]);
            }
            Report::SessionEnd(e) if e.session == SessionId(101) => break e,
            Report::Copy { copy, .. } => copies.push(copy.event().id),
            _ => {}
        }
    };
    assert_eq!((end.status, end.window), (Status::Ok, w));
    let (reports, _, second) = walk_to_end(&mut run, SessionId(102), &[]).await;
    assert_eq!((second.status, second.window), (Status::Ok, w));
    let mut fetched_copies: Vec<EventId> = reports
        .iter()
        .filter_map(|r| match r {
            Report::Copy { copy, .. } if copy.session() == SessionId(101) => Some(copy.event().id),
            _ => None,
        })
        .collect();
    fetched_copies.sort_unstable();
    let mut want = fetched.clone();
    want.sort_unstable();
    assert_eq!(fetched_copies, want);
    // The `CLOSE` of the second walk follows its end row: a few turns of the runtime.
    let ended = |history: &[Frame]| {
        let mut outs = history.iter().filter(|f| f.out).map(Frame::head);
        let last = outs.next_back();
        last.is_some_and(|l| {
            l.0 == "CLOSE" && outs.rev().find(|h| h.0 == "REQ") == Some(("REQ", l.1))
        })
    };
    for _ in 0..1_000 {
        if ended(&tap.history()) {
            break;
        }
        turn().await;
    }

    let history = tap.history();
    assert!(
        ended(&history),
        "the second walk closed its last subscription"
    );
    let outs: Vec<&Frame> = history.iter().filter(|f| f.out).collect();
    let order: Vec<(&str, &str)> = outs.iter().map(|f| f.head()).collect();
    // Each request has a subscription id of its own, and each subscription is closed before the next opens: every
    // `REQ` after the first follows the `CLOSE` of the `REQ` before it.
    let reqs: Vec<usize> = (0..order.len()).filter(|&i| order[i].0 == "REQ").collect();
    let ids: HashSet<&str> = reqs.iter().map(|&i| order[i].1).collect();
    assert_eq!(ids.len(), reqs.len(), "{order:?}");
    for pair in reqs.windows(2) {
        assert_eq!(order[pair[1] - 1], ("CLOSE", order[pair[0]].1), "{order:?}");
    }
    // The walk 101 asks its pages and its check, then the fetch goes out, then the walk 102 asks its pages.
    let text = |i: usize| outs[reqs[i]].text.as_str();
    let page = |i: usize| text(i).contains(r#""since""#);
    let fetch = (0..reqs.len())
        .find(|&i| asks_ids(text(i), fetched[0]))
        .expect("the fetch went out");
    assert!((0..fetch).all(|i| page(i) || asks_ids(text(i), unknown)));
    assert!((0..fetch).any(|i| asks_ids(text(i), unknown)));
    assert!(fetch + 1 < reqs.len() && (fetch + 1..reqs.len()).all(page));
    assert_eq!(tap.most_open(), (1, 1));
}

/// Rule 8 over sockets: a relay that closes at each question of more than 400 s, at each one with one of two seconds in it, and
/// at each question by ids, is read to the end by the sessions of one actor, which go to its history and to its recent window in
/// turn, with one of the two seconds in each. Every event came but those of these seconds, which are named gaps, and a check
/// that gets no answer holds no window back. Source of truth: the corpus.
#[tokio::test(start_paused = true)]
async fn a_relay_that_closes_is_read_to_the_end() {
    let corpus = fixtures::synthetic(2_000);
    let net = replay(config_replay(corpus.clone(), Vec::new())).await;
    let of_window = |from: u64| {
        corpus
            .iter()
            .map(|e| e.created_at)
            .filter(move |at| *at >= from)
    };
    let at = [700, 1_700].map(|n| of_window(SYNTHETIC_BASE + n).min().unwrap());
    let play = Play {
        up: Box::new(move |text| {
            let closes = match times(text) {
                Some((since, until)) => {
                    until - since >= 400 || at.iter().any(|at| (since..=until).contains(at))
                }
                None => text.contains(r#""ids":"#),
            };
            match closes {
                true => Up::Close,
                false => Up::Pass(text.to_owned()),
            }
        }),
        ..Play::pass()
    };
    let tap = Tap::play(net.addr(0), play).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);
    let mut left = [0, 1_000].map(|from| Window {
        t_from: SYNTHETIC_BASE + from,
        t_to: SYNTHETIC_BASE + from + 1_000,
    });
    let (mut came, mut named, mut n) = (HashSet::new(), Vec::new(), 100);
    while let Some(next) = [n % 2, (n + 1) % 2]
        .map(|i| usize::try_from(i).unwrap())
        .into_iter()
        .find(|i| !left[*i].is_empty())
    {
        n += 1;
        assert!(n < 200, "no end: {left:?}");
        let (is_recent, w) = (next == 1, &mut left[next]);
        match is_recent {
            true => (run.actor).recent(*w, Class::Paged, SessionId(n), None, u64::MAX),
            false => run.actor.history(*w, Class::Paged, SessionId(n), None),
        }
        let unknown = EventId([0xee; 32]);
        let (reports, _, end) = walk_to_end(&mut run, SessionId(n), &[unknown]).await;
        // Two of the new connections of the relay come back: one for the pages of the next session, and one for its check, as the
        // pages end with a closed socket. In the product the history wait gives at least so many.
        tokio::time::advance(Duration::from_secs(600)).await;
        came.extend(reports.iter().filter_map(|r| match r {
            Report::Copy { copy, .. } => Some(copy.event().id),
            _ => None,
        }));
        named.extend(end.filter.contains(r#""saturated""#).then_some(end.filter));
        w.t_to = end.window.t_from;
    }
    for e in &corpus {
        let is_named = at.contains(&e.created_at);
        assert_eq!(came.contains(&e.id), !is_named, "{}", e.created_at);
    }
    assert_eq!(named.len(), 2, "{named:?}");
    for at in at {
        let gap = format!(r#""saturated":[{{"second":{at}"#);
        assert!(
            named.iter().any(|filter| filter.contains(&gap)),
            "{at}: {named:?}"
        );
    }
}

/// A relay that writes 1 byte a second: the first `EVENT` of the page takes minutes to arrive, so 30 s after the
/// `REQ` the request closes `interrupted` with the gap where the walk got to, the top of the window. The request
/// holds the reservation of its answer while it is out (docs/spec/flow.md#permits, item 3), and it returns to the
/// pool. Source of truth: the time the replay relay counted the `REQ`.
#[tokio::test(start_paused = true)]
async fn silence_closes_interrupted() {
    let corpus = fixtures::synthetic(10);
    let net = replay(config_replay(
        corpus,
        vec![Hostile::Slow { bytes_per_s: 1 }],
    ))
    .await;
    let mut run = spawn(Some((&net, 0)), None);
    assert_eq!(run.open().await.method, Method::Live);

    let w = Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 10,
    };
    run.actor.history(w, Class::Paged, SessionId(101), None);
    assert_eq!(run.open().await.session, SessionId(101));
    // While the request is out it holds the reservation of its answer: page × 2,500 B.
    for _ in 0..1_000 {
        if net.counters(0).reqs.len() == 2 {
            break;
        }
        turn().await;
    }
    assert_eq!(net.counters(0).reqs.len(), 2);
    assert_eq!(run.pool.in_use(PoolKind::History), 500 * 2_500);
    let end = run.end().await;
    let c = net.counters(0);
    let at = (0..c.reqs.len())
        .find(|&i| c.reqs[i].sub != "live")
        .unwrap();
    assert_eq!(c.reqs[at].sub, "h1");
    assert_eq!(
        (end.status, end.window, end.found, end.pages),
        (
            Status::Interrupted,
            Window {
                t_from: w.t_to,
                t_to: w.t_to
            },
            0,
            0
        )
    );
    assert_eq!(end.ended_ms - run.clock.unix_ms_at(c.requests[at]), 30_000);
    assert_eq!(run.pool.in_use(PoolKind::History), 0);
}

/// A page goes out only with credit and outside a host pause: at credit 0 the walk ends `no_credit`, in a pause
/// `refused`, each before any request, with nothing covered. Source of truth: the `REQ`s the replay relay counts.
#[tokio::test(start_paused = true)]
async fn credit_and_pause_stop_the_next_page() {
    let net = replay(config_replay(fixtures::synthetic(10), Vec::new())).await;
    let mut run = spawn(Some((&net, 0)), None);
    assert_eq!(run.open().await.method, Method::Live);
    let w = Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 10,
    };
    let nothing = Window {
        t_from: w.t_to,
        t_to: w.t_to,
    };

    run.pool.credit().set(0);
    run.actor.history(w, Class::Paged, SessionId(101), None);
    let (_, _, end) = walk_to_end(&mut run, SessionId(101), &[]).await;
    assert_eq!((end.status, end.window), (Status::NoCredit, nothing));

    run.pool.credit().set(common::actor::POOL_BYTES);
    let until_ms = run.clock.unix_ms_at(tokio::time::Instant::now()) + 60_000;
    run.table.pause(
        &run.url,
        Pause {
            until_ms,
            wait_s: 60,
        },
    );
    run.actor.history(w, Class::Paged, SessionId(102), None);
    let (_, _, end) = walk_to_end(&mut run, SessionId(102), &[]).await;
    assert_eq!((end.status, end.window), (Status::Refused, nothing));
    assert_eq!(net.counters(0).reqs.len(), 1, "only the live REQ went out");
}

/// The daily walk (docs/spec/collect.md#recent-walk) asks no page once the requests that its host has left had their
/// answer: it ends `no_credit` at the point reached, after the spot check of what it walked, and its written window holds
/// no event that it did not bring. The relay holds 2,000 events and cuts its pages at 300: with 3 requests left the walk
/// asks 3 pages and one check, with 100 left the whole window, `ok`; with none left it asks nothing. Source of truth:
/// the replay corpus, and the `REQ`s that the tap logged.
#[tokio::test(start_paused = true)]
async fn recent_walk_stops_at_its_pages() {
    let corpus = fixtures::synthetic(2_000);
    let net = replay(config_replay(corpus.clone(), Vec::new())).await;
    let tap = Tap::spawn(net.addr(0), Some(300)).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);
    let w = Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 2_000,
    };
    let unknown = EventId([0xee; 32]);
    let mut before = 0;
    for (session, pages) in [(101, 0), (102, 3), (103, 100)] {
        run.actor
            .recent(w, Class::Paged, SessionId(session), None, pages);
        let (reports, checkpoints, end) =
            walk_to_end(&mut run, SessionId(session), &[unknown]).await;
        let history = tap.history();
        let asked: Vec<&str> = history
            .iter()
            .filter(|f| f.out && f.head().0 == "REQ")
            .skip(before)
            .map(|f| f.text.as_str())
            .collect();
        before += asked.len();
        let paged = asked.iter().filter(|t| !asks_ids(t, unknown)).count();
        assert_eq!(asked.len() - paged, checkpoints.len(), "{pages}");
        let copies: HashSet<EventId> = reports
            .iter()
            .filter_map(|r| match r {
                Report::Copy { copy, .. } => Some(copy.event().id),
                _ => None,
            })
            .collect();
        assert_eq!(end.window.t_to, w.t_to);
        for e in &corpus {
            assert!(!end.window.contains(e.created_at) || copies.contains(&e.id));
        }
        if pages == 100 {
            assert_eq!((end.status, end.window), (Status::Ok, w));
            assert_eq!(copies.len(), corpus.len());
        } else {
            assert_eq!(end.status, Status::NoCredit, "{pages}");
            assert_eq!(paged, usize::try_from(pages).unwrap());
            assert_eq!(end.window.is_empty(), pages == 0);
            assert!(end.window.t_from > w.t_from);
        }
        // The row says that it is a revisit; one that its pages cut asks no more than it covers.
        let since = if pages == 3 {
            end.window.t_from
        } else {
            w.t_from
        };
        let asked = format!(r#""since":{since},"until":{}"#, w.t_to - 1);
        assert!(end.filter.contains(&asked), "{pages}: {}", end.filter);
        assert!(end.filter.contains(r#""revisit":true"#), "{}", end.filter);
    }
    run.actor.history(w, Class::Paged, SessionId(104), None);
    let (_, _, end) = walk_to_end(&mut run, SessionId(104), &[]).await;
    assert_eq!(end.status, Status::Ok);
    assert!(!end.filter.contains("revisit"), "{}", end.filter);
}

/// Property: a walk of joined kinds says at its end how far down it read, whatever ended the walk: every event from `read` up
/// came. It is never the second it began at when a page came, and it claims no window. The relay holds 200 events and gives
/// 10 a page; the end comes at the sixth request. Source of truth: the replay corpus.
#[tokio::test(start_paused = true)]
async fn a_walk_of_joined_kinds_says_how_far_it_read() {
    let corpus = fixtures::synthetic(200);
    let w = Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 200,
    };
    let policy = KindPolicy::new(&[], Level::Full).unwrap();
    let list = LiveLists::of(&policy, SYNTHETIC_KINDS.map(Kind)).unwrap();
    for (cause, status) in [
        ("closed", Status::Interrupted),
        ("socket", Status::Interrupted),
        ("silence", Status::Interrupted),
        ("rate", Status::Refused),
        ("stop", Status::Interrupted),
        ("credit", Status::NoCredit),
        ("pages", Status::NoCredit),
        ("none", Status::Ok),
    ] {
        let net = replay(config_replay(corpus.clone(), Vec::new())).await;
        let sixth = Arc::new(tokio::sync::Notify::new());
        let (n, at_sixth) = (AtomicUsize::new(0), Arc::clone(&sixth));
        let play = Play {
            up: Box::new(move |text| {
                if !text.starts_with(r#"["REQ""#) || text.contains(r#""live""#) {
                    return Up::Pass(text.to_owned());
                }
                let ends = n.fetch_add(1, Ordering::SeqCst) == 5;
                if ends {
                    at_sixth.notify_one();
                }
                let sub = text.split('"').nth(3).unwrap();
                match cause {
                    "closed" if ends => {
                        Up::Answer(format!(r#"["CLOSED","{sub}","error: no more"]"#))
                    }
                    "rate" if ends => {
                        Up::Answer(format!(r#"["CLOSED","{sub}","rate-limited: slow down"]"#))
                    }
                    "socket" if ends => Up::Close,
                    "silence" | "stop" if ends => Up::Later(Vec::new()),
                    _ => Up::Pass(lower_limit(text, 10)),
                }
            }),
            ..Play::pass()
        };
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_at(Some(tap.addr), None);
        assert_eq!(run.open().await.method, Method::Live);
        let kinds = HistoryAsks::joined(&list.known, &[]).unwrap();
        let pages = if cause == "pages" { 5 } else { 1_000 };
        run.actor.joined(w, SessionId(101), (kinds, 7), pages);
        let mut copies = HashSet::new();
        let end = loop {
            let report = tokio::select! {
                report = run.next() => report,
                () = sixth.notified() => {
                    match cause {
                        "stop" => run.actor.stop(bigbrotr_net::actor::Stop::Clean),
                        "credit" => { run.pool.credit().set(0); },
                        _ => {}
                    }
                    continue;
                }
            };
            match report {
                Report::Copy { copy, .. } => drop(copies.insert(copy.event().id)),
                Report::SessionEnd(e) if e.session == SessionId(101) => break e,
                Report::Checkpoint { .. } => {
                    panic!("{cause}: a check of a walk that claims nothing")
                }
                _ => {}
            }
        };
        assert!(end.window.is_empty() && end.unclaimed.is_none(), "{cause}");
        let since = format!(r#""since":{},"#, w.t_from);
        let claims = end.filter.contains(r#""until""#) || !end.filter.contains(&since);
        assert!(!claims, "{cause}: {}", end.filter);
        let read = end.read.unwrap();
        assert_eq!(end.status, status, "{cause}: {}", end.filter);
        assert_eq!(read == w.t_from, cause == "none", "{cause}: {read}");
        assert!(read < w.t_to - 30, "{cause}: {read}");
        for e in corpus.iter().filter(|e| e.created_at >= read) {
            assert!(
                copies.contains(&e.id),
                "{cause}: {} from {read}",
                e.created_at
            );
        }
    }
}

/// The `COUNT` of a daily walk (docs/spec/collect.md#recent-walk) gives the number of the relay, also one that lies, and
/// no count for each other answer: a number that is not whole, below 0 or a text, a `CLOSED`, a `NOTICE`, silence, a
/// closed socket. A relay that refuses it for its rate gives no result, as the pause of its host began, and in that
/// pause no `COUNT` goes out. After each other one the actor goes on: a walk of the same window brings its events,
/// and its session counts the messages of the `COUNT`. Source of truth: the replay corpus, and the frames of the tap.
#[tokio::test(start_paused = true)]
async fn count_of_a_window() {
    let corpus = fixtures::synthetic(40);
    let w = Window {
        t_from: SYNTHETIC_BASE + 5,
        t_to: SYNTHETIC_BASE + 25,
    };
    let held = corpus.iter().filter(|e| w.contains(e.created_at)).count();
    let net = replay(config_replay(corpus, Vec::new())).await;
    let count = |n: &str| Some(vec![format!(r#"["COUNT","SUB",{{"count":{n}}}]"#)]);
    let refusal = r#"["CLOSED","SUB","rate-limited: slow down"]"#;
    for (answer, want) in [
        (None, Ok(Some(u64::try_from(held).unwrap()))),
        (count("18446744073709551615"), Ok(Some(u64::MAX))),
        (count("1.5"), Ok(None)),
        (count("-1"), Ok(None)),
        (count(r#""20""#), Ok(None)),
        (Some(vec![r#"["COUNT","SUB",{}]"#.to_owned()]), Ok(None)),
        (
            Some(vec![r#"["CLOSED","SUB","unsupported: COUNT"]"#.to_owned()]),
            Ok(None),
        ),
        (
            Some(vec![r#"["NOTICE","ERROR: unknown cmd"]"#.to_owned()]),
            Ok(None),
        ),
        (Some(vec!["silent".to_owned()]), Ok(None)),
        (Some(vec!["close".to_owned()]), Ok(None)),
        (Some(vec![refusal.to_owned()]), Err(())),
    ] {
        let case = format!("{answer:?}");
        let mut play = Play::pass();
        play.up = Box::new(move |text| {
            let answer = answer.as_deref().and_then(<[String]>::first);
            match answer.map(String::as_str) {
                Some(answer) if text.starts_with(r#"["COUNT""#) => match answer {
                    "silent" => Up::Later(Vec::new()),
                    "close" => Up::Close,
                    answer => Up::Answer(answer.replace("SUB", text.split('"').nth(3).unwrap())),
                },
                _ => Up::Pass(text.to_owned()),
            }
        });
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_at(Some(tap.addr), None);
        assert_eq!(run.open().await.method, Method::Live);
        assert_eq!(run.actor.count(w).await.map_err(|_| ()), want, "{case}");
        let counts = || {
            let log = tap.history();
            log.iter()
                .filter(|f| f.out && f.head().0 == "COUNT")
                .count()
        };
        assert_eq!(counts(), 1, "{case}");
        if want.is_err() {
            assert!(run.actor.count(w).await.is_err());
            assert_eq!(counts(), 1, "none goes out in the pause of the host");
            continue;
        }
        run.actor.recent(w, Class::Paged, SessionId(101), None, 10);
        let (reports, _, end) = walk_to_end(&mut run, SessionId(101), &[]).await;
        assert_eq!((end.status, end.window), (Status::Ok, w), "{case}");
        let copies = reports.iter().filter(|r| matches!(r, Report::Copy { .. }));
        assert_eq!(copies.count(), held, "{case}");
        let got = tap.history().iter().filter(|f| !f.out).count();
        assert_eq!(end.messages, u64::try_from(got).unwrap(), "{case}");
    }
}

/// A spot check whose id the relay serves by id: the body comes as a copy of the session, and the walk ends
/// `inconsistent`, covering nothing. Source of truth: the replay corpus, which serves every id it holds.
#[tokio::test(start_paused = true)]
async fn check_served_is_inconsistent() {
    let corpus = fixtures::synthetic(10);
    let net = replay(config_replay(corpus.clone(), Vec::new())).await;
    let mut run = spawn(Some((&net, 0)), None);
    assert_eq!(run.open().await.method, Method::Live);
    let w = Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 10,
    };
    run.actor.history(w, Class::Paged, SessionId(101), None);
    let held = corpus[3].id;
    let (reports, checkpoints, end) = walk_to_end(&mut run, SessionId(101), &[held]).await;
    assert_eq!(checkpoints, [w]);
    assert_eq!(
        (end.status, end.window),
        (
            Status::Inconsistent,
            Window {
                t_from: w.t_to,
                t_to: w.t_to
            }
        )
    );
    let ids: Vec<EventId> = reports
        .iter()
        .filter_map(|r| match r {
            Report::Copy { copy, .. } => Some(copy.event().id),
            _ => None,
        })
        .collect();
    // Every event of the page once, then the served id of the check.
    assert_eq!(ids.len(), corpus.len() + 1);
    assert_eq!(ids.last(), Some(&held));
}

/// Hostile and race: a relay that follows NIP-01 pushes new events on the walk's open subscription after its
/// `EOSE`, until it reads the next request. The tap publishes them on the replay relay when the actor sends its first
/// frame after the first page, before the relay reads that frame: 20 events of the stretch that the first page read,
/// above the boundary second, and 5 events of the boundary second, which the next page asks again. Each request has
/// its own subscription id, so the pushes are frames of an earlier subscription: the walk ends `ok` over its window
/// with no event out of filter, and its pages hold every event of the window that the relay held when the page was
/// asked. Sources of truth: the replay corpus and the published events, the request log of the replay relay, and the
/// tap's log of the pushes.
#[tokio::test(start_paused = true)]
async fn pushed_between_pages() {
    const CUT: usize = 300;
    let corpus = fixtures::synthetic(2_000);
    let net = Arc::new(replay(config_replay(corpus.clone(), Vec::new())).await);
    // The first page holds the newest `CUT` events; its oldest second is the boundary that the next page asks again.
    let mut seconds: Vec<u64> = corpus.iter().map(|e| e.created_at).collect();
    seconds.sort_unstable_by(|a, b| b.cmp(a));
    let boundary = seconds[CUT - 1];
    let above = fixtures::synthetic_at(20, boundary + 1);
    let at: Vec<bigbrotr_core::Event> = (0..5)
        .map(|n| fixtures::sized_at(200 + n, boundary))
        .collect();
    let w = bigbrotr_core::Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 2_000,
    };
    assert!(above.iter().all(|e| e.created_at < w.t_to));
    let held: HashSet<EventId> = corpus.iter().map(|e| e.id).collect();
    assert!(above.iter().chain(&at).all(|e| !held.contains(&e.id)));

    let frames = AtomicUsize::new(0);
    let publish = net.clone();
    let pushed: Vec<bigbrotr_core::Event> = above.iter().chain(&at).cloned().collect();
    let play = Play {
        up: Box::new(move |text| {
            // The first history frame is the first page; the actor sends the next one after its `EOSE`.
            if !text.contains(r#""live""#) && frames.fetch_add(1, Ordering::SeqCst) == 1 {
                for e in &pushed {
                    publish.publish(0, e.clone());
                }
            }
            Up::Pass(lower_limit(text, u64::try_from(CUT).unwrap()))
        }),
        ..Play::pass()
    };
    let tap = Tap::play(net.addr(0), play).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);

    // The pages come in real time: a free clock passes the silence limit in the middle of one.
    let _clock = hold_clock();
    run.actor.history(w, Class::Paged, SessionId(101), None);
    let (reports, _, end) = walk_to_end(&mut run, SessionId(101), &[]).await;
    assert_eq!(
        (end.status, end.window),
        (Status::Ok, w),
        "{:?}",
        end.rejected
    );
    assert_eq!(end.rejected.get("out_of_filter"), None);
    let copies: HashSet<EventId> = reports
        .iter()
        .filter_map(|r| match r {
            Report::Copy { copy, .. } if copy.session() == SessionId(101) => Some(copy.event().id),
            _ => None,
        })
        .collect();
    assert!(held.iter().all(|id| copies.contains(id)));
    assert!(at.iter().all(|e| copies.contains(&e.id)));
    // The events above the boundary came after the walk read their stretch: they are no copy of the walk.
    assert!(above.iter().all(|e| !copies.contains(&e.id)));

    // The relay pushed them on the first page's subscription, after its `EOSE`.
    let history = tap.history();
    let first = history.iter().find(|f| f.out).unwrap().head().1.to_owned();
    let eose = history
        .iter()
        .position(|f| !f.out && f.head() == ("EOSE", first.as_str()))
        .unwrap();
    let late = history[eose..]
        .iter()
        .filter(|f| !f.out && f.head() == ("EVENT", first.as_str()))
        .count();
    assert_eq!(late, above.len() + at.len());
    // Each history request of the relay's log has its own subscription id.
    let reqs: Vec<String> = net
        .counters(0)
        .reqs
        .into_iter()
        .map(|r| r.sub)
        .filter(|s| s != "live")
        .collect();
    assert!(reqs.len() > 2);
    assert_eq!(reqs.iter().collect::<HashSet<_>>().len(), reqs.len());
}

/// Hostile: a relay that never answers the page `REQ` and sends other frames every 5 s for 10 minutes, more
/// often than the 30 s silence limit: a `NOTICE` that refuses nothing, an `OK`, an `EVENT` and an `EOSE` of another
/// subscription. None answers the request, so none moves its deadline: the request ends 30 s after it went out, as a
/// NIP-77 session, and the walk ends `interrupted` with nothing covered. Source of truth: the tokio clock when the tap
/// got the `REQ`, and the tap's log of the frames it sent in that time.
#[tokio::test(start_paused = true)]
async fn other_frames_do_not_hold_a_page() {
    let corpus = fixtures::synthetic(10);
    let net = replay(config_replay(corpus.clone(), Vec::new())).await;
    let event = String::from_utf8(corpus[0].to_json()).unwrap();
    let (play, asked) = Play::unanswered(&event, Duration::from_secs(5), Duration::from_secs(600));
    let tap = Tap::play(net.addr(0), play).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);

    run.actor.history(TEN, Class::Paged, SessionId(101), None);
    let (reports, _, end) = walk_to_end(&mut run, SessionId(101), &[]).await;
    let sent = asked.lock().unwrap().expect("the page went out");
    assert_eq!(end.ended_ms - run.clock.unix_ms_at(sent), 30_000);
    assert_eq!(
        (end.status, end.window, end.found),
        (Status::Interrupted, nothing(TEN), 0)
    );
    assert!(reports.iter().all(|r| !matches!(r, Report::Copy { .. })));
    // The frames at 5 to 25 s came before the end: they kept the socket busy, not the request open.
    let chatter = tap.history().iter().filter(|f| !f.out).count();
    assert!(chatter >= 5, "{chatter}");
}

/// Race: `stop` at a page boundary, while the walk's subscription is open after its `EOSE` and the walk waits at its
/// checkpoint. Nothing goes out after the stop: no `CLOSE` of the open subscription and no next request
/// (docs/spec/collect.md#start-stop-crash: the socket closes with no `CLOSE`). Source of truth: the tap's log of the
/// actor's frames.
#[tokio::test(start_paused = true)]
async fn stop_at_a_page_boundary() {
    let net = replay(config_replay(fixtures::synthetic(10), Vec::new())).await;
    let tap = Tap::spawn(net.addr(0), None).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);
    run.actor.history(TEN, Class::Paged, SessionId(101), None);
    while !matches!(run.next().await, Report::Checkpoint { .. }) {}
    let before = tap.history().iter().filter(|f| f.out).count();
    let _ = run.stop(bigbrotr_net::actor::Stop::Clean).await;
    for _ in 0..1_000 {
        turn().await;
    }
    let history = tap.history();
    let outs: Vec<(&str, &str)> = history.iter().filter(|f| f.out).map(Frame::head).collect();
    assert_eq!(outs.len(), before, "{outs:?}");
    // The last frame is the last page, whose `EOSE` left its subscription open.
    let last = outs[outs.len() - 1];
    assert_eq!(last.0, "REQ");
    assert!(
        history
            .iter()
            .any(|f| !f.out && f.head() == ("EOSE", last.1))
    );
}

/// Restricted: collect does not read its reports for 60 s, twice the silence limit, while the last copy of a page waits
/// for room in the report channel (64 places). The relay sends the page's `EOSE` 70 s after the `REQ`, 10 s after
/// collect reads again. A wait of our own chain is no silence of the relay (docs/spec/collect.md#req-walk, rule 7): the
/// page ends with its `EOSE`, and the walk ends `ok` over its window. Source of truth: the test's own paused clock,
/// which only `advance` moves past the blocked report, and the 64 reports that the channel holds while the copy waits.
#[tokio::test(start_paused = true)]
async fn blocked_report_is_no_silence() {
    // One copy per place of the channel, and one more that waits for room.
    let corpus = fixtures::synthetic(65);
    let net = replay(config_replay(corpus.clone(), Vec::new())).await;
    let events: Vec<String> = corpus
        .iter()
        .map(|e| String::from_utf8(e.to_json()).unwrap())
        .collect();
    let first = AtomicUsize::new(0);
    let play = Play {
        up: Box::new(move |text| {
            let history = text.starts_with(r#"["REQ""#) && !text.contains(r#""live""#);
            if !history || first.fetch_add(1, Ordering::SeqCst) > 0 {
                return Up::Pass(text.to_owned());
            }
            let sub = text.split('"').nth(3).unwrap();
            let mut answer: Vec<(Duration, String)> = events
                .iter()
                .map(|e| (Duration::ZERO, format!(r#"["EVENT","{sub}",{e}]"#)))
                .collect();
            answer.push((Duration::from_secs(70), format!(r#"["EOSE","{sub}"]"#)));
            Up::Later(answer)
        }),
        ..Play::pass()
    };
    let tap = Tap::play(net.addr(0), play).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);
    let w = bigbrotr_core::Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 65,
    };
    run.actor.history(w, Class::Paged, SessionId(101), None);
    assert_eq!(run.open().await.session, SessionId(101));
    // The channel fills with 64 copies; the 65th waits for room.
    for _ in 0..10_000 {
        if run.reports.len() == 64 {
            break;
        }
        turn().await;
    }
    assert_eq!(run.reports.len(), 64);
    tokio::time::advance(Duration::from_secs(60)).await;
    let (reports, _, end) = walk_to_end(&mut run, SessionId(101), &[]).await;
    assert_eq!((end.status, end.window), (Status::Ok, w));
    let copies: HashSet<EventId> = reports
        .iter()
        .filter_map(|r| match r {
            Report::Copy { copy, .. } => Some(copy.event().id),
            _ => None,
        })
        .collect();
    assert!(corpus.iter().all(|e| copies.contains(&e.id)));
}

/// Yields until the replay relay has counted `n` `REQ`s: a frame on loopback takes a few turns of the runtime.
async fn until_reqs(net: &bigbrotr_replay::Handle, n: usize) {
    for _ in 0..1_000 {
        if net.counters(0).reqs.len() >= n {
            return;
        }
        turn().await;
    }
    panic!("the relay has fewer than {n} REQs");
}

/// The window of `fixtures::synthetic(10)`.
const TEN: Window = Window {
    t_from: SYNTHETIC_BASE,
    t_to: SYNTHETIC_BASE + 10,
};

/// The reports of the history session 101 up to its end, with its copies and their permits apart. At each checkpoint
/// the credit is set to `credit` (`None`: as it is), then the check asks `check`.
async fn walk_101(
    run: &mut Run,
    credit: Option<u64>,
    check: &[EventId],
) -> (
    Vec<(EventId, bigbrotr_core::permit::Permit)>,
    Vec<Window>,
    bigbrotr_net::actor::SessionEnd,
) {
    let mut copies = Vec::new();
    let mut checkpoints = Vec::new();
    loop {
        match run.next().await {
            Report::Checkpoint {
                session, stretch, ..
            } => {
                if let Some(credit) = credit {
                    run.pool.credit().set(credit);
                }
                checkpoints.push(stretch);
                run.actor.check(session, check.to_vec());
            }
            Report::SessionEnd(e) if e.session == SessionId(101) => {
                return (copies, checkpoints, e);
            }
            Report::Copy { copy, permit } => {
                assert_eq!(copy.session(), SessionId(101));
                copies.push((copy.event().id, permit));
            }
            _ => {}
        }
    }
}

/// The ids of `copies`, sorted.
fn sorted<T>(copies: &[(EventId, T)]) -> Vec<EventId> {
    let mut ids: Vec<EventId> = copies.iter().map(|c| c.0).collect();
    ids.sort_unstable();
    ids
}

fn ids_of(corpus: &[bigbrotr_core::Event]) -> Vec<EventId> {
    let mut ids: Vec<EventId> = corpus.iter().map(|e| e.id).collect();
    ids.sort_unstable();
    ids
}

/// A spot check takes its permit from the reservation of its session and goes out at credit 0
/// (docs/spec/collect.md#spot-checks). The credit drops to 0 while the walk waits at its checkpoint: the check goes
/// out, its `EOSE` is read out of the reservation of the last page, the walk ends `ok` over its window, and the
/// history pool returns to 0. Source of truth: the tap's log of the check and its answer; the replay corpus.
#[tokio::test(start_paused = true)]
async fn check_at_credit_zero() {
    let corpus = fixtures::synthetic(10);
    let net = replay(config_replay(corpus.clone(), Vec::new())).await;
    let tap = Tap::spawn(net.addr(0), None).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);

    let unknown = EventId([0xee; 32]);
    run.actor.history(TEN, Class::Paged, SessionId(101), None);
    let (copies, checkpoints, end) = walk_101(&mut run, Some(0), &[unknown]).await;
    assert_eq!(checkpoints, [TEN]);
    assert_eq!((end.status, end.window), (Status::Ok, TEN));
    assert_eq!(sorted(&copies), ids_of(&corpus));
    let history = tap.history();
    let check = history
        .iter()
        .position(|f| f.out && asks_ids(&f.text, unknown))
        .expect("the check went out");
    let sub = history[check].head().1;
    assert!(
        history[check..]
            .iter()
            .any(|f| !f.out && f.head() == ("EOSE", sub)),
        "its answer came"
    );
    drop(copies);
    assert_eq!(run.pool.in_use(PoolKind::History), 0);
}

/// Property: collect gets what came of each id of the check of a walk (`Report::Checked`), before the walk goes on or
/// ends. A normal relay serves the one that it holds and not the other: the walk ends `inconsistent`. Hostile: the
/// request is answered with a `CLOSED`, for a login or another one, or with nothing: both ids are not checkable, none
/// counts as passed, and the walk covers its window all the same, as a relay that never answers a question by ids would
/// else be asked its pages for ever. A walk whose check asks no id gives none. Source of truth: docs/spec/collect.md#spot-checks ("Not checkable", the table of what each check
/// writes); the corpus and the answers of the tap.
#[tokio::test(start_paused = true)]
async fn check_says_what_came_of_each_id() {
    let corpus = fixtures::synthetic(10);
    let (held, unknown) = (corpus[0].id, EventId([0xee; 32]));
    let nothing = nothing(TEN);
    let cases = [
        (None, Status::Inconsistent, nothing),
        (Some("auth-required: members only"), Status::Ok, TEN),
        (Some("error: internal"), Status::Ok, TEN),
        (Some(""), Status::Ok, TEN),
    ];
    for (closed, status, window) in cases {
        let net = replay(config_replay(corpus.clone(), Vec::new())).await;
        let play = Play {
            up: Box::new(move |text| match closed {
                Some(why) if text.contains(r#""ids":["#) => {
                    let sub = text.split('"').nth(3).unwrap();
                    if why.is_empty() {
                        Up::Later(Vec::new())
                    } else {
                        Up::Answer(format!(r#"["CLOSED","{sub}","{why}"]"#))
                    }
                }
                _ => Up::Pass(text.to_owned()),
            }),
            ..Play::pass()
        };
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_at(Some(tap.addr), None);
        assert_eq!(run.open().await.method, Method::Live);
        run.actor.history(TEN, Class::Paged, SessionId(101), None);
        let (reports, _, end) = walk_to_end(&mut run, SessionId(101), &[held, unknown]).await;
        assert_eq!((end.status, end.window), (status, window), "{closed:?}");
        let came: Vec<_> = reports
            .iter()
            .filter_map(|r| match r {
                Report::Checked { session, ids, .. } => {
                    let ids: Vec<_> = ids.iter().map(|c| (c.id, c.outcome)).collect();
                    Some((*session, ids))
                }
                _ => None,
            })
            .collect();
        let want = match closed {
            None => [IdOutcome::Served, IdOutcome::NotServed],
            Some(_) => [IdOutcome::NotCheckable; 2],
        };
        let want: Vec<_> = [held, unknown].into_iter().zip(want).collect();
        assert_eq!(came, [(SessionId(101), want)], "{closed:?}");
    }

    let net = replay(config_replay(corpus.clone(), Vec::new())).await;
    let mut run = spawn_at(Some(net.addr(0)), None);
    assert_eq!(run.open().await.method, Method::Live);
    run.actor.history(TEN, Class::Paged, SessionId(101), None);
    let (reports, _, end) = walk_to_end(&mut run, SessionId(101), &[]).await;
    assert_eq!((end.status, end.window), (Status::Ok, TEN));
    assert!(!reports.iter().any(|r| matches!(r, Report::Checked { .. })));
}

/// Property: a copy that the walk drops gives its permit back at once. Rule 2 asks the oldest second of the
/// first page again, so the relay sends its events twice; each second copy is `Seen` and goes nowhere. With every
/// copy of the session held, the history pool holds exactly their bytes once the session ends: the reservation went
/// back, and so did the permit of the dropped copy. Source of truth: the tap's log of the `EVENT`s the relay sent;
/// the permits of the copies, each the size of its message.
#[tokio::test(start_paused = true)]
async fn seen_copy_gives_its_permit_back() {
    let corpus = fixtures::synthetic(10);
    let net = replay(config_replay(corpus.clone(), Vec::new())).await;
    let tap = Tap::spawn(net.addr(0), None).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);

    run.actor.history(TEN, Class::Paged, SessionId(101), None);
    let (copies, _, end) = walk_101(&mut run, None, &[]).await;
    assert_eq!((end.status, end.window), (Status::Ok, TEN));
    assert_eq!(sorted(&copies), ids_of(&corpus));
    let sent = tap
        .history()
        .iter()
        .filter(|f| !f.out && f.head().0 == "EVENT")
        .count();
    let oldest = corpus.iter().map(|e| e.created_at).min().unwrap();
    let twice = corpus.iter().filter(|e| e.created_at == oldest).count();
    assert_eq!(sent, corpus.len() + twice, "the oldest second twice");
    let held: u64 = copies.iter().map(|(_, p)| p.bytes()).sum();
    assert_eq!(run.pool.in_use(PoolKind::History), held);
    drop(copies);
    assert_eq!(run.pool.in_use(PoolKind::History), 0);
}

/// A relay that writes 2,000 B a second, and the credit set to 0 once the page `REQ` is out. The page is read in full
/// out of its reservation; the next page cannot go out, so the stretch walked gets its check at credit 0, and the walk
/// ends `no_credit` with that stretch: every second above the oldest `created_at` of the page (rule 2 asks that second
/// again). The history pool returns to 0. Source of truth: the replay corpus and the `REQ`s that the relay counts.
#[tokio::test(start_paused = true)]
async fn page_at_credit_drop() {
    let corpus = fixtures::synthetic(10);
    let net = replay(config_replay(
        corpus.clone(),
        vec![Hostile::Slow { bytes_per_s: 2_000 }],
    ))
    .await;
    let mut run = spawn(Some((&net, 0)), None);
    assert_eq!(run.open().await.method, Method::Live);

    let unknown = EventId([0xee; 32]);
    run.actor.history(TEN, Class::Paged, SessionId(101), None);
    assert_eq!(run.open().await.session, SessionId(101));
    until_reqs(&net, 2).await;
    run.pool.credit().set(0);
    let (copies, checkpoints, end) = walk_101(&mut run, None, &[unknown]).await;

    assert_eq!(sorted(&copies), ids_of(&corpus), "every event of the page");
    let oldest = corpus.iter().map(|e| e.created_at).min().unwrap();
    let walked = Window {
        t_from: oldest + 1,
        t_to: TEN.t_to,
    };
    assert_eq!(checkpoints, [walked]);
    assert_eq!((end.status, end.window), (Status::NoCredit, walked));
    let reqs = net.counters(0).reqs;
    assert_eq!(reqs.len(), 3, "live, the page, the check: no second page");
    assert_eq!(reqs[2].filters[0].ids, Some(vec![unknown]));
    drop(copies);
    assert_eq!(run.pool.in_use(PoolKind::History), 0);
}

/// Hostile: the spot check at credit 0 is answered with the body of the asked id under a broken signature. The body
/// is read out of the reservation, fails verification, and so is no served id (docs/spec/collect.md#spot-checks):
/// the check passes, the walk ends `ok`, the bad body is counted and gives its bytes back. Source of truth: the
/// forged frame that the tap sends in place of the relay.
#[tokio::test(start_paused = true)]
async fn check_bad_body_at_credit_zero() {
    let corpus = fixtures::synthetic(10);
    let net = replay(config_replay(corpus.clone(), Vec::new())).await;
    let mut forged = corpus[3].clone();
    forged.sig[0] ^= 1;
    let forged = String::from_utf8(forged.to_json()).unwrap();
    let play = Play {
        up: Box::new(move |text| {
            if text.starts_with(r#"["REQ""#) && text.contains(r#""ids":["#) {
                let sub = text.split('"').nth(3).unwrap();
                Up::Later(vec![
                    (Duration::ZERO, format!(r#"["EVENT","{sub}",{forged}]"#)),
                    (Duration::ZERO, format!(r#"["EOSE","{sub}"]"#)),
                ])
            } else {
                Up::Pass(text.to_owned())
            }
        }),
        ..Play::pass()
    };
    let tap = Tap::play(net.addr(0), play).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);

    run.actor.history(TEN, Class::Paged, SessionId(101), None);
    let (copies, _, end) = walk_101(&mut run, Some(0), &[corpus[3].id]).await;
    assert_eq!((end.status, end.window), (Status::Ok, TEN));
    assert_eq!(end.rejected.get("bad_sig"), Some(&1));
    assert_eq!(
        sorted(&copies),
        ids_of(&corpus),
        "the forged body is no copy"
    );
    drop(copies);
    assert_eq!(run.pool.in_use(PoolKind::History), 0);
}

/// Race: the actor stops while the page is in flight at credit 0, after its first copy. Every permit split out of the
/// reservation travels with its copy, and the rest of the reservation goes back when the walk ends: once the
/// copies drop, the history pool is at 0. Source of truth: the pool's own count.
#[tokio::test(start_paused = true)]
async fn stop_during_page_at_credit_zero() {
    let corpus = fixtures::synthetic(10);
    let net = replay(config_replay(
        corpus.clone(),
        vec![Hostile::Slow { bytes_per_s: 2_000 }],
    ))
    .await;
    let mut run = spawn(Some((&net, 0)), None);
    assert_eq!(run.open().await.method, Method::Live);
    run.actor.history(TEN, Class::Paged, SessionId(101), None);
    assert_eq!(run.open().await.session, SessionId(101));
    until_reqs(&net, 2).await;
    run.pool.credit().set(0);
    let first = loop {
        if let Report::Copy { permit, .. } = run.next().await {
            break permit;
        }
    };
    assert!(run.pool.in_use(PoolKind::History) > first.bytes());
    let pool = run.pool.clone();
    let rest = run.stop(bigbrotr_net::actor::Stop::Clean).await;
    let copies = rest
        .iter()
        .filter(|r| matches!(r, Report::Copy { .. }))
        .count();
    assert!(copies + 1 < corpus.len(), "the stop came in the middle");
    drop((first, rest));
    assert_eq!(pool.in_use(PoolKind::History), 0);
}

/// Restricted: a page larger than its reservation at credit 0 (docs/spec/flow.md#permits, item 3). A history pool of
/// 2,000 B holds the reservation of the page, which covers about 5 of its 10 events. Past it the actor needs a
/// top-up, and at credit 0 none comes: the walk does not wait for credit, it ends `no_credit` at the point reached
/// (docs/spec/collect.md#scheduler, "Budget"). No check passed, so it covers nothing, and no request goes out after
/// the page. The history pool holds only the bytes of the copies read, and returns to 0 when they drop. Source of
/// truth: the pool's own count and the `REQ`s that the relay counts.
#[tokio::test(start_paused = true)]
async fn page_past_reservation_ends_no_credit() {
    const CAP: u64 = 2_000;
    let corpus = fixtures::synthetic(10);
    let net = replay(config_replay(corpus.clone(), Vec::new())).await;
    let pool = Pool::new(common::actor::POOL_BYTES, CAP, common::actor::POOL_BYTES);
    pool.credit().set(CAP);
    let mut run = spawn_with(net.addr(0), pool, Arc::new(Counter::default()));
    assert_eq!(run.open().await.method, Method::Live);
    run.actor.history(TEN, Class::Paged, SessionId(101), None);
    assert_eq!(run.open().await.session, SessionId(101));
    until_reqs(&net, 2).await;
    run.pool.credit().set(0);

    let (copies, checkpoints, end) = walk_101(&mut run, None, &[]).await;
    assert_eq!((end.status, end.window), (Status::NoCredit, nothing(TEN)));
    assert!(checkpoints.is_empty());
    assert!(
        !copies.is_empty() && copies.len() < corpus.len(),
        "{}",
        copies.len()
    );
    let bytes: u64 = copies.iter().map(|c| c.1.bytes()).sum();
    assert!(bytes <= CAP);
    assert_eq!(
        run.pool.in_use(PoolKind::History),
        bytes,
        "only the copies read hold bytes"
    );
    assert_eq!(net.counters(0).reqs.len(), 2, "live and the page");
    drop(copies);
    assert_eq!(run.pool.in_use(PoolKind::History), 0);
}

/// `[t_to, t_to)`: a session that covers nothing of `w`.
fn nothing(w: Window) -> Window {
    Window {
        t_from: w.t_to,
        t_to: w.t_to,
    }
}

/// Restricted: an honest page of events larger than its estimate uses up its reservation at credit > 0, with
/// top-ups; then the credit drops to 0 at the checkpoint. No reservation is left, and the pool, smaller than one event of
/// 2,500 B, has no room for a permit of the check, so the check waits for none and does not go out
/// (docs/spec/collect.md#spot-checks): the walk ends `no_credit` at its last passed check, here with nothing covered, and
/// does not stay open for as long as the credit is 0. Window
/// `[base + 1, base + 10)` of `fixtures::synthetic(10)`: the last page asks the oldest second again (rule 2), whose 3
/// events are larger than the history pool of 500 B. Source of truth: the corpus sizes, the replay corpus, and the
/// `REQ`s that the relay counts.
#[tokio::test(start_paused = true)]
async fn check_after_spent_reservation() {
    const CAP: u64 = 500;
    let corpus = fixtures::synthetic(10);
    let oldest = corpus.iter().map(|e| e.created_at).min().unwrap();
    let last_page: usize = corpus
        .iter()
        .filter(|e| e.created_at == oldest)
        .map(|e| e.to_json().len())
        .sum();
    assert!(
        u64::try_from(last_page).unwrap() > CAP,
        "the last page spends its reservation"
    );
    let w = Window {
        t_from: oldest,
        t_to: TEN.t_to,
    };
    let net = replay(config_replay(corpus.clone(), Vec::new())).await;
    let pool = Pool::new(common::actor::POOL_BYTES, CAP, common::actor::POOL_BYTES);
    pool.credit().set(CAP);
    let mut run = spawn_with(net.addr(0), pool, Arc::new(Counter::default()));
    assert_eq!(run.open().await.method, Method::Live);
    run.actor.history(w, Class::Paged, SessionId(101), None);
    let unknown = EventId([0xee; 32]);
    let mut ids = Vec::new();
    let end = loop {
        match run.next().await {
            // Each copy drops at once, as an acknowledged epoch frees it: the next top-up finds room.
            Report::Copy { copy, .. } => ids.push(copy.event().id),
            Report::Checkpoint { session, .. } => {
                run.pool.credit().set(0);
                run.actor.check(session, vec![unknown]);
            }
            Report::SessionEnd(e) if e.session == SessionId(101) => break e,
            _ => {}
        }
    };
    ids.sort_unstable();
    assert_eq!(ids, ids_of(&corpus));
    assert_eq!((end.status, end.window), (Status::NoCredit, nothing(w)));
    let reqs = net.counters(0).reqs;
    assert_eq!(reqs.len(), 3, "live and two pages: no check");
    assert!(reqs.iter().all(|r| r.filters[0].ids.is_none()));
    assert_eq!(run.pool.in_use(PoolKind::History), 0);
}

/// The setting of `check_after_spent_reservation`, with the credit still above 0 at the checkpoint: the check, with
/// no permit, waits for its slot, as every request slot of the host is taken for the minute, and the
/// credit falls to 0 during that wait. When the slot comes the check does not go out, as it would read nothing of its
/// answer (docs/spec/collect.md#spot-checks: a check with no permit at credit 0 does not go out), and the
/// walk ends `no_credit` at its last passed check, here with nothing covered. Source of truth: the corpus sizes, the
/// replay corpus, and the `REQ`s that the relay counts.
#[tokio::test(start_paused = true)]
async fn check_without_reservation_at_credit_0_after_its_slot() {
    const CAP: u64 = 500;
    let corpus = fixtures::synthetic(10);
    let oldest = corpus.iter().map(|e| e.created_at).min().unwrap();
    let w = Window {
        t_from: oldest,
        t_to: TEN.t_to,
    };
    let net = replay(config_replay(corpus.clone(), Vec::new())).await;
    let pool = Pool::new(common::actor::POOL_BYTES, CAP, common::actor::POOL_BYTES);
    pool.credit().set(CAP);
    let mut run = spawn_with(net.addr(0), pool, Arc::new(Counter::default()));
    assert_eq!(run.open().await.method, Method::Live);
    run.actor.history(w, Class::Paged, SessionId(101), None);
    let unknown = EventId([0xee; 32]);
    let mut ids = Vec::new();
    let end = loop {
        match run.next().await {
            Report::Copy { copy, .. } => ids.push(copy.event().id),
            Report::Checkpoint { session, .. } => {
                while run.table.try_request(&run.url).is_ok() {}
                run.actor.check(session, vec![unknown]);
                for _ in 0..10_000 {
                    if run.table.holding(&run.url) {
                        break;
                    }
                    turn().await;
                }
                assert!(run.table.holding(&run.url), "the check waits for no slot");
                run.pool.credit().set(0);
            }
            Report::SessionEnd(e) if e.session == SessionId(101) => break e,
            _ => {}
        }
    };
    ids.sort_unstable();
    assert_eq!(ids, ids_of(&corpus));
    assert_eq!((end.status, end.window), (Status::NoCredit, nothing(w)));
    let reqs = net.counters(0).reqs;
    assert_eq!(reqs.len(), 3, "live and two pages: no check");
    assert!(reqs.iter().all(|r| r.filters[0].ids.is_none()));
    assert_eq!(run.pool.in_use(PoolKind::History), 0);
}

/// The setting of `page_at_credit_drop` behind a tap that answers the spot check, a `REQ` by ids, with the frames of
/// `answer` for its subscription in place of the relay. Returns once the page `REQ` is out and the credit is 0.
async fn credit_drop_check(
    answer: impl Fn(&str) -> Vec<(Duration, String)> + Send + Sync + 'static,
) -> (bigbrotr_replay::Handle, Tap, Run) {
    let net = replay(config_replay(
        fixtures::synthetic(10),
        vec![Hostile::Slow { bytes_per_s: 2_000 }],
    ))
    .await;
    let play = Play {
        up: Box::new(move |text| {
            if text.starts_with(r#"["REQ""#) && text.contains(r#""ids":["#) {
                Up::Later(answer(text.split('"').nth(3).unwrap()))
            } else {
                Up::Pass(text.to_owned())
            }
        }),
        ..Play::pass()
    };
    let tap = Tap::play(net.addr(0), play).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);
    run.actor.history(TEN, Class::Paged, SessionId(101), None);
    assert_eq!(run.open().await.session, SessionId(101));
    until_reqs(&net, 2).await;
    run.pool.credit().set(0);
    (net, tap, run)
}

/// 25 `NOTICE` frames of 64 KiB, 1.6 MB, more than the reservation of a page of 500 events (1.25 MB), then the
/// `EOSE` of `sub`; the first frame after `wait`.
fn flood(sub: &str, wait: Duration) -> Vec<(Duration, String)> {
    let junk = format!(r#"["NOTICE","{}"]"#, "x".repeat(64 << 10));
    let mut frames: Vec<(Duration, String)> = (0..25).map(|_| (wait, junk.clone())).collect();
    frames.push((wait, format!(r#"["EOSE","{sub}"]"#)));
    frames
}

/// The `created_at` window that `page_at_credit_drop` walks and checks.
fn walked_of_ten() -> Window {
    let oldest = fixtures::synthetic(10)
        .iter()
        .map(|e| e.created_at)
        .min()
        .unwrap();
    Window {
        t_from: oldest + 1,
        t_to: TEN.t_to,
    }
}

/// Hostile: the credit stops the walk, and the relay answers its `no_credit` check with more than the rest of the
/// reservation. The relay cannot hold the session open: the first message past the reservation ends the check
/// unproved, and the walk ends `no_credit` with nothing covered (docs/spec/collect.md#scheduler, "Budget") at once,
/// not after the 30 s silence limit. Source of truth: the frames that the tap sends in place of the relay, and the
/// pool's count.
#[tokio::test(start_paused = true)]
async fn no_credit_check_flooded() {
    let (_net, tap, mut run) = credit_drop_check(|sub| flood(sub, Duration::ZERO)).await;
    let (copies, checkpoints, end) = walk_101(&mut run, None, &[EventId([0xee; 32])]).await;
    assert_eq!(checkpoints, [walked_of_ten()]);
    assert_eq!((end.status, end.window), (Status::NoCredit, nothing(TEN)));
    let read = tap
        .history()
        .iter()
        .filter(|f| !f.out && f.head().0 == "NOTICE")
        .count();
    assert!(read > 0, "the flood came");
    assert_eq!(
        run.pool.in_use(PoolKind::History),
        copies.iter().map(|c| c.1.bytes()).sum::<u64>()
    );
    drop(copies);
    assert_eq!(run.pool.in_use(PoolKind::History), 0);
}

/// Hostile: the relay never answers the `no_credit` check. The answer is inside the reservation, so the 30 s silence
/// limit ends it, as any request: its ids are not checkable, the walk ends `no_credit` with what its page read, and the
/// pool returns to 0.
#[tokio::test(start_paused = true)]
async fn no_credit_check_unanswered() {
    let (_net, _tap, mut run) = credit_drop_check(|_| Vec::new()).await;
    let (copies, checkpoints, end) = walk_101(&mut run, None, &[EventId([0xee; 32])]).await;
    assert_eq!(checkpoints, [walked_of_ten()]);
    assert_eq!(
        (end.status, end.window),
        (Status::NoCredit, walked_of_ten())
    );
    drop(copies);
    assert_eq!(run.pool.in_use(PoolKind::History), 0);
}

/// Yields until the tap has passed a `REQ` by ids of the actor: the spot check is out.
async fn until_check_out(tap: &Tap) {
    for _ in 0..1_000 {
        if tap
            .history()
            .iter()
            .any(|f| f.out && f.text.contains(r#""ids":["#))
        {
            return;
        }
        turn().await;
    }
    panic!("no check went out");
}

/// Race: the credit comes back while the `no_credit` check is out, before its answer: the answer past the reservation
/// takes top-ups, the check passes, and the walk ends `no_credit` with the stretch walked and checked. The yields hold
/// the paused clock, so the answer comes after the credit. Source of truth: the corpus and the tap's flood.
#[tokio::test(start_paused = true)]
async fn credit_back_during_check() {
    let (_net, tap, mut run) = credit_drop_check(|sub| flood(sub, Duration::from_secs(1))).await;
    let mut copies = Vec::new();
    let end = loop {
        match run.next().await {
            Report::Checkpoint { session, .. } => {
                run.actor.check(session, vec![EventId([0xee; 32])]);
                until_check_out(&tap).await;
                run.pool.credit().set(common::actor::POOL_BYTES);
            }
            Report::Copy { permit, .. } => copies.push(permit),
            Report::SessionEnd(e) if e.session == SessionId(101) => break e,
            _ => {}
        }
    };
    assert_eq!(
        (end.status, end.window),
        (Status::NoCredit, walked_of_ten())
    );
    drop(copies);
    assert_eq!(run.pool.in_use(PoolKind::History), 0);
}

/// Race: `stop` while the `no_credit` check waits for its answer at credit 0. The walk ends with the actor, and once
/// the copies drop, the history pool is at 0: the rest of the reservation went back. Source of truth: the pool's count.
#[tokio::test(start_paused = true)]
async fn stop_during_check_at_credit_zero() {
    let (_net, tap, mut run) = credit_drop_check(|_| Vec::new()).await;
    let mut copies = Vec::new();
    loop {
        match run.next().await {
            Report::Checkpoint { session, .. } => {
                run.actor.check(session, vec![EventId([0xee; 32])]);
                until_check_out(&tap).await;
                break;
            }
            Report::Copy { permit, .. } => copies.push(permit),
            _ => {}
        }
    }
    assert!(run.pool.in_use(PoolKind::History) > copies.iter().map(|p| p.bytes()).sum::<u64>());
    let pool = run.pool.clone();
    let rest = run.stop(bigbrotr_net::actor::Stop::Clean).await;
    drop((copies, rest));
    assert_eq!(pool.in_use(PoolKind::History), 0);
}

/// The setting of the review of a977202: `fixtures::synthetic(10)` at full credit. The tap passes page 1; on page 2,
/// the rule-2 page, it sets the credit to 0 and answers in place of the relay with `flood`, past the reservation,
/// then the page's `EOSE`. Returns the tap and the actor, the history session asked.
async fn page_cut() -> (bigbrotr_replay::Handle, Tap, Run) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let net = replay(config_replay(fixtures::synthetic(10), Vec::new())).await;
    let pool = Pool::new(
        common::actor::POOL_BYTES,
        common::actor::POOL_BYTES,
        common::actor::POOL_BYTES,
    );
    pool.credit().set(common::actor::POOL_BYTES);
    let gov = pool.clone();
    let pages = AtomicUsize::new(0);
    let play = Play {
        up: Box::new(move |text| {
            let sub = text.split('"').nth(3).unwrap_or_default();
            let page = text.starts_with(r#"["REQ""#)
                && sub.starts_with('h')
                && !text.contains(r#""ids":["#);
            if page && pages.fetch_add(1, Ordering::SeqCst) == 1 {
                gov.credit().set(0);
                return Up::Later(flood(sub, Duration::ZERO));
            }
            Up::Pass(text.to_owned())
        }),
        ..Play::pass()
    };
    let tap = Tap::play(net.addr(0), play).await;
    let mut run = spawn_with(tap.addr, pool, Arc::new(Counter::default()));
    assert_eq!(run.open().await.method, Method::Live);
    run.actor.history(TEN, Class::Paged, SessionId(101), None);
    (net, tap, run)
}

/// Hostile and race, the failing input of the review of a977202: page 2 is cut at credit 0 by a message past its
/// reservation, with the rest of its answer, and its own `EOSE`, unread on the socket. The page before it is whole, so its
/// stretch gets its check (docs/spec/collect.md#req-walk, rule 7), on a new connection, where no `EOSE` of the page can
/// answer it, and with a permit of its own at credit 0. An id that the relay serves ends the session `inconsistent`, also
/// when the credit is back at once; one that it does not hold proves the stretch, and the row covers it. Source of truth:
/// the tap's log of the requests, and the replay corpus, which holds `held`.
#[tokio::test(start_paused = true)]
async fn page_cut_checks_the_pages_before_it() {
    let corpus = fixtures::synthetic(10);
    let oldest = corpus.iter().map(|e| e.created_at).min().unwrap();
    let held = corpus.iter().find(|e| e.created_at > oldest).unwrap().id;
    let unknown = EventId([0xee; 32]);
    for credit in [None, Some(common::actor::POOL_BYTES)] {
        for (id, want) in [
            (held, (Status::Inconsistent, nothing(TEN))),
            (unknown, (Status::NoCredit, walked_of_ten())),
        ] {
            let (_net, tap, mut run) = page_cut().await;
            let (copies, checkpoints, end) = walk_101(&mut run, credit, &[id]).await;
            assert_eq!(checkpoints, [walked_of_ten()], "{credit:?}");
            assert_eq!((end.status, end.window), want, "{credit:?}");
            let mut got: Vec<EventId> = copies.iter().map(|c| c.0).collect();
            got.dedup();
            assert!(corpus.iter().all(|e| got.contains(&e.id)), "page 1 in full");
            let history = tap.history();
            let reqs: Vec<&Frame> = history
                .iter()
                .filter(|f| f.out && f.head().0 == "REQ")
                .collect();
            assert_eq!(reqs.len(), 3, "the two pages and the check");
            assert!(asks_ids(&reqs[2].text, id));
            assert_eq!(reqs[0].conn, reqs[1].conn);
            assert_ne!(reqs[1].conn, reqs[2].conn, "the check on the old socket");
            drop(copies);
            assert_eq!(run.pool.in_use(PoolKind::History), 0);
        }
    }
}

/// Hostile and restricted: a relay that answers a page after a passed spot check with its events, then with a
/// `NOTICE` of 64 KiB in place of its `EOSE`, past the rest of the reservation, as the credit drops to 0. The walk
/// ends `no_credit` with the pages between that check and the cut one, after a check of them: the events of the cut page
/// come as copies, but the row does not cover them. Pages of 20 (the tap lowers each `limit`) put the first checkpoint at
/// page 100 (`CHECK_EVERY`). Source of truth: the replay corpus and the tap's log.
#[tokio::test(start_paused = true)]
async fn page_flood_after_events() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    // The page whose `EOSE` the tap replaces: past the first checkpoint, whose `EOSE` is one more.
    const CUT: usize = 110;
    let corpus = fixtures::synthetic(3_000);
    let net = replay(config_replay(corpus.clone(), Vec::new())).await;
    let pool = Pool::new(
        common::actor::POOL_BYTES,
        common::actor::POOL_BYTES,
        common::actor::POOL_BYTES,
    );
    pool.credit().set(common::actor::POOL_BYTES);
    let gov = pool.clone();
    let eoses = AtomicUsize::new(0);
    let play = Play {
        up: Box::new(|text| Up::Pass(common::tap::lower_limit(text, 20))),
        down: Box::new(move |text| {
            if text.starts_with(r#"["EOSE","h"#) && eoses.fetch_add(1, Ordering::SeqCst) + 1 == CUT
            {
                gov.credit().set(0);
                return Some(format!(r#"["NOTICE","{}"]"#, "x".repeat(64 << 10)));
            }
            Some(text.to_owned())
        }),
    };
    let tap = Tap::play(net.addr(0), play).await;
    let mut run = spawn_with(tap.addr, pool, Arc::new(Counter::default()));
    assert_eq!(run.open().await.method, Method::Live);
    let w = Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 3_000,
    };
    run.actor.history(w, Class::Paged, SessionId(101), None);
    let unknown = EventId([0xee; 32]);
    let (copies, checkpoints, end) = walk_101(&mut run, None, &[unknown]).await;

    assert_eq!(checkpoints.len(), 2, "{checkpoints:?}");
    assert_eq!(checkpoints[1].t_to, checkpoints[0].t_from);
    let checked = Window {
        t_from: checkpoints[1].t_from,
        t_to: w.t_to,
    };
    assert_eq!((end.status, end.window), (Status::NoCredit, checked));
    let got: BTreeSet<EventId> = copies.iter().map(|c| c.0).collect();
    assert!(
        corpus
            .iter()
            .filter(|e| e.created_at >= checked.t_from)
            .all(|e| got.contains(&e.id)),
        "every event of the covered stretch came"
    );
    let below = corpus
        .iter()
        .filter(|e| e.created_at < checked.t_from && got.contains(&e.id))
        .count();
    assert!(below > 0, "the cut page brought events");
    let history = tap.history();
    let cut = history
        .iter()
        .position(|f| !f.out && f.head().0 == "NOTICE")
        .expect("the flood came");
    let after = history[cut..].iter();
    let after: Vec<&Frame> = after.filter(|f| f.out && f.head().0 == "REQ").collect();
    assert_eq!(after.len(), 1, "one check after the cut, and no page");
    assert!(asks_ids(&after[0].text, unknown));
    drop(copies);
    assert_eq!(run.pool.in_use(PoolKind::History), 0);
}

/// Race: a NIP-77 session of the same relay comes after a walk whose page was cut at credit 0, once the credit is
/// back. The cut socket dropped with the rest of the page's answer, so the session reads no frame of the walk's
/// subscription: it dials a new history socket and ends `ok` over its window. Source of truth: the tap's log, per
/// connection.
#[tokio::test(start_paused = true)]
async fn sync_after_page_cut() {
    let (_net, tap, mut run) = page_cut().await;
    let (copies, _, end) = walk_101(&mut run, None, &[]).await;
    assert_eq!(end.status, Status::NoCredit);
    drop(copies);
    run.pool.credit().set(common::actor::POOL_BYTES);
    run.actor.history(TEN, Class::Nip77, SessionId(102), None);
    let open = run.open().await;
    assert_eq!((open.session, open.method), (SessionId(102), Method::Neg));
    let (_, end) = run.until_end().await;
    assert_eq!(
        (end.session, end.status, end.window),
        (SessionId(102), Status::Ok, TEN)
    );

    let history = tap.history();
    let first = |kind: &str| {
        history
            .iter()
            .find(|f| f.out && f.head().0 == kind)
            .unwrap()
    };
    let (walk, sync) = (first("REQ"), first("NEG-OPEN").conn);
    assert_ne!(walk.conn, sync, "the cut socket dropped");
    let late: Vec<(&str, &str)> = history
        .iter()
        .filter(|f| f.conn == sync && !f.out)
        .map(Frame::head)
        .filter(|&(kind, sub)| kind == "NOTICE" || sub == walk.head().1)
        .collect();
    assert!(
        late.is_empty(),
        "frames of the walk on the socket of the session: {late:?}"
    );
    assert_eq!(run.pool.in_use(PoolKind::History), 0);
}

/// The windows of 100 pages of 5 events that `paced` walks one after the other, and what came: each end, the times of the
/// requests at the relay, and the refusals.
async fn paced(net: &bigbrotr_replay::Handle, windows: u64) -> (Run, Vec<Status>, usize) {
    // Four new events a page, as the boundary second is asked twice.
    let tap = Tap::spawn(net.addr(0), Some(5)).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);
    let (mut ends, mut refusals) = (Vec::new(), 0);
    for n in 0..windows {
        let from = SYNTHETIC_BASE + 400 * n;
        let w = Window {
            t_from: from,
            t_to: from + 400,
        };
        run.actor.history(w, Class::Paged, SessionId(101 + n), None);
        let (reports, checkpoints, end) = walk_to_end(&mut run, SessionId(101 + n), &[]).await;
        let refused = |r: &&Report| matches!(r, Report::Refused { .. });
        refusals += reports.iter().filter(refused).count();
        ends.push(end.status);
        let read = checkpoints.last().map_or(w.t_to, |c| c.t_from);
        assert_eq!((end.window.t_from, end.window.t_to), (read, w.t_to), "{n}");
        if let Some(pause) = run.table.paused(&run.url) {
            let left = pause.until_ms - run.clock.unix_ms_at(tokio::time::Instant::now());
            let left = Duration::from_millis(u64::try_from(left).unwrap());
            tokio::time::advance(left).await;
        }
    }
    (run, ends, refusals)
}

/// The pace of a host (docs/spec/collect.md#pace; #backoff, rule 4), with a replay relay that
/// refuses past 40 requests in 60 s and one that never refuses. The walks of the first start at 18 a minute and are refused
/// once, in the minute of the 41st request; from half of it the pace comes back to 40 and stays there. At the other one it
/// comes to 60 and stays. A walk that is refused ends `refused` at its last passed check, and no window of it is lost.
/// Source of truth: the request times that the replay relay counts, and its refusal rule.
#[tokio::test(start_paused = true)]
async fn pace_grows_and_halves() {
    let corpus = fixtures::synthetic(4_800);
    let limited = Hostile::Refuse(bigbrotr_replay::Refusal::RateLimited { per_minute: 40 });
    let net = replay(config_replay(corpus.clone(), vec![limited])).await;
    let (run, ends, refusals) = paced(&net, 12).await;
    assert_eq!(refusals, 1);
    let refused = ends.iter().filter(|s| **s == Status::Refused).count();
    assert_eq!((refused, ends.len()), (1, 12));
    let times = net.counters(0).requests;
    assert_eq!(most_in_a_minute(&times[..18]), 18);
    assert_eq!(most_in_a_minute(&times), 41);
    let minute = Duration::from_secs(60);
    let over = (40..times.len()).find(|&i| times[i] - times[i - 40] < minute);
    let after = &times[over.unwrap() + 1..];
    assert_eq!(most_in_a_minute(&after[..20]), 20);
    assert_eq!(most_in_a_minute(after), 40);
    assert_eq!(run.table.pace_of(&run.url), 40);

    let net = replay(config_replay(corpus, Vec::new())).await;
    let (run, ends, refusals) = paced(&net, 12).await;
    assert!(!ends.contains(&Status::Refused), "{ends:?}");
    assert_eq!((ends.len(), refusals), (12, 0));
    let times = net.counters(0).requests;
    assert_eq!(most_in_a_minute(&times), 60);
    assert_eq!(most_in_a_minute(&times[times.len() - 200..]), 60);
    assert_eq!(run.table.pace_of(&run.url), 60);
}

/// Fifteen relays whose largest page gets no answer hold the room of that page and stop no other relay: as a page reserves
/// at most 1/16 of the history pool, the walk of the sixteenth goes to its end beside them, before the silence of the first
/// one ends. Source of truth: docs/spec/collect.md#page; the pool by hand, 16 pages of 800 events.
#[tokio::test(start_paused = true)]
async fn large_pages_share_the_pool() {
    const RELAYS: usize = 16;
    let limits = Limits {
        page_max: 800,
        ..limits()
    };
    let page = u64::try_from(limits.page_max * EVENT_BYTES_START).unwrap();
    let pool = Pool::new(POOL_BYTES, 16 * page, POOL_BYTES);
    pool.credit().set(16 * page);
    let net = replay(config_replay(fixtures::synthetic(3_000), Vec::new())).await;
    let play = Play {
        up: Box::new(|text| match text.contains(r#""limit":800"#) {
            true => Up::Later(Vec::new()),
            false => Up::Pass(text.to_owned()),
        }),
        ..Play::pass()
    };
    let silent = Tap::play(net.addr(0), play).await;
    let first = spawn_in(silent.addr, pool.clone(), limits);
    // The relays are of one address, which is not the limit here.
    first.table.part(Part {
        other_sockets: RELAYS,
        ..Part::default()
    });
    let w = Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 3_000,
    };
    let start = tokio::time::Instant::now();
    let mut runs = vec![first];
    for n in 1..RELAYS {
        let at = if n < RELAYS - 1 {
            silent.addr
        } else {
            net.addr(0)
        };
        let relay = bigbrotr_core::RelayId(7 + u32::try_from(n).unwrap());
        runs.push(runs[0].beside_in(at, relay, limits));
    }
    let mut last = runs.pop().unwrap();
    let larger = || {
        let frames = silent.history();
        let asks = |f: &&Frame| f.out && f.text.contains(r#""limit":800"#);
        frames.iter().filter(asks).count()
    };
    const TURN: Duration = Duration::from_millis(100);
    for (n, run) in runs.iter_mut().enumerate() {
        run.actor.history(w, Class::Paged, SessionId(101), None);
        // Its first page comes full, with the clock held from its first copy on, and the larger one after it gets no answer.
        let mut copies = 0;
        while copies == 0 {
            let report = tokio::time::timeout(TURN, run.next()).await;
            copies += usize::from(matches!(report, Ok(Report::Copy { .. })));
        }
        while copies < PAGE_START {
            copies += usize::from(matches!(run.held().await, Report::Copy { .. }));
        }
        while larger() <= n {
            // The dials of one address take turns on the clock.
            let _ = tokio::time::timeout(TURN, run.next()).await;
        }
        while tokio::time::timeout(TURN, run.next()).await.is_ok() {}
    }
    assert_eq!(pool.in_use(PoolKind::History), 15 * page);
    last.actor.history(w, Class::Paged, SessionId(101), None);
    // Each copy gives its bytes back at once, as an acknowledged epoch does. The clock is held from the first one on: the
    // dial before it waits for its turn on the address.
    let mut copies = 0;
    let mut clock = None;
    let end = loop {
        match last.next().await {
            Report::Copy { .. } => {
                copies += 1;
                clock.get_or_insert_with(hold_clock);
            }
            Report::Checkpoint { session, .. } => last.actor.check(session, Vec::new()),
            Report::SessionEnd(e) => break e,
            _ => {}
        }
    };
    assert_eq!((end.status, end.window), (Status::Ok, w));
    assert_eq!(copies, 3_000);
    assert!(
        start.elapsed() < Duration::from_secs(30),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(
        pool.in_use(PoolKind::History),
        15 * page,
        "the fifteen still wait"
    );
}

/// A relay whose answers take twice as long gets half the requests, never two at a time, and the relay beside it, on the
/// same pool, loses nothing. Source of truth: the times of the requests and of their answers at the two relays, and
/// docs/spec/collect.md#pace. No pace of the host is the limit here.
#[tokio::test(start_paused = true)]
async fn slow_relay_slows_us() {
    const HALF: Duration = Duration::from_secs(120);
    /// Each request of history, by the time since `start` at which it came and at which its answer went out, after the
    /// seconds of `takes`.
    fn answers(
        start: tokio::time::Instant,
        takes: fn(Duration) -> u64,
    ) -> (Play, Arc<std::sync::Mutex<Vec<[Duration; 2]>>>) {
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let up = move |text: &str| {
            if !text.starts_with(r#"["REQ","h"#) {
                return Up::Pass(text.to_owned());
            }
            let at = start.elapsed();
            let after = Duration::from_secs(takes(at));
            seen.lock().unwrap().push([at, at + after]);
            let sub = text.split('"').nth(3).unwrap();
            Up::Later(vec![(after, format!(r#"["EOSE","{sub}"]"#))])
        };
        let play = Play {
            up: Box::new(up),
            ..Play::pass()
        };
        (play, asked)
    }

    let net = replay(config_replay(Vec::new(), Vec::new())).await;
    let start = tokio::time::Instant::now();
    let (play, slow) = answers(start, |at| if at < HALF { 4 } else { 8 });
    let at_slow = Tap::play(net.addr(0), play).await;
    let (play, quick) = answers(start, |_| 1);
    let at_quick = Tap::play(net.addr(0), play).await;
    let mut a = spawn_in(at_slow.addr, roomy().0, limits());
    let mut b = a.beside_in(at_quick.addr, bigbrotr_core::RelayId(8), limits());
    a.table.part(Part {
        requests_per_minute: 1_000,
        requests_per_minute_max: 1_000,
        learns: false,
        ..Part::default()
    });
    for n in 0..300 {
        let from = SYNTHETIC_BASE + 100 * n;
        let w = Window {
            t_from: from,
            t_to: from + 100,
        };
        for run in [&a, &b] {
            run.actor.history(w, Class::Paged, SessionId(101 + n), None);
        }
    }
    loop {
        let (run, report) = tokio::select! {
            biased;
            report = a.next() => (&a, report),
            report = b.next() => (&b, report),
            () = tokio::time::sleep_until(start + 2 * HALF) => break,
        };
        if let Report::Checkpoint { session, .. } = report {
            run.actor.check(session, Vec::new());
        }
    }
    let halves = |asked: &std::sync::Mutex<Vec<[Duration; 2]>>| {
        let asked = asked.lock().unwrap();
        assert!(
            asked.windows(2).all(|p| p[1][0] >= p[0][1]),
            "two at a time: {asked:?}"
        );
        let first = asked.iter().filter(|[at, _]| *at < HALF).count();
        (first, asked.len() - first)
    };
    let (first, second) = halves(&slow);
    assert!(
        (28..=30).contains(&first) && (14..=15).contains(&second),
        "{first} and {second}"
    );
    let (first, second) = halves(&quick);
    assert!(
        (115..=121).contains(&first) && first.abs_diff(second) <= 3,
        "{first} and {second}"
    );
}

/// The limits that the document of a relay states are held by every message of history: `max_limit` by the `limit` of
/// each request, `max_message_length` by its bytes, in a walk whose pages come full, a fetch of 1,000 bodies and a
/// reconciliation where each side lacks half of the set of the other. A walk after a lower statement asks no more than
/// that. Nothing was cut, so the status holds no page. Source of truth: the messages on the wire, and
/// docs/spec/collect.md#stated-limits.
#[tokio::test(start_paused = true)]
async fn stated_limits_are_held() {
    const LENGTH: usize = 16_384;
    let corpus = fixtures::synthetic(3_000);
    let net = replay(config_replay(corpus.clone(), Vec::new())).await;
    let tap = Tap::spawn(net.addr(0), None).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);
    let stated = |max_limit| Limitation {
        max_limit: Some(max_limit),
        max_message_length: Some(u64::try_from(LENGTH).unwrap()),
        ..Limitation::default()
    };
    run.actor.stated(stated(700));
    let w = Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 3_000,
    };
    let clock = hold_clock();
    run.actor.history(w, Class::Paged, SessionId(101), None);
    let (_, _, end) = walk_to_end(&mut run, SessionId(101), &[]).await;
    drop(clock);
    assert_eq!((end.status, end.window), (Status::Ok, w));
    assert_eq!(run.actor.status().page, None);
    let walked = tap.history().len();

    let ids = corpus[..1_000].iter().map(|e| e.id).collect();
    run.actor.fetch(ids, SessionId(102));
    while !matches!(run.next().await, Report::Fetched { .. }) {}
    let ours = corpus.iter().step_by(2).map(|e| (e.created_at, e.id));
    let foreign = ours.map(|(at, mut id)| {
        id.0[0] ^= 0xff;
        (at, id)
    });
    let local = LocalSet::from(foreign.collect::<Vec<_>>());
    run.actor
        .history(w, Class::Nip77, SessionId(103), Some(local));
    let end = loop {
        if let Report::SessionEnd(e) = run.next().await
            && e.session == SessionId(103)
        {
            break e;
        }
    };
    assert_eq!((end.status, end.remote_ids), (Status::Ok, 3_000));
    let reconciled = tap.history().len();

    run.actor.stated(stated(200));
    run.actor.history(w, Class::Paged, SessionId(104), None);
    let (_, _, end) = walk_to_end(&mut run, SessionId(104), &[]).await;
    assert_eq!((end.status, end.window), (Status::Ok, w));

    let frames = tap.history();
    let longest = frames.iter().filter(|f| f.out).map(|f| f.len).max();
    assert!(longest.is_some_and(|n| n <= LENGTH), "{longest:?}");
    let asked = |frames: &[Frame]| -> Vec<u64> {
        let out = frames.iter().filter(|f| f.out && f.head().0 == "REQ");
        out.filter_map(|f| f.text.split(r#""limit":"#).nth(1))
            .map(|rest| rest.split('}').next().unwrap().parse().unwrap())
            .collect()
    };
    // An id in a request is 67 bytes, and the rest of a request by ids less than one more.
    let by_ids = |frames: &[Frame]| -> Vec<usize> {
        let ids = |f: &&Frame| f.out && f.text.contains(r#""ids":"#);
        frames.iter().filter(ids).map(|f| f.len / 67).collect()
    };
    let (walk, rest) = frames.split_at(walked);
    let (reads, after) = rest.split_at(reconciled - walked);
    assert_eq!(asked(walk)[..3], [500, 700, 700]);
    assert_eq!(asked(walk).into_iter().max(), Some(700));
    assert_eq!(by_ids(reads)[..5], [229, 229, 229, 229, 84]);
    assert_eq!(asked(after).into_iter().max(), Some(200));
}

/// A replay network of one relay with `corpus`: a normal relay, or the hostile one of `hostile`.
fn config_replay(
    corpus: Vec<bigbrotr_core::Event>,
    hostile: Vec<Hostile>,
) -> bigbrotr_replay::Config {
    let relays = usize::from(hostile.is_empty());
    common::actor::config(corpus, relays, hostile)
}

/// A walk of `w` from the page `first`, up to `most`, at a relay that was `seen` before: `answers` gives the page of each request, by its place and its
/// filter, and every spot check passes. Every id, the end and the requests.
fn answered_by(
    (w, first, most, seen): (Window, usize, usize, Seen),
    mut answers: impl FnMut(usize, &Filter) -> Vec<(EventId, u64, Kind)>,
) -> (HashSet<EventId>, bigbrotr_net::walk::Outcome, Vec<Filter>) {
    let mut walk = Walk::new(w, None, first).up_to(most).knows(seen);
    let (mut ids, mut asked) = (HashSet::new(), Vec::new());
    loop {
        match walk.next() {
            Step::Request(f) => {
                let page = answers(asked.len(), &f);
                asked.push(f);
                assert!(asked.len() < common::MAX_REQUESTS, "in a loop");
                walk.on_page(&page, true);
                ids.extend(page.iter().map(|e| e.0));
            }
            Step::Check { .. } => walk.on_check(CheckResult::Passed),
            Step::Done(outcome) => return (ids, outcome, asked),
        }
    }
}

/// Rule 4: a relay that reads its `limit` of events first and then leaves some of them out gives an empty answer to a small
/// page while it shows an event below. A walk whose first page is one of 2 (`Walk::starts_at`) asks the usual page then, from
/// the same second. Source of truth: the events that the relay shows, by hand.
#[test]
fn small_empty_answer_ends_no_window() {
    let w = Window {
        t_from: 0,
        t_to: 2_000,
    };
    let shown = ev(1, 100, 1);
    let mut walk = Walk::new(w, None, PAGE_START).starts_at(2).knows(KNOWN);
    let asked = |walk: &Walk| (request(walk).until, request(walk).limit);
    assert_eq!(asked(&walk), (1_999, 2));
    walk.on_page(&[], true);
    assert_eq!(asked(&walk), (1_999, PAGE_START));
    walk.on_page(&page_of(&[shown]), true);
    assert_eq!(asked(&walk), (100, PAGE_START));
}

/// Fewer than 20 events of one second are all of it (docs/spec/collect.md#proof), also in the first second of a window, which
/// has no page below it: the walk covers its whole window. Restricted: a relay
/// that can have cut that second at this count. Source of truth: the windows, by hand.
#[test]
fn few_events_in_the_first_second_of_a_window() {
    for count in [1, 2, 10, 19] {
        for (above, cut) in [(0, 500), (0, count), (3, 500)] {
            let first = (0..19).map(|n| ev(n, 100, 1)).take(count);
            let events: Vec<Ev> = first
                .chain((0..above).map(|n| ev(50 + n, 150 + n, 1)))
                .collect();
            let relay = FakeRelay::new(&events, cut);
            for t_to in [101, 200] {
                let w = Window { t_from: 100, t_to };
                let walk = Walk::new(w, None, PAGE_START).up_to(PAGE_MAX);
                let end = drive(walk, &relay, None, &events, None).outcome;
                assert_eq!(
                    (end.status, end.window),
                    (Status::Ok, w),
                    "{count} events, {above} above, cut {cut}"
                );
            }
        }
    }
}

/// A relay that reads 500 events of its store and then leaves some out (its messages for others, its expired events) gives
/// short answers of many sizes with more below. They show no smaller cut: walk after walk, each from the page that the one
/// before keeps, returns every event that the relay shows and asks not much more than there are pages. Source of truth:
/// docs/spec/collect.md#leaves-out and #req-walk, rule 4; the generated content.
#[test]
fn uneven_answers_are_no_cut() {
    let events: Vec<Ev> = (0..100_000).map(|n| ev(n, n, 1)).collect();
    let relay = FakeRelay::new(&events, 500);
    let w = Window {
        t_from: 0,
        t_to: 100_000,
    };
    for left_out in [1, 5, 20, 100] {
        let shows = |at: u64| at.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32;
        let shows = |at: u64| shows(at) % 1_000 >= left_out;
        let shown = events.iter().filter(|e| shows(e.created_at)).count();
        let (mut page, mut most, mut seen) = (PAGE_START, 5_000, KNOWN);
        for walk in 0..5 {
            let (ids, out, asked) = answered_by((w, page, most, seen), |_, f| {
                let mut page = relay.answer(f);
                page.retain(|e| shows(e.1));
                page
            });
            let case = format!("{left_out} of 1,000 left out, walk {walk}: {out:?}");
            assert_eq!((out.status, ids.len()), (Status::Ok, shown), "{case}");
            assert!(asked.len() < 260 && out.page >= 400, "{case}");
            if let (Some(cut), 5_000) = (out.cut, most) {
                (page, most) = (cut, cut);
            }
            seen = out.seen;
        }
    }
}

/// An old event that reaches the relay between two requests of a walk, below the oldest event so far, shows no cut: the
/// next walk asks 500 as before, and no second is a gap. Source of truth: docs/spec/collect.md#req-walk, rule 4; the events
/// by hand.
#[test]
fn old_event_between_two_requests() {
    let w = Window {
        t_from: 0,
        t_to: 100_000,
    };
    for (have, apart, before) in [
        (2, 100, 1),
        (2, 100, 2),
        (37, 100, 1),
        (37, 100, 2),
        (1, 0, 1),
        (1, 0, 2),
        (2, 0, 2),
    ] {
        let mut events: Vec<Ev> = (0..have).map(|n| ev(n, 50_000 + n * apart, 1)).collect();
        let (ids, out, _) = answered_by((w, PAGE_START, 5_000, KNOWN), |n, f| {
            if n == before {
                events.push(ev(900, 20_000, 1));
            }
            FakeRelay::new(&events, 5_000).answer(f)
        });
        let case = format!("{have} events {apart} s apart, before the request {before}: {out:?}");
        assert_eq!(ids.len(), events.len(), "{case}");
        assert_eq!((out.page, out.cut), (500, None), "{case}");
        assert_eq!((out.status, out.window), (Status::Ok, w), "{case}");
    }
}

/// A connection lost at the spot check, after the larger page got its answer, says nothing of the page. Source of truth:
/// docs/spec/collect.md#req-walk, rule 4.
#[test]
fn silence_after_a_larger_answer() {
    let events: Vec<Ev> = (0..900).map(|n| ev(n, n, 1)).collect();
    let w = Window {
        t_from: 0,
        t_to: 900,
    };
    let walk = Walk::new(w, None, PAGE_START).up_to(5_000);
    let relay = FakeRelay::new(&events, 5_000);
    let run = drive(walk, &relay, None, &events, Some((3, Stop::Silence)));
    let limits: Vec<usize> = run.requests.iter().map(|f| f.limit).collect();
    assert_eq!(
        (limits.as_slice(), run.checks.len()),
        (&[500, 1_000, 1_000][..], 0)
    );
    let out = run.outcome;
    assert_eq!(
        (out.status, out.page, out.cut),
        (Status::Interrupted, 1_000, None)
    );
}

/// A larger page that never went out says nothing of the page: the socket ends while the request waits for its turn, and the
/// relay is not reached again. Source of truth: docs/spec/collect.md#req-walk, rule 4; the requests on the wire.
#[tokio::test(start_paused = true)]
async fn page_that_did_not_go_out() {
    let net = replay(config_replay(fixtures::synthetic(3_000), Vec::new())).await;
    let tap = Tap::spawn(net.addr(0), None).await;
    let mut run = spawn_in(tap.addr, roomy().0, limits());
    // The second request of the walk waits a minute.
    run.table.part(Part {
        requests_per_minute: 1,
        requests_per_minute_max: 1,
        ..Part::default()
    });
    let w = Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 3_000,
    };
    run.actor.history(w, Class::Paged, SessionId(101), None);
    let mut copies = 0;
    while copies < 500 {
        copies += usize::from(matches!(run.held().await, Report::Copy { .. }));
    }
    *run.address.lock().unwrap() = None;
    tap.reset.notify_waiters();
    let (_, _, end) = walk_to_end(&mut run, SessionId(101), &[]).await;
    assert_eq!(
        (end.status, limits_of(&tap)),
        (Status::Interrupted, vec![500])
    );
    assert_eq!(run.actor.status().page, None);
}

/// Under a credit with room for 1,250 events, where the page of the relay would be 5,000, a walk goes to its end with
/// smaller pages: no request asks more than the room, and none waits. The clock is held, so a walk that waits for room ends
/// at the time limit of the gate. Source of truth: docs/spec/collect.md#req-walk, rule 4; the requests on the wire; the
/// corpus.
#[tokio::test(start_paused = true)]
async fn grown_page_waits_for_no_room() {
    let net = replay(config_replay(fixtures::synthetic(6_000), Vec::new())).await;
    let tap = Tap::spawn(net.addr(0), None).await;
    let of = |events: usize| u64::try_from(events * EVENT_BYTES_START).unwrap();
    // A page is at most 1/16 of the pool.
    let pool = Pool::new(POOL_BYTES, of(16 * 5_000), POOL_BYTES);
    pool.credit().set(of(1_250));
    let mut run = spawn_in(tap.addr, pool, limits());
    let w = Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 6_000,
    };
    // A page above the buffers of its sockets comes in real time: a free clock passes the silence limit in the middle of it.
    let _clock = hold_clock();
    run.actor.history(w, Class::Paged, SessionId(101), None);
    let mut copies = 0;
    let end = loop {
        match run.next().await {
            // Each copy gives its bytes back at once, as an acknowledged epoch does.
            Report::Copy { .. } => copies += 1,
            Report::Checkpoint { session, .. } => run.actor.check(session, Vec::new()),
            Report::SessionEnd(e) => break e,
            _ => {}
        }
    };
    assert_eq!((end.status, end.window, copies), (Status::Ok, w, 6_000));
    let limits = limits_of(&tap);
    assert_eq!(limits[..3], [500, 1_000, 1_000]);
    assert!(limits.iter().all(|l| *l <= 1_250), "{limits:?}");
}

/// The pool gets smaller between two walks of one relay, as when the registry grows: the next walk asks at most 1/16 of the
/// pool of now, also from a relay whose page was larger, and a pool that is larger again gives the page back. Source of
/// truth: docs/spec/collect.md#page and docs/spec/flow.md#sizes-follow; 1/16 of a pool of 16,000 events and of one of 9,600.
#[tokio::test(start_paused = true)]
async fn page_follows_the_pool() {
    let net = replay(config_replay(fixtures::synthetic(3_000), Vec::new())).await;
    let tap = Tap::spawn(net.addr(0), None).await;
    let of = |events: usize| u64::try_from(events * EVENT_BYTES_START).unwrap();
    let pool = Pool::new(POOL_BYTES, of(16_000), POOL_BYTES);
    pool.credit().set(of(16_000));
    let mut run = spawn_in(tap.addr, pool.clone(), limits());
    let w = Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 3_000,
    };
    // The pages come in real time: a free clock passes the silence limit in the middle of one.
    let _clock = hold_clock();
    let mut largest = Vec::new();
    for (session, events) in [(101, 16_000), (102, 9_600), (103, 16_000)] {
        pool.resize(POOL_BYTES, of(events));
        pool.credit().set(of(events));
        let before = limits_of(&tap).len();
        run.actor.history(w, Class::Paged, SessionId(session), None);
        let (_, _, end) = walk_to_end(&mut run, SessionId(session), &[]).await;
        assert_eq!((end.status, end.window), (Status::Ok, w));
        largest.push(limits_of(&tap)[before..].iter().copied().max().unwrap());
    }
    assert_eq!(largest, [1_000, 600, 1_000]);
}

/// A relay that refuses a page above 500 with a `NOTICE` pauses its host once: the walk after the pause asks 500 and no more,
/// and goes to its end. Source of truth: docs/spec/collect.md#req-walk, rule 4, and #backoff (a `NOTICE` with the word
/// `limit` is a refusal); the requests on the wire.
#[tokio::test(start_paused = true)]
async fn notice_against_a_larger_page() {
    let net = replay(config_replay(fixtures::synthetic(3_000), Vec::new())).await;
    let play = Play {
        up: Box::new(|text| {
            let asks = text.starts_with(r#"["REQ","h"#) && !text.contains(r#""limit":500}"#);
            match asks {
                true => Up::Answer(r#"["NOTICE","limit too high"]"#.to_owned()),
                false => Up::Pass(text.to_owned()),
            }
        }),
        ..Play::pass()
    };
    let tap = Tap::play(net.addr(0), play).await;
    let mut run = spawn_in(tap.addr, roomy().0, limits());
    let w = Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 3_000,
    };
    let mut ends = Vec::new();
    for n in 0..3 {
        run.actor.history(w, Class::Paged, SessionId(101 + n), None);
        let (_, _, end) = walk_to_end(&mut run, SessionId(101 + n), &[]).await;
        ends.push(end.status);
        if let Some(pause) = run.table.paused(&run.url) {
            let left = pause.until_ms - run.clock.unix_ms_at(tokio::time::Instant::now());
            let left = Duration::from_millis(u64::try_from(left).unwrap());
            tokio::time::advance(left).await;
        }
    }
    assert_eq!(ends, [Status::Refused, Status::Ok, Status::Ok]);
    assert_eq!(run.actor.status().page, Some(500));
}

/// The cut that a start reads from its row asks no more than `page_max`, which the operator or a smaller memory lowered
/// since. Source of truth: docs/spec/config.md#resources; the requests on the wire.
#[tokio::test(start_paused = true)]
async fn kept_page_holds_page_max() {
    let net = replay(config_replay(fixtures::synthetic(3_000), Vec::new())).await;
    let tap = Tap::spawn(net.addr(0), None).await;
    let limits = Limits {
        page_max: 600,
        ..limits()
    };
    let mut run = spawn_kept(tap.addr, 2_000, limits);
    let w = Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 3_000,
    };
    let _clock = hold_clock();
    run.actor.history(w, Class::Paged, SessionId(101), None);
    let (_, _, end) = walk_to_end(&mut run, SessionId(101), &[]).await;
    assert_eq!((end.status, end.window), (Status::Ok, w));
    let limits = limits_of(&tap);
    assert!(limits.iter().all(|l| *l == 600), "{limits:?}");
    assert_eq!(run.actor.status().page, Some(2_000));
}

/// The `limit` of each `REQ` of history on the wire.
fn limits_of(tap: &Tap) -> Vec<usize> {
    let frames = tap.history();
    let out = frames.iter().filter(|f| f.out && f.head().0 == "REQ");
    out.filter_map(|f| f.text.split(r#""limit":"#).nth(1))
        .map(|rest| rest.split('}').next().unwrap().parse().unwrap())
        .collect()
}

/// What a relay gave in one part of the quota.
#[derive(Clone, Copy, Debug, Default)]
struct Turn {
    copies: usize,
    /// Of those, the copies that a part before had brought too.
    again: usize,
    /// The seconds that the coverage grew by.
    moved: u64,
}

/// One relay for each corpus of 1 s steps from `SYNTHETIC_BASE` on, read by paged walks on one history pool with the room
/// of `room` pages, under a quota that comes in parts of `part` bytes (docs/spec/flow.md#transfer): the credit is whole at
/// the start of each half hour, and 0 from the copy that uses the part up. In each part the relays start in the order of
/// their bytes, the fewest first, and each session starts where the one before it ended, as the scheduler has it. A copy
/// keeps its permit for an epoch of 5 s. Each spot check gets 20 ids that the relay does not hold, as the ids held
/// elsewhere are. Every event of what the sessions cover came. What each relay gave, by part, until all are read whole or
/// `parts` are over.
async fn parts_of_the_quota(
    corpora: &[Vec<bigbrotr_core::Event>],
    room: usize,
    (parts, part): (usize, u64),
) -> Vec<Vec<Turn>> {
    use std::cell::{Cell, RefCell};
    const HALF_HOUR: Duration = Duration::from_secs(1_800);
    let limits = Limits {
        page_max: PAGE_START,
        ..limits()
    };
    let cap = u64::try_from(room * PAGE_START * EVENT_BYTES_START).unwrap();
    let pool = Pool::new(POOL_BYTES, cap, POOL_BYTES);
    let mut nets = Vec::new();
    for corpus in corpora {
        nets.push(replay(config_replay(corpus.clone(), Vec::new())).await);
    }
    let first = spawn_in(nets[0].addr(0), pool.clone(), limits);
    // The relays are of one address, and neither that nor the pace is the limit here.
    first.table.part(Part {
        other_sockets: corpora.len(),
        requests_per_minute: 1_000,
        requests_per_minute_max: 1_000,
        learns: false,
    });
    let mut runs = vec![first];
    for (n, net) in nets.iter().enumerate().skip(1) {
        let relay = bigbrotr_core::RelayId(7 + u32::try_from(n).unwrap());
        runs.push(runs[0].beside_in(net.addr(0), relay, limits));
    }
    struct Reading {
        left: Window,
        seen: HashSet<EventId>,
        bytes: u64,
        turns: Vec<Turn>,
    }
    let mut readings: Vec<Reading> = corpora
        .iter()
        .map(|c| Reading {
            left: Window {
                t_from: SYNTHETIC_BASE,
                t_to: SYNTHETIC_BASE + u64::try_from(c.len()).unwrap(),
            },
            seen: HashSet::new(),
            bytes: 0,
            turns: Vec::new(),
        })
        .collect();
    let absent: Vec<EventId> = (0xe0..0xf4).map(|n| EventId([n; 32])).collect();
    let session = Cell::new(100);
    for n in 0..parts {
        let start = tokio::time::Instant::now();
        let (used, held) = (Cell::new(0), RefCell::new(Vec::new()));
        pool.credit().set(cap);
        let mut order: Vec<_> = runs
            .iter_mut()
            .zip(&mut readings)
            .zip(corpora)
            .filter(|((_, r), _)| !r.left.is_empty())
            .collect();
        if order.is_empty() {
            break;
        }
        order.sort_by_key(|((_, r), _)| r.bytes);
        let walks = order.into_iter().map(|((run, r), corpus)| {
            let (used, held, session, pool, absent) = (&used, &held, &session, &pool, &absent);
            async move {
                let (mut turn, from) = (Turn::default(), r.left.t_to);
                while !r.left.is_empty() && pool.credit().get() > 0 {
                    session.set(session.get() + 1);
                    let id = SessionId(session.get());
                    run.actor.history(r.left, Class::Paged, id, None);
                    let end = loop {
                        match run.next().await {
                            Report::Copy { copy, permit } => {
                                let bytes = permit.bytes();
                                turn.copies += 1;
                                r.bytes += bytes;
                                turn.again += usize::from(!r.seen.insert(copy.event().id));
                                held.borrow_mut().push(permit);
                                used.set(used.get() + bytes);
                                if used.get() >= part {
                                    pool.credit().set(0);
                                }
                            }
                            Report::Checkpoint { session, .. } => {
                                run.actor.check(session, absent.clone());
                            }
                            Report::SessionEnd(e) => break e,
                            _ => {}
                        }
                    };
                    assert_eq!(end.window.t_to, r.left.t_to);
                    let covered = corpus.iter().filter(|e| end.window.contains(e.created_at));
                    assert!(covered.clone().all(|e| r.seen.contains(&e.id)), "{end:?}");
                    assert!(
                        matches!(end.status, Status::Ok | Status::NoCredit),
                        "{end:?}"
                    );
                    r.left.t_to = end.window.t_from;
                }
                turn.moved = from - r.left.t_to;
                r.turns.push(turn);
            }
        });
        let epochs = async {
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                held.borrow_mut().clear();
            }
        };
        tokio::select! {
            _ = futures_util::future::join_all(walks) => {}
            () = epochs => {}
            () = tokio::time::sleep(HALF_HOUR) => panic!("part {n} does not end"),
        }
        held.borrow_mut().clear();
        assert_eq!(pool.in_use(PoolKind::History), 0, "part {n}");
        tokio::time::sleep_until(start + HALF_HOUR).await;
    }
    readings.into_iter().map(|r| r.turns).collect()
}

/// Events of `bytes` bytes of JSON, one a second.
fn events_of(bytes: usize, n: u64) -> Vec<bigbrotr_core::Event> {
    (0..n)
        .map(|n| fixtures::sized_at(bytes, SYNTHETIC_BASE + n))
        .collect()
}

/// Progress under a monthly traffic limit (docs/spec/flow.md#transfer): the parts of the quota are smaller than what the
/// open walks read between two spot checks, and there is room for half of them, so each part ends with walks in a page and
/// walks that wait for one. A relay that got a turn in a part covers more after it, but for one turn, which shows that its
/// events are larger than the start value; and what a relay brings again is the page of that turn, and at each turn the
/// second at which the walk before stopped. Source of truth: the corpora, and the copies of the parts before.
#[tokio::test(start_paused = true)]
async fn parts_of_the_quota_move_each_walk() {
    let small = fixtures::synthetic(20_000);
    let (middle, large) = (events_of(2_500, 6_000), events_of(5_000, 4_000));
    let corpora: Vec<_> = [
        &small, &middle, &small, &large, &small, &middle, &small, &large,
    ]
    .map(Clone::clone)
    .to_vec();
    let got = parts_of_the_quota(&corpora, 4, (12, 2_000_000)).await;
    for (n, turns) in got.iter().enumerate() {
        let had: Vec<&Turn> = turns.iter().filter(|t| t.copies > 0).collect();
        assert!(had.len() >= 3, "relay {n}: {turns:?}");
        let still = had.iter().filter(|t| t.moved == 0).count();
        assert!(still <= 1, "relay {n}: {turns:?}");
        // The one page that was cut, and at each turn the second at which the walk before it stopped.
        let again: usize = turns.iter().map(|t| t.again).sum();
        assert!(again <= PAGE_START + 10 * had.len(), "relay {n}: {turns:?}");
    }
}

/// Hostile: each event of the relay has the largest size, 512 KiB, twice a part of the quota, so each part has one page.
/// The first one, of 500 events, is cut; the next walk asks what came of it, and its reservation holds that, so it comes
/// whole whatever the credit does meanwhile: each part but the first covers one second more, and the history of the relay
/// ends. Source of truth: the corpus.
#[tokio::test(start_paused = true)]
async fn event_larger_than_a_part_of_the_quota() {
    const EVENTS: u64 = 12;
    let corpus = events_of(512 << 10, EVENTS);
    let got = parts_of_the_quota(&[corpus], 1, (2 * 12, 256 << 10)).await;
    let turns = &got[0];
    assert!(turns.iter().skip(1).all(|t| t.moved > 0), "{turns:?}");
    assert_eq!(turns.iter().map(|t| t.moved).sum::<u64>(), EVENTS);
}

/// Hostile: the relay is known to cut at 20 events, so a page reserves 50 kB, and below the one or three small events of its
/// newest second it has one of 100 kB. The first page is cut at that one; the next walk asks one event more than came, and
/// its reservation holds them all, whatever the credit does meanwhile, so it gets below them. Source of truth: the corpus.
#[tokio::test(start_paused = true)]
async fn event_much_larger_than_the_ones_before_it() {
    const TOP: u64 = SYNTHETIC_BASE + 20;
    for newest in [vec![10_000], vec![1_000, 1_001, 1_002]] {
        let small = (0..18).map(|n| fixtures::sized_at(1_000, SYNTHETIC_BASE + n));
        let large = fixtures::sized_at(100_000, TOP - 2);
        let top = newest.iter().map(|b| fixtures::sized_at(*b, TOP - 1));
        let corpus: Vec<_> = small.chain([large]).chain(top).collect();
        // Slow, so the credit is 0 before the second event comes.
        let slow = Hostile::Slow {
            bytes_per_s: 10_000,
        };
        let net = replay(config_replay(corpus, vec![slow])).await;
        let mut run = spawn_kept(net.addr(0), 20, limits());
        let mut left = Window {
            t_from: SYNTHETIC_BASE,
            t_to: TOP,
        };
        let mut ends = Vec::new();
        for session in 101..111 {
            run.pool.credit().set(POOL_BYTES);
            run.actor
                .history(left, Class::Paged, SessionId(session), None);
            let end = loop {
                match run.next().await {
                    Report::Copy { .. } => _ = run.pool.credit().set(0),
                    Report::Checkpoint { session, .. } => {
                        run.actor.check(session, Vec::new());
                    }
                    Report::SessionEnd(end) => break end,
                    _ => {}
                }
            };
            left.t_to = end.window.t_from;
            ends.push(TOP - left.t_to);
            if left.is_empty() {
                break;
            }
        }
        assert!(ends[1] > 0, "{newest:?}: covered after each walk: {ends:?}");
        assert!(left.is_empty(), "{newest:?}: {ends:?}");
    }
}

/// Restricted: a part of the quota that is used within the first step of the credit, 5% of the smallest history cap of
/// 60 MB (docs/spec/flow.md#governor), with a relay whose events have 8 kB: what a page of it reserves fits in that step, so
/// each part covers more. Source of truth: the corpus, one event a second.
#[tokio::test(start_paused = true)]
async fn the_first_credit_holds_a_page_of_large_events() {
    const CAP: u64 = 60_000_000;
    const EVENTS: u64 = 1_500;
    let net = replay(config_replay(events_of(8_000, EVENTS), Vec::new())).await;
    let pool = Pool::new(POOL_BYTES, CAP, POOL_BYTES);
    let mut run = spawn_in(net.addr(0), pool.clone(), limits());
    let mut left = Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + EVENTS,
    };
    let mut moved = Vec::new();
    for session in 101..106 {
        let mut held = Vec::new();
        pool.credit().set(CAP / 20);
        run.actor
            .history(left, Class::Paged, SessionId(session), None);
        // The next tick of the governor finds the part used.
        let tick = tokio::time::sleep(Duration::from_secs(10));
        tokio::pin!(tick);
        let end = loop {
            tokio::select! {
                report = run.next() => match report {
                    Report::Copy { permit, .. } => held.push(permit),
                    Report::Checkpoint { session, .. } => {
                        run.actor.check(session, Vec::new());
                    }
                    Report::SessionEnd(end) => break end,
                    _ => {}
                },
                () = &mut tick, if pool.credit().get() > 0 => {
                    pool.credit().set(0);
                }
            }
        };
        moved.push(left.t_to - end.window.t_from);
        left.t_to = end.window.t_from;
        drop(held);
    }
    assert!(moved[1..].iter().all(|s| *s > 0), "{moved:?}");
}
