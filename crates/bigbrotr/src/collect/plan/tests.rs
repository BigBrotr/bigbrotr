use bigbrotr_core::reading::{End, Reason};
use bigbrotr_core::refusal::Closed;
use bigbrotr_core::{Access, Kind, KindRuns, RelayId, Window};
use bigbrotr_net::actor::Part;
use bigbrotr_store::presence::Lost;
use bigbrotr_store::writer::{Looked, LookedAt};
use proptest::prelude::*;

use super::{AHEAD, Asks, Brought, Came, DAY, Job, Of, ReadingPlan, Wants, Why};
use crate::collect::due::HOUR;

const NOW: u64 = 1_000 * DAY;
const SINCE: u64 = 960 * DAY;

fn wants() -> Wants {
    Wants {
        since: Some(SINCE),
        all: [Kind(0), Kind(1), Kind(3)].into_iter().collect(),
        present: Some([Kind(0), Kind(3)].into_iter().collect()),
        again: 25,
    }
}

fn w(t_from: u64, t_to: u64) -> Window {
    Window { t_from, t_to }
}

fn read(window: Window, at: u64) -> LookedAt {
    LookedAt::Read {
        window,
        started_ms: i64::try_from(at * 1_000).unwrap(),
        ended_ms: i64::try_from(at * 1_000).unwrap(),
        not_given: 0,
    }
}

fn heard(from: u64, until: u64) -> LookedAt {
    let ms = |t: u64| i64::try_from(t * 1_000).unwrap();
    LookedAt::Heard {
        from_ms: ms(from),
        until_ms: ms(until),
    }
}

/// How a reading ended of a relay that gave events, but none that the record did not have.
fn came(end: End) -> Came {
    Came {
        end,
        brought: Brought::Known,
        is_our_fault: false,
        has_lists: None,
    }
}

/// A relay that gives nothing at all is asked after a minute, then after as long as that lasts, and never less than twice a day.
/// A fault of ours leaves no mark.
#[test]
fn a_relay_that_is_away_is_asked_less_and_less_often() {
    let lost = End::Short {
        reached: u64::MAX,
        reason: Reason::ConnectionLost,
    };
    let lost = Came {
        brought: Brought::Nothing,
        ..came(lost)
    };
    let mut plan = ReadingPlan::default();
    let mut tries = Vec::new();
    for now in (NOW..NOW + 10 * DAY).step_by(60) {
        if let Some(asks) = plan.next(None, &wants(), now) {
            tries.push((now - NOW) / 60);
            plan.began(asks, now);
            plan.ended(lost, &wants(), now);
        }
    }
    assert_eq!(tries[..8], [0, 1, 2, 4, 8, 16, 32, 64]);
    assert!((28..32).contains(&tries.len()), "{tries:?}");
    // The first answer ends that, and all of its time is due.
    let asks = plan.next(None, &wants(), NOW + 20 * DAY).unwrap();
    assert_eq!(asks.window.t_from, SINCE);
    plan.began(asks, NOW + 20 * DAY);
    plan.ended(came(lost.end), &wants(), NOW + 20 * DAY);
    assert_eq!(plan.stuck().map(|s| s.1), Some(NOW + 20 * DAY + HOUR));

    let mut plan = ReadingPlan::default();
    for now in NOW..NOW + 5 {
        let asks = plan.next(None, &wants(), now).unwrap();
        plan.began(asks, now);
        assert_eq!(plan.next(None, &wants(), now), None);
        let ours = Came {
            is_our_fault: true,
            ..lost
        };
        plan.ended(ours, &wants(), now);
        assert_eq!(plan.stuck(), None);
    }
}

/// What a clock wrote that was a year ahead for an hour holds nothing back once it is right: no reading again, no lists, no rest
/// of the relay, and no place behind the others.
#[test]
fn a_clock_that_was_wrong_holds_nothing_back() {
    let (mut plan, wants, wrong) = (ReadingPlan::default(), wants(), NOW + 365 * DAY);
    plan.looked(read(w(0, NOW), NOW), &KindRuns::all(), &wants);
    let asks = Asks {
        part: Part::All,
        window: w(SINCE, NOW),
        of: Of::Due(Why::Again),
    };
    plan.began(asks, wrong);
    let lost = End::Short {
        reached: u64::MAX,
        reason: Reason::ConnectionLost,
    };
    let lost = Came {
        brought: Brought::Nothing,
        has_lists: Some(false),
        ..came(lost)
    };
    plan.ended(lost, &wants, wrong + 60);
    let now = NOW + 2 * DAY;
    plan.hears(NOW, &KindRuns::all(), &wants);
    let next = plan.next(None, &wants, now).map(|a| a.of);
    assert_eq!(next, Some(Of::Due(Why::Again)));
    assert!(plan.has_lists(now) && plan.waits_since(now) == 0);
}

/// A window of the operator goes before all, also while the relay rests; once it was asked it rests too.
#[test]
fn a_window_of_the_operator_goes_first() {
    let mut plan = ReadingPlan::default();
    let said = End::Short {
        reached: u64::MAX,
        reason: Reason::Said(Closed::RateLimited),
    };
    let said = Came {
        brought: Brought::Nothing,
        ..came(said)
    };
    let asks = plan.next(None, &wants(), NOW).unwrap();
    plan.began(asks, NOW);
    plan.ended(said, &wants(), NOW);
    assert_eq!(plan.next(None, &wants(), NOW + 59), None);
    let mut job = Job {
        id: 7,
        window: w(10 * DAY, 20 * DAY),
        is_tried: false,
    };
    let asks = plan.next(Some(job), &wants(), NOW + 59).unwrap();
    assert_eq!((asks.of, asks.window), (Of::Job(7), job.window));
    job.is_tried = true;
    assert_eq!(plan.next(Some(job), &wants(), NOW + 59), None);
    assert!(plan.next(Some(job), &wants(), NOW + 60).is_some());
}

/// The end of a reading speaks of the window as it was cut, not as it was ordered: the rest is asked after it.
#[test]
fn a_window_that_was_cut_ends_where_it_was_cut() {
    let mut plan = ReadingPlan::default();
    let mut asks = plan.next(None, &wants(), NOW).unwrap();
    plan.began(asks, NOW);
    asks.window.t_from = NOW - DAY;
    plan.began(asks, NOW);
    assert_eq!(plan.ended(came(End::Complete), &wants(), NOW), Some(asks));
}

/// Live that hears now, a gap and the present state from before the first second of history. A question of fewer kinds
/// leaves a time open.
#[test]
fn each_part_is_asked_by_what_was_looked_at() {
    let (mut plan, wants) = (ReadingPlan::default(), wants());
    let some: KindRuns = [Kind(0), Kind(3), Kind(7)].into_iter().collect();
    plan.looked(read(w(SINCE, NOW), NOW), &KindRuns::all(), &wants);
    plan.looked(read(w(0, NOW), NOW), &some, &wants);
    plan.hears(NOW, &KindRuns::all(), &wants);
    assert_eq!(plan.next(None, &wants, NOW + 20 * HOUR), None);
    plan.looked(heard(NOW, NOW + 20 * HOUR), &KindRuns::all(), &wants);
    plan.hears(NOW + 21 * HOUR, &some, &wants);
    // Live asks some kinds alone: the hours count as not heard.
    let asks = plan.next(None, &wants, NOW + 30 * HOUR).unwrap();
    assert_eq!(
        (asks.part, asks.window.t_to),
        (Part::All, NOW + 30 * HOUR + AHEAD)
    );

    let mut plan = ReadingPlan::default();
    plan.looked(read(w(SINCE, NOW), NOW), &KindRuns::all(), &wants);
    let asks = plan.next(None, &wants, NOW).unwrap();
    assert_eq!((asks.part, asks.window), (Part::Present, w(0, SINCE)));
    // It is read again within a month, like all the rest.
    let some = wants.present.clone().unwrap();
    plan.looked(read(w(0, SINCE), NOW), &some, &wants);
    let of = |now| plan.next(None, &wants, now).map(|a| a.part);
    assert_eq!(of(NOW), None);
    let later = NOW + 39 * DAY;
    plan.looked(read(w(SINCE, later), later), &KindRuns::all(), &wants);
    assert_eq!(
        plan.next(None, &wants, later).map(|a| (a.part, a.of)),
        Some((Part::Present, Of::Due(Why::Again)))
    );
    let none = Wants {
        present: None,
        ..wants.clone()
    };
    assert_eq!(plan.next(None, &none, later), None);
    let off = Wants {
        since: None,
        ..wants
    };
    assert_eq!(ReadingPlan::default().next(None, &off, NOW), None);
}

/// A relay that breaks off goes on at once when it brought something new, and waits a minute when it did not, however far it
/// read; a turn that was over is no break.
#[test]
fn a_relay_that_breaks_off_with_nothing_new_waits_a_minute() {
    let asked = |brought, reason, reads: u64| {
        let (mut plan, mut asked) = (ReadingPlan::default(), 0);
        for now in NOW..NOW + HOUR {
            if let Some(asks) = plan.next(None, &wants(), now) {
                asked += 1;
                let reached = asks.window.t_to - reads;
                plan.began(asks, now);
                plan.looked(
                    read(w(reached, asks.window.t_to), now),
                    &KindRuns::all(),
                    &wants(),
                );
                let end = End::Short { reached, reason };
                let came = Came {
                    brought,
                    ..came(end)
                };
                plan.ended(came, &wants(), now);
            }
        }
        asked
    };
    assert_eq!(asked(Brought::New, Reason::NoAnswer, 0), HOUR);
    assert_eq!(asked(Brought::New, Reason::ConnectionLost, 2), HOUR);
    assert_eq!(asked(Brought::Known, Reason::ConnectionLost, 2), 60);
    assert_eq!(asked(Brought::Nothing, Reason::ConnectionLost, 2), 60);
    assert_eq!(asked(Brought::Known, Reason::TurnOver, 2), HOUR);
}

/// What a relay does with a time.
#[derive(Clone, Copy, Debug)]
enum Does {
    /// A turn reads so many seconds of it.
    Slow(u64),
    /// No question of it has an end; others have one.
    Breaks,
    /// It says no, and no other question goes out in this turn.
    Refuses,
    /// The turn is over with nothing of it read.
    Hangs,
}

/// A relay as its course sees it. The rest of its time comes in one turn of a minute.
struct Made {
    places: Vec<(Window, Does)>,
    plan: ReadingPlan,
    now: u64,
    /// When each second from `SINCE` on was read last; 0: never.
    read: Vec<u64>,
    /// The turns that gave nothing.
    vain: u64,
    /// When its newest second was read last, and how long that was ago at most.
    fresh: u64,
    stale: u64,
}

impl Made {
    fn new(places: &[(Window, Does)]) -> Made {
        Made {
            places: places.to_vec(),
            plan: ReadingPlan::default(),
            now: NOW,
            read: vec![0; usize::try_from(NOW - SINCE).unwrap()],
            vain: 0,
            fresh: NOW,
            stale: 0,
        }
    }

    /// How a turn on `window` ends, and how long it takes.
    fn turn(&self, window: Window) -> (End, u64) {
        let met = |(w, _): &&(Window, Does)| w.t_from < window.t_to && window.t_from < w.t_to;
        let place = self.places.iter().filter(met).max_by_key(|(w, _)| w.t_to);
        let Some((w, does)) = place else {
            return (End::Complete, 60);
        };
        let top = window.t_to.min(w.t_to);
        let (reached, reason, takes) = match does {
            Does::Slow(reach) => {
                let low = window.t_from.max(w.t_from);
                (low.max(top.saturating_sub(*reach)), Reason::TurnOver, 900)
            }
            Does::Breaks => (top, Reason::NoAnswer, 300),
            Does::Refuses => (top, Reason::Said(Closed::AuthRequired), 2),
            Does::Hangs => (top, Reason::TurnOver, 900),
        };
        (End::Short { reached, reason }, takes)
    }

    fn runs(&mut self, until: u64) {
        while self.now < until {
            let Some(asks) = self.plan.next(None, &wants(), self.now) else {
                self.now += 600;
                continue;
            };
            let began = self.now;
            if asks.window.t_to > began {
                self.stale = self.stale.max(began - self.fresh);
                self.fresh = began;
            }
            self.plan.began(asks, began);
            let (end, takes) = self.turn(asks.window);
            let got = end.read(asks.window);
            self.vain += u64::from(got.is_empty());
            if !got.is_empty() {
                let at = read(got, began);
                self.plan.looked(at, &KindRuns::all(), &wants());
            }
            let seconds = self.seconds(got);
            self.read[seconds].fill(began);
            self.now += takes;
            self.plan.ended(came(end), &wants(), self.now);
        }
    }

    /// The part of `read` that is of `window`.
    fn seconds(&self, window: Window) -> std::ops::Range<usize> {
        let at = |t: u64| usize::try_from(t.saturating_sub(SINCE)).unwrap();
        at(window.t_from).min(self.read.len())..at(window.t_to).min(self.read.len())
    }

    /// How long ago the time outside of the places was read, at worst; `None`: some of it never.
    fn worst(&self) -> Option<u64> {
        let mut read = self.read.clone();
        for (w, _) in &self.places {
            let place = self.seconds(*w);
            read[place].fill(self.now);
        }
        let oldest = read.into_iter().min().filter(|at| *at > 0)?;
        Some(self.now - oldest)
    }
}

/// A time where a relay is slow, bad or refuses holds up no other: each one is read soon, and again within the longest rest and
/// what the bad time itself takes. When the relay gives that too, it is read.
#[test]
fn a_bad_time_holds_up_no_other() {
    let day = |n: u64| w(SINCE + n * DAY, SINCE + (n + 1) * DAY);
    let at = SINCE + 20 * DAY;
    let places = |n: u64, far: u64, length: u64, does| -> Vec<(Window, Does)> {
        let from = |n| SINCE + (5 + n * far) * DAY;
        (0..n)
            .map(|n| (w(from(n), from(n) + length), does))
            .collect()
    };
    let last_hours = w(NOW - 4 * HOUR, NOW + HOUR);
    let cases: [(&str, Vec<(Window, Does)>); 9] = [
        ("a day of 24 turns", vec![(day(20), Does::Slow(HOUR))]),
        (
            "a day that a turn nearly reads",
            vec![(day(20), Does::Slow(23 * HOUR))],
        ),
        ("one day refused", vec![(day(20), Does::Refuses)]),
        ("all below refused", vec![(w(0, at), Does::Refuses)]),
        ("an hour that breaks", places(1, 0, HOUR, Does::Breaks)),
        ("ten places of ten seconds", places(10, 3, 10, Does::Breaks)),
        (
            "a minute that takes each turn",
            places(1, 0, 60, Does::Hangs),
        ),
        ("ten minutes a turn", vec![(last_hours, Does::Slow(600))]),
        (
            "one silent, one slow",
            vec![(day(10), Does::Breaks), (day(25), Does::Slow(2 * HOUR))],
        ),
    ];
    for (what, places) in cases {
        let mut m = Made::new(&places);
        m.runs(NOW + 2 * DAY);
        assert!(
            m.worst().is_some(),
            "{what}: a time was not read in two days"
        );
        m.runs(NOW + 70 * DAY);
        let worst = m.worst().map(|age| age / DAY);
        assert!(
            worst.is_some_and(|days| days <= 35),
            "{what}: {worst:?} days"
        );
        assert!(m.stale < 2 * HOUR, "{what}: {} s without a look", m.stale);
        // What gives nothing is asked less and less often.
        let most = 70 * 10 * u64::try_from(places.len()).unwrap();
        assert!(m.vain < most, "{what}: {} in vain", m.vain);
        m.places.clear();
        m.runs(m.now + 31 * DAY);
        assert_eq!(m.plan.stuck(), None, "{what}");
        let left = m.plan.left(&wants(), m.now);
        assert!(left.iter().all(|w| w.t_from > m.now - 2 * HOUR), "{what}");
    }
}

/// What the record lost of days `from` to `to`, known to whoever looked until the second `at`.
fn lost(from: u64, to: u64, kinds: &[u16], at: u64) -> Lost {
    Lost {
        window: w(from * DAY, to * DAY),
        kinds: kinds.iter().copied().map(Kind).collect(),
        from_ms: 0,
        until_ms: i64::try_from(at * 1_000).unwrap(),
    }
}

/// The plan of a start that finds these looks in the record, and what it lost since.
fn started(looks: Vec<LookedAt>, lost: &[Lost]) -> ReadingPlan {
    let mut plan = ReadingPlan::default();
    for at in looks {
        let look = Looked {
            relay: RelayId(1),
            access: Access::Anon,
            kinds: KindRuns::all(),
            at,
        };
        for l in look.left(lost) {
            plan.looked(l.at, &l.kinds, &wants());
        }
    }
    plan
}

/// All that `plan` asks at `now`, without what it asks again.
fn unread(plan: &ReadingPlan, now: u64) -> Vec<Window> {
    let mut windows = plan.left(&wants(), now);
    windows.sort_unstable_by_key(|w| w.t_from);
    windows
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(5_000))]

    /// A start asks again what was lost since somebody looked at it, and nothing else. Source of truth: a day is known when
    /// somebody looked at it after the last loss of a kind that is wanted.
    #[test]
    fn a_start_asks_again_what_was_lost(
        // one each hour: a look at some days, or a loss of some days and one kind
        acts in prop::collection::vec((any::<bool>(), 0..40_u64, 1..30_u64, prop::sample::select(vec![1_u16, 3, 7])), 1..12),
    ) {
        let first = SINCE / DAY;
        let mut known = [false; 40];
        let (mut looks, mut losses) = (Vec::new(), Vec::new());
        for (n, (is_loss, from, days, kind)) in (0..).zip(&acts) {
            let (at, to) = (NOW + n * HOUR, (from + days).min(40));
            let of = usize::try_from(*from).unwrap()..usize::try_from(to).unwrap();
            if *is_loss {
                losses.push(lost(first + from, first + to, &[*kind], at));
                if wants().all.contains(Kind(*kind)) {
                    known[of].fill(false);
                }
            } else {
                looks.push(read(w((first + from) * DAY, (first + to) * DAY), at + 1));
                known[of].fill(true);
            }
        }
        let asked = unread(&started(looks, &losses), NOW + 20 * HOUR);
        for (day, known) in (first..).zip(&known) {
            let noon = day * DAY + 12 * HOUR;
            let is_asked = asked.iter().any(|w| w.contains(noon));
            prop_assert_eq!(is_asked, !known, "day {} of {:?}, asked {:?}", day, acts, asked);
        }
    }
}

/// What live heard within a time that is lost counts no more, and the rest of the session does.
#[test]
fn a_session_counts_from_behind_a_loss() {
    let gone = lost(0, 990, &[1], NOW);
    for (until, asked) in [(NOW, w(SINCE, 990 * DAY)), (980 * DAY, w(SINCE, NOW))] {
        let plan = started(vec![heard(970 * DAY, until)], std::slice::from_ref(&gone));
        assert_eq!(unread(&plan, NOW), [asked], "until {until}");
    }
}
