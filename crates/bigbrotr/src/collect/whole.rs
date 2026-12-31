//! The three rules together on made relays: live with gaps, the past, reading again, vanished and dropped events, and a
//! kill between any two writes. The relay knows what is true.

use std::collections::{HashMap, HashSet};
use std::thread;

use bigbrotr_core::{Access, EventId, Kind, Window};
use bigbrotr_net::reading::{EVENTS, Next, Question, Reading};

use super::changes::{Asked, Known, Missing};
use super::due::{self, Now, Times, Why};

const HOUR: u64 = 3_600;
const DAY: u64 = 86_400;
const START: u64 = 30 * DAY;
const END: u64 = 75 * DAY;
/// The seconds that each question takes.
const ANSWER: u64 = 2;

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let x = self.0 ^ (self.0 >> 33);
        (x.wrapping_mul(0xff51_afd7_ed55_8ccd) >> 11) % n
    }

    fn of<T: Copy>(&mut self, these: &[T]) -> T {
        these[usize::try_from(self.below(u64::try_from(these.len()).unwrap())).unwrap()]
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
enum Sort {
    Good,
    /// It keeps 12 days.
    Drops,
    /// For hours it gives empty answers, or none.
    Trouble,
    /// One answer in ten has no end.
    Breaks,
    /// 700 events of one second.
    Burst,
    /// It leaves out one event in a hundred, each time others.
    Skips,
}

struct Event {
    created_at: u64,
    id: EventId,
    arrives: u64,
    /// It is not there from the first to the second of these.
    away: (u64, u64),
}

struct Relay {
    sort: Sort,
    /// The newest first.
    events: Vec<Event>,
    cut: usize,
    ill: Vec<(u64, u64)>,
}

impl Relay {
    fn new(sort: Sort, r: &mut Rng) -> Relay {
        let a_day = r.of(&[5, 60, 900]);
        let mut events = Vec::new();
        let mut add = |created_at, arrives, away| {
            let mut id = [0; 32];
            id[..8].copy_from_slice(&u64::try_from(events.len()).unwrap().to_le_bytes());
            events.push(Event {
                created_at,
                id: EventId(id),
                arrives,
                away,
            });
        };
        for _ in 0..a_day * END / DAY {
            let created_at = r.below(END);
            let late = match r.below(14) {
                0 => {
                    let most = r.of(&[HOUR, DAY, 5 * DAY, 20 * DAY]);
                    r.below(most)
                }
                _ => 0,
            };
            let arrives = created_at + late;
            let away = match r.below(33) {
                0 => {
                    let goes = arrives + 1 + r.below(20 * DAY);
                    let back = if r.one_in(3) {
                        goes + r.below(10 * DAY)
                    } else {
                        u64::MAX
                    };
                    (goes, back)
                }
                _ => (u64::MAX, u64::MAX),
            };
            add(created_at, arrives, away);
        }
        if sort == Sort::Burst {
            let at = END / 2 + r.below(END / 3);
            (0..700).for_each(|_| add(at, at, (u64::MAX, u64::MAX)));
        }
        events.sort_by_key(|e| std::cmp::Reverse(e.created_at));
        let ill = (0..6).map(|_| {
            let from = r.below(END);
            (from, from + r.of(&[HOUR / 2, 6 * HOUR, 40 * HOUR]))
        });
        let ill = if sort == Sort::Trouble {
            ill.collect()
        } else {
            Vec::new()
        };
        Relay {
            sort,
            events,
            cut: r.of(&[60, 300, 500]),
            ill,
        }
    }

    /// The events of a window.
    fn of(&self, w: Window) -> &[Event] {
        let from = self.events.partition_point(|e| e.created_at >= w.t_to);
        let to = self.events.partition_point(|e| e.created_at >= w.t_from);
        &self.events[from..to]
    }

    fn event(&self, k: &Known) -> &Event {
        let second = Window {
            t_from: k.created_at,
            t_to: k.created_at + 1,
        };
        self.of(second).iter().find(|e| e.id == k.id).unwrap()
    }

    fn has(&self, e: &Event, t: u64) -> bool {
        let dropped = self.sort == Sort::Drops && e.created_at + 12 * DAY < t;
        e.arrives <= t && !(e.away.0 <= t && t < e.away.1) && !dropped
    }

    /// `None`: the answer has no end.
    fn answer(&self, q: &Question, t: u64, r: &mut Rng) -> Option<Vec<&Event>> {
        if self.ill.iter().any(|(from, to)| (*from..*to).contains(&t)) {
            return r.one_in(2).then(Vec::new);
        }
        if self.sort == Sort::Breaks && r.one_in(10) {
            return None;
        }
        let first = self.events.partition_point(|e| e.created_at > q.until);
        let events = self.events[first..].iter();
        let events = events.take_while(|e| e.created_at >= q.since.unwrap_or(0));
        let events = events.filter(|e| self.has(e, t));
        let events = events.filter(|_| self.sort != Sort::Skips || !r.one_in(100));
        Some(events.take(q.limit.min(self.cut)).collect())
    }

    fn by_id(&self, ids: &[EventId], t: u64, r: &mut Rng) -> Option<HashSet<EventId>> {
        if self.ill.iter().any(|(from, to)| (*from..*to).contains(&t))
            || self.sort == Sort::Breaks && r.one_in(10)
        {
            return None;
        }
        let ids: HashSet<EventId> = ids.iter().copied().collect();
        let has = self
            .events
            .iter()
            .filter(|e| ids.contains(&e.id) && self.has(e, t));
        Some(
            has.map(|e| e.id)
                .filter(|_| self.sort != Sort::Skips || !r.one_in(100))
                .collect(),
        )
    }
}

/// What is on the disk.
#[derive(Default)]
struct Record {
    copies: HashMap<EventId, Known>,
    readings: Vec<(Window, u64)>,
    heard: Vec<(u64, u64)>,
}

impl Record {
    fn times(&self) -> Times {
        let mut times = Times::default();
        self.heard
            .iter()
            .for_each(|(from, to)| times.heard(*from, *to));
        self.readings
            .iter()
            .for_each(|(window, at)| times.read(*window, *at));
        times
    }

    fn got(&mut self, id: EventId, created_at: u64, t: u64) {
        self.copies.entry(id).or_insert(Known {
            created_at,
            id,
            kind: Kind(1),
            seq: 0,
            noticed_at_ms: ms(t),
            access: Access::Anon,
            only_announced: false,
        });
    }
}

fn ms(t: u64) -> i64 {
    i64::try_from(t).unwrap() * 1_000
}

#[derive(Default, Debug, Clone, Copy)]
struct Tally {
    judged: u64,
    /// Read, and an event that was there all the while is not in the record.
    lacks: u64,
    /// "Vanished", and it was there.
    false_gone: u64,
    /// The record says another state than the relay had.
    wrong_state: u64,
    /// An event that stayed was not found by twice its age when it came, and 3 days more.
    late: u64,
    changes: u64,
    named: u64,
    kills: u64,
    questions: u64,
}

struct Run<'a> {
    relay: &'a Relay,
    r: Rng,
    t: u64,
    record: Record,
    times: Times,
    /// The events by their arrival, and how many of them came.
    arrivals: Vec<&'a Event>,
    arrived: usize,
    /// Since when live is open; and until when it is down.
    opened: u64,
    down: u64,
    trouble: Option<u64>,
    again_from: u64,
    kills: bool,
    tally: Tally,
}

impl Run<'_> {
    fn passes(&mut self, seconds: u64) {
        self.t += seconds;
        while let Some(e) = self
            .arrivals
            .get(self.arrived)
            .filter(|e| e.arrives <= self.t)
        {
            self.arrived += 1;
            if self.down > e.arrives {
                continue;
            }
            if self.r.one_in(1_200) {
                self.record.heard.push((self.opened, e.arrives));
                self.times.heard(self.opened, e.arrives);
                self.down = e.arrives + self.r.of(&[60, HOUR, 9 * HOUR]);
                self.opened = self.down;
            } else if self.relay.has(e, e.arrives) {
                self.record.got(e.id, e.created_at, e.arrives);
            }
        }
        if self.opened < self.t {
            self.times.heard(self.opened, self.t);
        }
    }

    /// A kill comes before a write now and then: what is in memory goes.
    fn is_killed(&mut self, started: u64) -> bool {
        let killed = self.kills && self.r.one_in(120);
        if killed {
            self.tally.kills += 1;
            self.judge_disk(started);
            self.times = self.record.times();
            (self.trouble, self.again_from) = (None, 0);
        }
        killed
    }

    /// One turn of `window`; `false`: the relay is in trouble, or a kill came.
    fn read(&mut self, window: Window) -> bool {
        let started = self.t;
        let mut reading = Reading::new(window, None, EVENTS, due::proof(self.trouble, self.t));
        let mut came = HashMap::new();
        let mut settled = Vec::new();
        let mut ended = false;
        for _ in 0..300 {
            let q = match reading.next() {
                Next::Ask(q) => q.clone(),
                other => {
                    ended = *other == Next::Done;
                    break;
                }
            };
            self.tally.questions += 1;
            let answer = self.relay.answer(&q, self.t, &mut self.r);
            let events = answer.iter().flatten();
            for e in events {
                reading.event(e.id, e.created_at, Some(Kind(1)));
                came.insert(e.id, (e.created_at, Kind(1)));
            }
            match answer {
                Some(_) => settled.extend(reading.answered()),
                None => reading.broken(),
            }
            self.passes(ANSWER);
        }
        if self.is_killed(started) {
            return false;
        }
        came.iter()
            .for_each(|(id, (at, _))| self.record.got(*id, *at, self.t));

        // One stretch from second named to second named.
        let mut stretches: Vec<(Window, bool)> = Vec::new();
        for s in settled {
            match stretches.last_mut() {
                Some((above, true)) if s.is_read => above.t_from = s.window.t_from,
                _ => stretches.push((s.window, s.is_read)),
            }
        }
        for (window, is_read) in stretches {
            if is_read && !self.compare(window, started, &came) {
                return false;
            }
            self.tally.named += u64::from(!is_read);
            if self.is_killed(started) {
                return false;
            }
            self.record.readings.push((window, started));
            self.times.read(window, started);
            if is_read {
                self.judge(window, started);
            }
        }
        self.trouble = if reading.next() == &Next::Trouble {
            self.trouble.or(Some(self.t))
        } else {
            None
        };
        ended || self.trouble.is_none()
    }

    fn compare(
        &mut self,
        window: Window,
        started: u64,
        came: &HashMap<EventId, (u64, Kind)>,
    ) -> bool {
        let known = self.relay.of(window).iter();
        let known = known.filter_map(|e| self.record.copies.get(&e.id).copied());
        let known: Vec<Known> = known.collect();
        let asked = Asked {
            window,
            kinds: None,
            access: Access::Anon,
            by_neg: false,
            started_ms: ms(started),
        };
        let mut missing = Missing::new(&asked, &known, came);
        while let Some(ids) = missing.ask() {
            self.tally.questions += 1;
            let given = self.relay.by_id(&ids, self.t, &mut self.r);
            let at = self.t;
            self.passes(ANSWER);
            match given {
                Some(given) => missing.answered(&given),
                None => {
                    self.trouble = self.trouble.or(Some(at));
                    return false;
                }
            }
        }
        let changes = missing.changes(ms(self.t));
        if self.is_killed(started) {
            return false;
        }
        for k in changes.copies {
            self.tally.changes += 1;
            if k.seq % 2 == 1 {
                let e = self.relay.event(&k);
                self.tally.false_gone +=
                    u64::from(self.relay.has(e, started) && self.relay.has(e, self.t));
            }
            self.record.copies.insert(k.id, k);
        }
        true
    }

    /// What the relay had all through the reading is in the record, and there; what it lacked all the while is not there.
    fn judge(&mut self, window: Window, started: u64) {
        for e in self
            .relay
            .of(window)
            .iter()
            .filter(|e| e.arrives <= started)
        {
            let had = self.relay.has(e, started);
            let is_same = (self.relay.has(e, self.t) == had)
                && !(started..self.t).contains(&e.away.0)
                && !(started..self.t).contains(&e.away.1);
            if !is_same {
                continue;
            }
            self.tally.judged += 1;
            match self.record.copies.get(&e.id) {
                Some(k) => self.tally.wrong_state += u64::from((k.seq % 2 == 0) != had),
                None => self.tally.lacks += u64::from(had),
            }
        }
    }

    /// After a kill the disk alone speaks: what it says was read has to be true.
    fn judge_disk(&mut self, started: u64) {
        let of_this = |(window, at): &(Window, u64)| (*at == started).then_some(*window);
        let windows: Vec<Window> = self.record.readings.iter().filter_map(of_this).collect();
        let is_long = |w: &&Window| w.t_to - w.t_from > 1;
        for window in windows.iter().filter(is_long) {
            self.judge(*window, started);
        }
    }

    fn run(mut self) -> Tally {
        while self.t < END {
            let now = Now {
                now: self.t,
                since: 0,
                again: self.again_from <= self.t,
                longest: u64::MAX,
            };
            let Some((why, window)) = self.times.next(now) else {
                self.passes(HOUR);
                continue;
            };
            let began = self.t;
            let goes_on = self.read(window);
            if why == Why::Again {
                self.again_from = self.t + due::rest(self.t - began, 25);
            }
            if let Some(since) = self.trouble.filter(|_| !goes_on) {
                self.passes(due::wait(since, self.t));
            }
        }
        let named: HashSet<u64> = self
            .record
            .readings
            .iter()
            .map(|(w, _)| w)
            .filter(|w| w.t_to - w.t_from == 1)
            .map(|w| w.t_from)
            .collect();
        for e in &self.relay.events {
            let age = e.arrives - e.created_at;
            let is_due = e.created_at + 2 * age + 3 * DAY < self.t && e.arrives < self.t;
            let stayed =
                e.away.0 > self.t && self.relay.has(e, self.t) && self.relay.sort != Sort::Drops;
            let lacks = is_due
                && stayed
                && !named.contains(&e.created_at)
                && !self.record.copies.contains_key(&e.id);
            // A relay that is ill for days is behind by as long.
            self.tally.late +=
                u64::from(lacks && self.relay.ill.iter().all(|(_, to)| *to + 5 * DAY < self.t));
        }
        self.tally
    }
}

fn one(sort: Sort, seed: u64) -> Tally {
    let mut r = Rng(seed * 7_919 + 13);
    let relay = Relay::new(sort, &mut r);
    let mut arrivals: Vec<&Event> = relay.events.iter().filter(|e| e.arrives > START).collect();
    arrivals.sort_by_key(|e| e.arrives);
    let kills = seed % 2 == 1;
    Run {
        relay: &relay,
        r,
        t: START,
        record: Record::default(),
        times: Times::default(),
        arrivals,
        arrived: 0,
        opened: START,
        down: 0,
        trouble: None,
        again_from: 0,
        kills,
        tally: Tally::default(),
    }
    .run()
}

/// `runs` relays of a sort, on a few threads.
fn many(sort: Sort, runs: u64) -> Tally {
    const THREADS: u64 = 4;
    let part = |first| {
        (first..runs)
            .step_by(4)
            .map(|seed| one(sort, seed))
            .collect::<Vec<_>>()
    };
    let all = thread::scope(|s| {
        let parts: Vec<_> = (0..THREADS)
            .map(|first| s.spawn(move || part(first)))
            .collect();
        parts
            .into_iter()
            .flat_map(|p| p.join().unwrap())
            .collect::<Vec<_>>()
    });
    all.into_iter().fold(Tally::default(), |a, b| Tally {
        judged: a.judged + b.judged,
        lacks: a.lacks + b.lacks,
        false_gone: a.false_gone + b.false_gone,
        wrong_state: a.wrong_state + b.wrong_state,
        late: a.late + b.late,
        changes: a.changes + b.changes,
        named: a.named + b.named,
        kills: a.kills + b.kills,
        questions: a.questions + b.questions,
    })
}

const RUNS: u64 = 12;

fn holds(sort: Sort) -> Tally {
    let t = many(sort, RUNS);
    assert!(t.judged > 10_000 && t.changes > 0 && t.kills > 0, "{t:?}");
    assert_eq!(
        (t.lacks, t.false_gone, t.wrong_state, t.late),
        (0, 0, 0, 0),
        "{t:?}"
    );
    t
}

#[test]
fn a_good_relay() {
    holds(Sort::Good);
}

#[test]
fn a_relay_that_drops_what_is_old() {
    holds(Sort::Drops);
}

#[test]
fn a_relay_in_trouble_now_and_then() {
    holds(Sort::Trouble);
}

#[test]
fn a_relay_that_breaks_off() {
    holds(Sort::Breaks);
}

#[test]
fn a_second_with_more_events_than_an_answer() {
    assert!(holds(Sort::Burst).named > 0);
}

/// What it leaves out by chance cannot be known, and is never said to have vanished but by the same chance twice.
#[test]
fn a_relay_that_leaves_events_out() {
    let t = many(Sort::Skips, RUNS);
    assert!(t.changes > 0 && t.false_gone * 1_000 < t.judged, "{t:?}");
}
