//! The three rules together on made relays: live with gaps, the past, reading again, vanished and dropped events, and a
//! kill between any two writes. The relay knows what is true. A reading is judged stretch by stretch, as the actor does it.

use std::collections::{BTreeMap, HashSet};
use std::thread;

use bigbrotr_core::reading::{End, Reason};
use bigbrotr_core::{Access, EventId, Kind, KindRuns, PubKey, Window};
use bigbrotr_net::by_id::{self, ById};
use bigbrotr_net::reading::{self, EVENTS, Fate, Question, Reading};
use bigbrotr_store::presence::{Copy, Place};
use bigbrotr_store::writer::{LookedAt, PresenceChange};

use super::plan::{Asks, Brought, Came, ReadingPlan, Wants};
use super::reading::{Asked, How, Next, Past, Read, Step};

const HOUR: u64 = 3_600;
const DAY: u64 = 86_400;
const START: u64 = 30 * DAY;
const END: u64 = 75 * DAY;
/// The seconds that each question takes.
const ANSWER: u64 = 2;
/// The events of the longest stretch, far fewer than in the actor, as these relays are small.
const STRETCH: u64 = 1_000;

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

    fn of<T: std::marker::Copy>(&mut self, these: &[T]) -> T {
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
    /// It gives no answer to a question by id.
    NoIds,
    /// Its answers never have one event in ten, of those that never come back, and it gives it by its id.
    Hides,
    /// It keeps two days, and is away for three.
    Away,
}

struct Event {
    created_at: u64,
    id: EventId,
    arrives: u64,
    /// It is not there from the first to the second of these.
    away: (u64, u64),
    is_hidden: bool,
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
                is_hidden: sort == Sort::Hides
                    && away.1 == u64::MAX
                    && events.len().is_multiple_of(10),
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
        let ill = match sort {
            Sort::Trouble => ill.collect(),
            Sort::Away => vec![(START + 10 * DAY, START + 13 * DAY)],
            _ => Vec::new(),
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

    fn event(&self, (at, id): Place) -> &Event {
        let second = Window {
            t_from: at,
            t_to: at + 1,
        };
        self.of(second).iter().find(|e| e.id == id).unwrap()
    }

    fn has(&self, e: &Event, t: u64) -> bool {
        let keeps = match self.sort {
            Sort::Drops => 12 * DAY,
            Sort::Away => 2 * DAY,
            _ => END,
        };
        let dropped = e.created_at + keeps < t;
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
        let events = events.filter(|e| self.has(e, t) && !e.is_hidden);
        let events = events.filter(|_| self.sort != Sort::Skips || !r.one_in(100));
        Some(events.take(q.limit.min(self.cut)).collect())
    }

    fn by_id(&self, ids: &[EventId], t: u64, r: &mut Rng) -> Option<HashSet<EventId>> {
        if self.ill.iter().any(|(from, to)| (*from..*to).contains(&t))
            || self.sort == Sort::Breaks && r.one_in(10)
            || self.sort == Sort::NoIds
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
    copies: BTreeMap<Place, Copy>,
    /// Each reading as far as it got, by its start.
    readings: BTreeMap<u64, Window>,
    /// The seconds that the relay did not show whole.
    named: HashSet<u64>,
    heard: Vec<(u64, u64)>,
}

impl Record {
    /// What a start reads.
    fn plan(&self) -> ReadingPlan {
        let mut plan = ReadingPlan::default();
        let heard = self.heard.iter().map(|(from, to)| heard(*from, *to));
        let read = self.readings.iter().map(|(at, window)| read(*window, *at));
        for at in heard.chain(read) {
            plan.looked(at, &KindRuns::all(), &wants());
        }
        plan
    }

    fn got(&mut self, (created_at, id): Place, t: u64) {
        self.copies.entry((created_at, id)).or_insert(Copy {
            created_at,
            id,
            kind: Kind(1),
            seq: 0,
            noticed_ms: ms(t),
            access: Access::Anon,
            is_only_announced: false,
        });
    }

    fn changes(&mut self, c: &PresenceChange) {
        let copy = self.copies.get_mut(&(c.created_at, c.id)).unwrap();
        assert_eq!(c.seq, copy.seq + 1);
        (copy.seq, copy.noticed_ms) = (c.seq, c.noticed_ms);
    }

    fn answer(&self, read: &Read) -> (Vec<Copy>, bool) {
        const MOST: usize = 200;
        match read {
            Read::Under(below, from) => {
                let all = self.copies.range((*from, EventId([0; 32]))..*below).rev();
                let copies: Vec<Copy> = all.map(|(_, k)| *k).take(MOST).collect();
                let is_cut = copies.len() == MOST;
                (copies, is_cut)
            }
            Read::These(places) => {
                let copies = places.iter().filter_map(|p| self.copies.get(p));
                (copies.copied().collect(), false)
            }
        }
    }
}

fn heard(from: u64, until: u64) -> LookedAt {
    LookedAt::Heard {
        from_ms: ms(from),
        until_ms: ms(until),
    }
}

fn read(window: Window, at: u64) -> LookedAt {
    LookedAt::Read {
        window,
        started_ms: ms(at),
        ended_ms: ms(at),
        not_given: 0,
    }
}

fn wants() -> Wants {
    Wants {
        since: Some(0),
        all: KindRuns::all(),
        present: None,
        again: 25,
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
    plan: ReadingPlan,
    /// The events by their arrival, and how many of them came.
    arrivals: Vec<&'a Event>,
    arrived: usize,
    /// Since when live is open; and until when it is down.
    opened: u64,
    down: u64,
    /// Down to where the reading that runs is judged.
    judged: u64,
    /// The last event that the relay gave, and its questions by id in a row that had no answer.
    sign: Option<EventId>,
    broke: u32,
    /// The events that it gave, those that were known too.
    given: u64,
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
                let at = heard(self.opened, e.arrives);
                self.plan.looked(at, &KindRuns::all(), &wants());
                self.down = e.arrives + self.r.of(&[60, HOUR, 9 * HOUR]);
                self.opened = self.down;
            } else if self.relay.has(e, e.arrives) {
                self.record.got((e.created_at, e.id), e.arrives);
            }
        }
        if self.opened < self.t {
            self.plan.hears(self.opened, &KindRuns::all(), &wants());
        }
    }

    /// A kill comes before a write now and then: what is in memory goes.
    fn is_killed(&mut self, started: u64) -> bool {
        let killed = self.kills && self.r.one_in(120);
        if killed {
            self.tally.kills += 1;
            self.judge_disk(started);
            self.plan = self.record.plan();
        }
        killed
    }

    /// One turn; `None`: a kill came.
    fn read(&mut self, Asks { window, .. }: Asks) -> Option<(End, Brought)> {
        let (started, given) = (self.t, self.given);
        let mut reading = Reading::new(window, None, EVENTS, started);
        let mut past = Past::new(Asked {
            window,
            kinds: KindRuns::all(),
            access: Access::Anon,
            started_ms: ms(started),
        });
        let (mut settled, mut came, mut stretch) = (window.t_to, 0, 1);
        let mut end = Err(Reason::TurnOver);
        for _ in 0..300 {
            let q = match reading.next() {
                reading::Next::Ask(q) => q.clone(),
                reading::Next::Done => {
                    end = Ok(());
                    break;
                }
                reading::Next::Trouble | reading::Next::Stuck => {
                    end = Err(Reason::NoAnswer);
                    break;
                }
            };
            self.tally.questions += 1;
            let answer = self.relay.answer(&q, self.t, &mut self.r);
            for e in answer.iter().flatten() {
                if reading.event(e.id, e.created_at, Some(Kind(1))) == Fate::New {
                    self.came(&mut past, e);
                }
                came += 1;
                self.given += 1;
                self.sign = Some(e.id);
            }
            if answer.is_none() {
                reading.broken();
            } else if let Some(s) = reading.answered() {
                settled = s.window.t_from;
                self.tally.named += u64::try_from(s.unread.len()).unwrap();
                s.unread.into_iter().for_each(|at| past.is_unread(at));
            }
            self.passes(ANSWER);
            if came >= stretch {
                if let Err(why) = self.judge_from(&mut past, settled, started)? {
                    end = Err(why);
                    break;
                }
                (stretch, came) = ((2 * came).min(STRETCH), 0);
            }
        }
        let judged = self.judge_from(&mut past, settled, started)?;
        let step = past.ends();
        self.settles(&mut past, step, started)?;
        let end = match end.and(judged) {
            Ok(()) => End::Complete,
            Err(reason) => End::Short {
                reached: self.judged,
                reason,
            },
        };
        let brought = match self.given > given {
            _ if past.is_new() => Brought::New,
            true => Brought::Known,
            false => Brought::Nothing,
        };
        Some((end, brought))
    }

    fn came(&mut self, past: &mut Past, e: &Event) {
        let place = (e.created_at, e.id);
        let how = match self.record.copies.contains_key(&place) {
            true => How::Served(PubKey([1; 32])),
            false => How::New,
        };
        past.came(place, Kind(1), how, ms(self.t));
        self.record.got(place, self.t);
    }

    /// `None`: a kill came.
    fn judge_from(
        &mut self,
        past: &mut Past,
        from: u64,
        started: u64,
    ) -> Option<Result<(), Reason>> {
        let mut not_given = None;
        loop {
            let step = past.judge(from, not_given.as_ref(), ms(self.t));
            let ids = self.settles(past, step, started)?;
            if ids.is_empty() {
                return Some(Ok(()));
            }
            let mut by_id = ById::new(ids, EVENTS, self.sign, self.broke);
            loop {
                let (at, relay) = (self.t, self.relay);
                let given = match by_id.next() {
                    by_id::Next::Ask(ids) => relay.by_id(&ids, at, &mut self.r),
                    by_id::Next::Newest => {
                        let newest = Question {
                            since: None,
                            until: at,
                            kinds: None,
                            limit: 1,
                        };
                        let given = relay.answer(&newest, at, &mut self.r);
                        given.map(|given| given.iter().map(|e| e.id).collect())
                    }
                    by_id::Next::Done => break,
                    by_id::Next::Trouble => return Some(Err(Reason::GaveNothing)),
                };
                self.tally.questions += 1;
                let of = |e: &&Event| given.as_ref().is_some_and(|given| given.contains(&e.id));
                for e in relay.events.iter().filter(of) {
                    self.given += 1;
                    if by_id.event(e.id) == Fate::New {
                        self.came(past, e);
                    }
                }
                match given {
                    Some(_) => by_id.answered(),
                    None => by_id.broken(),
                }
                self.passes(ANSWER);
            }
            let found = by_id.found();
            (self.sign, self.broke) = (found.sign, found.broke);
            not_given = Some(found.not_given);
        }
    }

    /// Writes what `step` says, and answers what it reads. The ids to ask then; `None`: a kill came.
    fn settles(&mut self, past: &mut Past, mut step: Step, started: u64) -> Option<Vec<EventId>> {
        loop {
            for c in &step.there {
                if self.is_killed(started) {
                    return None;
                }
                self.record.changes(c);
            }
            if let Some((from, gone)) = step.judged {
                for c in &gone {
                    self.tally.changes += 1;
                    let e = self.relay.event((c.created_at, c.id));
                    self.tally.false_gone +=
                        u64::from(self.relay.has(e, started) && self.relay.has(e, self.t));
                    self.record.changes(c);
                }
                if self.is_killed(started) {
                    return None;
                }
                let window = Window {
                    t_from: from,
                    t_to: past.asked().window.t_to,
                };
                self.record.readings.insert(started, window);
                self.record.named.extend(past.found().unread);
                self.judged = from;
                let at = read(window, started);
                self.plan.looked(at, &KindRuns::all(), &wants());
                self.judge(window, started);
            }
            match step.next {
                Next::Done => return Some(Vec::new()),
                Next::Ask(ids) => return Some(ids),
                Next::Read(read) => {
                    let (known, is_cut) = self.record.answer(&read);
                    step = past.known(&known, is_cut);
                }
            }
        }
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
            if !is_same || self.record.named.contains(&e.created_at) {
                continue;
            }
            self.tally.judged += 1;
            match self.record.copies.get(&(e.created_at, e.id)) {
                Some(k) => self.tally.wrong_state += u64::from((k.seq % 2 == 0) != had),
                None => self.tally.lacks += u64::from(had && !e.is_hidden),
            }
        }
    }

    /// After a kill the disk alone speaks: what it says was read has to be true.
    fn judge_disk(&mut self, started: u64) {
        if let Some(window) = self.record.readings.get(&started) {
            self.judge(*window, started);
        }
    }

    fn run(mut self) -> Tally {
        while self.t < END {
            let Some(asks) = self.plan.next(None, &wants(), self.t) else {
                self.passes(60);
                continue;
            };
            self.plan.began(asks, self.t);
            self.judged = asks.window.t_to;
            if let Some((end, brought)) = self.read(asks) {
                let came = Came {
                    end,
                    brought,
                    is_our_fault: false,
                    has_lists: None,
                };
                self.plan.ended(came, &wants(), self.t);
            }
        }
        for e in &self.relay.events {
            let age = e.arrives - e.created_at;
            let is_due = e.created_at + 2 * age + 3 * DAY < self.t && e.arrives < self.t;
            let stayed = e.away.0 > self.t && self.relay.has(e, self.t);
            let lacks = is_due
                && stayed
                && !e.is_hidden
                && !self.record.named.contains(&e.created_at)
                && !self.record.copies.contains_key(&(e.created_at, e.id));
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
        plan: ReadingPlan::default(),
        judged: 0,
        sign: None,
        broke: 0,
        given: 0,
        arrivals,
        arrived: 0,
        opened: START,
        down: 0,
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

const RUNS: u64 = 6;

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

/// Nobody says that such a copy went: the relay gave no answer to the question for it. All of its time is read.
#[test]
fn a_relay_that_answers_no_question_by_id_is_read_whole() {
    let t = many(Sort::NoIds, RUNS);
    assert!(t.judged > 10_000 && t.wrong_state > 0, "{t:?}");
    assert_eq!((t.lacks, t.changes, t.late), (0, 0, 0), "{t:?}");
}

#[test]
fn a_relay_that_hides_events_gives_them_by_id() {
    holds(Sort::Hides);
}

/// It has no event from before its trouble when it is back.
#[test]
fn a_relay_that_was_away_longer_than_it_keeps_is_read_again() {
    holds(Sort::Away);
}
