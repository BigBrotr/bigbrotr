use bigbrotr_core::reading::{End, Reason};
use bigbrotr_core::refusal::Closed;
use bigbrotr_core::{Kind, KindRuns, Window};
use bigbrotr_net::actor::Part;
use bigbrotr_store::writer::LookedAt;

use super::{AHEAD, Asks, Came, Course, Job, Of, Wants, Why};

const HOUR: u64 = 3_600;
const DAY: u64 = 86_400;
const NOW: u64 = 1_000 * DAY;
const SINCE: u64 = 900 * DAY;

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
    }
}

fn heard(from: u64, until: u64) -> LookedAt {
    let ms = |t: u64| i64::try_from(t * 1_000).unwrap();
    LookedAt::Heard {
        from_ms: ms(from),
        until_ms: ms(until),
    }
}

fn came(end: End) -> Came {
    Came {
        end,
        is_our_fault: false,
        has_lists: None,
    }
}

/// A relay that gives nothing from before `floor`, and says so each time.
struct Refuses {
    course: Course,
    floor: u64,
    now: u64,
}

impl Refuses {
    fn turn(&mut self) -> Option<Asks> {
        let asks = self.course.next(None, &wants(), self.now)?;
        self.course.began(asks, self.now);
        let end = match asks.window.t_from >= self.floor {
            true => End::Complete,
            false => End::Short {
                reached: self.floor.min(asks.window.t_to),
                reason: Reason::TooOld,
            },
        };
        let window = end.read(asks.window);
        if !window.is_empty() {
            self.course
                .looked(read(window, self.now), &KindRuns::all(), &wants());
        }
        self.course.ended(came(end), &wants(), self.now)
    }
}

/// The second that a relay does not let us pass is asked less and less often, up to once a day; what is above it is read
/// each hour all the while.
#[test]
fn a_relay_that_refuses_old_events_gives_the_new_ones() {
    let floor = NOW - 30 * DAY;
    let mut r = Refuses {
        course: Course::default(),
        floor,
        now: NOW,
    };
    let (mut old, mut new) = (0, 0);
    while r.now < NOW + 40 * DAY {
        while let Some(asks) = r.turn() {
            assert!(
                asks.proof >= floor || asks.window.t_from < floor,
                "{asks:?}"
            );
            match asks.window.t_from < floor {
                true => old += 1,
                false => new += u64::from(asks.of == Of::Due(Why::New)),
            }
        }
        r.now += 60;
    }
    assert!((40..60).contains(&old), "{old}");
    // Once an hour, from the first one on.
    assert!((40 * 24 - 1..=40 * 24 + 1).contains(&new), "{new}");
    assert_eq!(r.course.stuck().map(|s| s.0), Some(Reason::TooOld));
    // An hour after the last one is due again now.
    while r.turn().is_some() {}
    let left = r.course.left(&wants(), r.now);
    assert_eq!(left, [w(SINCE, floor)]);

    // It gives them after all.
    (r.floor, r.now) = (0, r.now + DAY);
    while r.turn().is_some() {}
    assert_eq!(
        (r.course.stuck(), r.course.left(&wants(), r.now)),
        (None, vec![])
    );
}

/// A relay that is away is tried after a minute, then after as long as it is away. A fault of ours leaves no mark.
#[test]
fn a_relay_that_is_away_rests() {
    let mut course = Course::default();
    let lost = End::Short {
        reached: u64::MAX,
        reason: Reason::ConnectionLost,
    };
    let mut tries = Vec::new();
    for now in (NOW..NOW + 10 * DAY).step_by(60) {
        if let Some(asks) = course.next(None, &wants(), now) {
            tries.push((now - NOW) / 60);
            course.began(asks, now);
            course.ended(came(lost), &wants(), now);
        }
    }
    assert_eq!(tries[..8], [0, 1, 2, 4, 8, 16, 32, 64]);
    // Then once a day.
    assert!((18..22).contains(&tries.len()), "{tries:?}");

    let mut course = Course::default();
    for now in NOW..NOW + 5 {
        let asks = course.next(None, &wants(), now).unwrap();
        course.began(asks, now);
        assert_eq!(course.next(None, &wants(), now), None);
        let ours = Came {
            is_our_fault: true,
            ..came(lost)
        };
        course.ended(ours, &wants(), now);
        assert_eq!(course.stuck(), None);
    }
}

/// A window of the operator goes before all, also while the relay rests; once it was asked it rests too.
#[test]
fn a_window_of_the_operator_goes_first() {
    let mut course = Course::default();
    let said = End::Short {
        reached: u64::MAX,
        reason: Reason::Said(Closed::RateLimited),
    };
    let asks = course.next(None, &wants(), NOW).unwrap();
    course.began(asks, NOW);
    course.ended(came(said), &wants(), NOW);
    assert_eq!(course.next(None, &wants(), NOW + 59), None);
    let mut job = Job {
        id: 7,
        window: w(10 * DAY, 20 * DAY),
        is_tried: false,
    };
    let asks = course.next(Some(job), &wants(), NOW + 59).unwrap();
    assert_eq!((asks.of, asks.window), (Of::Job(7), job.window));
    job.is_tried = true;
    assert_eq!(course.next(Some(job), &wants(), NOW + 59), None);
    assert!(course.next(Some(job), &wants(), NOW + 60).is_some());
}

/// Live that hears now, a gap and the present state from before the first second of history. A question of fewer kinds
/// leaves a time open.
#[test]
fn each_part_is_asked_by_what_was_looked_at() {
    let (mut course, wants) = (Course::default(), wants());
    let some: KindRuns = [Kind(0), Kind(3), Kind(7)].into_iter().collect();
    course.looked(read(w(SINCE, NOW), NOW), &KindRuns::all(), &wants);
    course.looked(read(w(0, NOW), NOW), &some, &wants);
    course.hears(NOW, &KindRuns::all(), &wants);
    assert_eq!(course.next(None, &wants, NOW + 20 * HOUR), None);
    course.looked(heard(NOW, NOW + 20 * HOUR), &KindRuns::all(), &wants);
    course.hears(NOW + 21 * HOUR, &some, &wants);
    // Live asks some kinds alone: the hours count as not heard.
    let asks = course.next(None, &wants, NOW + 30 * HOUR).unwrap();
    assert_eq!(
        (asks.part, asks.window.t_to),
        (Part::All, NOW + 30 * HOUR + AHEAD)
    );

    let mut course = Course::default();
    course.looked(read(w(SINCE, NOW), NOW), &KindRuns::all(), &wants);
    let asks = course.next(None, &wants, NOW).unwrap();
    assert_eq!((asks.part, asks.window), (Part::Present, w(0, SINCE)));
    // It is read again within a month, like all the rest.
    let some = wants.present.clone().unwrap();
    course.looked(read(w(0, SINCE), NOW), &some, &wants);
    let of = |now| course.next(None, &wants, now).map(|a| a.part);
    assert_eq!(of(NOW), None);
    course.looked(heard(NOW, NOW + 40 * DAY), &KindRuns::all(), &wants);
    course.looked(
        read(w(SINCE, NOW + 39 * DAY), NOW + 39 * DAY),
        &KindRuns::all(),
        &wants,
    );
    assert_eq!(
        course
            .next(None, &wants, NOW + 39 * DAY)
            .map(|a| (a.part, a.of)),
        Some((Part::Present, Of::Due(Why::Again)))
    );
    let none = Wants {
        present: None,
        ..wants.clone()
    };
    assert_eq!(course.next(None, &none, NOW), None);
    let off = Wants {
        since: None,
        ..wants
    };
    assert_eq!(Course::default().next(None, &off, NOW), None);
}
