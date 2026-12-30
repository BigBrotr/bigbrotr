//! Property: a NIP-77 session reports each reconciled piece of its window once, as `Report::Piece` after its `Need` and
//! `Have`: its bounds, the relay's `COUNT` of it (`None` when the session asked none), and the sizes of its two lists;
//! the pieces go newest first, and those of an `ok` session tile its window (docs/spec/collect.md#nip77, "Windows").
//! Source of truth: the NIP-77 set of the replay relay and the local set, both made here, counted inside the bounds
//! of each piece by the test; the tap in front of the relay names a maximum in its `NEG-ERR blocked`, lies in its
//! `COUNT`, or answers `COUNT` with `CLOSED` in place of a relay without it.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

// The tests sit in `mod sync` so that their names are `sync::<name>`, the names of the issue.
mod sync {
    use std::collections::{BTreeMap, BTreeSet, VecDeque};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::Duration;

    use bigbrotr_core::policy::LiveLists;
    use bigbrotr_core::session::Status;
    use bigbrotr_core::{
        Class, Event, EventId, Kind, KindPolicy, Level, Method, PubKey, SessionId, Window,
    };
    use bigbrotr_net::actor::status::ReqFilter;
    use bigbrotr_net::actor::{
        HistoryAsks, Limits, LocalSet, Missed, Next, Oldest, OwnFault, Report, SessionEnd, Stored,
        Took,
    };
    use bigbrotr_net::addr::Clock;
    use bigbrotr_net::dial::Guard;
    use bigbrotr_net::socks::Proxy;
    use bigbrotr_replay::fixtures::{self, synthetic_at};
    use bigbrotr_replay::{Class as ReplayClass, Hostile, Nip77};
    use proptest::collection;
    use proptest::prelude::*;
    use tokio::sync::watch;

    use crate::common::DAY;
    use crate::common::actor::{
        Run, config, limits, replay, spawn_limits, spawn_onion, spawn_stored,
    };
    use crate::common::socks::{self as fake, NO_AUTH, Then};
    use crate::common::tap::{DownHook, Play, Tap, Up};

    /// 2023-11-01 00:00 UTC.
    const T0: u64 = 1_698_796_800;
    const HOUR: u64 = 3_600;
    const SESSION: SessionId = SessionId(101);

    /// One `Piece` report: bounds, count, need, have.
    type Piece = (Window, Option<u64>, u64, u64);

    /// A member of a NIP-77 set with a made-up id (`salt` first, then `i`): no `REQ` asks it, so it needs no
    /// signature.
    fn member(i: u64, created_at: u64, salt: u8) -> Event {
        let mut id = [salt; 32];
        id[..8].copy_from_slice(&i.to_be_bytes());
        Event {
            id: EventId(id),
            pubkey: PubKey([1; 32]),
            created_at,
            kind: Kind(1),
            tags: Vec::new(),
            content: String::new(),
            sig: [0; 64],
        }
    }

    /// `n` members spread evenly over `w`.
    fn spread(n: u64, w: Window, salt: u8) -> Vec<Event> {
        let span = w.t_to - w.t_from;
        (0..n)
            .map(|i| member(i, w.t_from + i * span / n, salt))
            .collect()
    }

    /// A replay relay of class nip77 with `set`, that refuses a set above `max_sync` with `NEG-ERR blocked`, behind a
    /// tap with `play`; and its actor, with its live session open.
    async fn nip77(set: Vec<Event>, max_sync: usize, play: Play) -> (bigbrotr_replay::Handle, Run) {
        let (net, _, run) = tapped(set, max_sync, play).await;
        (net, run)
    }

    /// `nip77`, with the tap, whose log a test reads.
    async fn tapped(
        set: Vec<Event>,
        max_sync: usize,
        play: Play,
    ) -> (bigbrotr_replay::Handle, Tap, Run) {
        tapped_with(set, max_sync, play, limits()).await
    }

    async fn tapped_with(
        set: Vec<Event>,
        max_sync: usize,
        play: Play,
        limits: Limits,
    ) -> (bigbrotr_replay::Handle, Tap, Run) {
        let nip77 = Nip77 {
            max_sync,
            ..Nip77::default()
        };
        tapped_as(set, nip77, play, limits).await
    }

    /// `tapped`, of a relay with the limits `nip77`.
    async fn tapped_as(
        set: Vec<Event>,
        nip77: Nip77,
        play: Play,
        limits: Limits,
    ) -> (bigbrotr_replay::Handle, Tap, Run) {
        let mut cfg = config(set, 1, Vec::new());
        cfg.classes = vec![ReplayClass::Nip77(nip77)];
        let net = replay(cfg).await;
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_limits(Some(tap.addr), None, limits);
        assert_eq!(run.open().await.method, Method::Live);
        (net, tap, run)
    }

    /// The `Piece` reports of the session, in order, and its end. Each `Piece` follows the `Need` and `Have` of its
    /// piece: their sizes are its `need` and `have`.
    async fn pieces(run: &mut Run) -> (Vec<Piece>, SessionEnd) {
        let open = run.open().await;
        assert_eq!((open.session, open.method), (SESSION, Method::Neg));
        let (reports, end) = run.until_end().await;
        let (mut got, mut need, mut have) = (Vec::new(), 0, 0);
        for r in reports {
            match r {
                Report::Need { session, ids, .. } => {
                    assert_eq!(session, SESSION);
                    need += u64::try_from(ids.len()).unwrap();
                }
                Report::Have { session, ids, .. } => {
                    assert_eq!(session, SESSION);
                    have += u64::try_from(ids.len()).unwrap();
                }
                Report::Piece {
                    session,
                    window,
                    count,
                    need: n,
                    have: h,
                } => {
                    assert_eq!(session, SESSION);
                    assert_eq!((n, h), (need, have), "the lists of {window:?}");
                    (need, have) = (0, 0);
                    got.push((window, count, n, h));
                }
                other => panic!("want the reports of the session, got {other:?}"),
            }
        }
        assert_eq!((need, have), (0, 0), "lists of no piece");
        assert_eq!((end.session, end.method), (SESSION, Method::Neg));
        (got, end)
    }

    /// The tap appends `max` to each `NEG-ERR blocked` of the relay, as the 4th element of NIP-77, and adds `lie` to
    /// each count of the relay's `COUNT` answers.
    fn max_and_lie(max: u64, lie: u64) -> Play {
        Play {
            down: Box::new(move |text| {
                if text.starts_with(r#"["NEG-ERR""#) && text.contains(r#","blocked"#) {
                    return Some(format!("{},{max}]", &text[..text.len() - 1]));
                }
                let Some(at) = text
                    .starts_with(r#"["COUNT""#)
                    .then(|| text.find(r#""count":"#))
                    .flatten()
                else {
                    return Some(text.to_owned());
                };
                let digits = at + 8;
                let end = digits + text[digits..].find(|c: char| !c.is_ascii_digit()).unwrap();
                let n: u64 = text[digits..end].parse().unwrap();
                Some(format!("{}{}{}", &text[..digits], n + lie, &text[end..]))
            }),
            ..Play::pass()
        }
    }

    fn inside(w: Window, at: u64) -> bool {
        (w.t_from..w.t_to).contains(&at)
    }

    /// The admission stage of collect as a test plays it over the sessions of one relay: it has no body at first, takes
    /// each piece of at most `room` ids, asks each id up to three times, and keeps the open piece of a session that
    /// parks. It can ask to compare a piece again.
    struct Stage {
        room: u64,
        /// The kinds of its local sets.
        asks: Option<HistoryAsks>,
        open: VecDeque<(EventId, u8)>,
        given: Vec<(EventId, u8)>,
        failed: BTreeSet<EventId>,
        bodies: BTreeSet<EventId>,
        /// The `created_at` of each body, and the ids of the last list.
        times: BTreeMap<EventId, u64>,
        listed: Vec<EventId>,
        /// The windows and the ids of each `Report::Cut`.
        cuts: Vec<(Window, u64)>,
        /// The pieces taken, each with its ids, and the need ids of every list.
        took: Vec<(Window, u64)>,
        named: usize,
        /// The ids left at each body request, and the lists that the relay gave for `Next::Again`.
        left: Vec<usize>,
        compares: bool,
        again: Vec<BTreeSet<EventId>>,
        /// The credit goes to 0 with the first body that comes.
        dry: bool,
        /// The session starts anew, and no list of it came yet.
        anew: bool,
        /// Ids that collect holds as skipped: it asks none of them.
        skipped: BTreeSet<EventId>,
    }

    impl Stage {
        fn new(room: u64) -> Stage {
            Stage {
                room,
                asks: None,
                open: VecDeque::new(),
                given: Vec::new(),
                failed: BTreeSet::new(),
                bodies: BTreeSet::new(),
                times: BTreeMap::new(),
                listed: Vec::new(),
                cuts: Vec::new(),
                took: Vec::new(),
                named: 0,
                left: Vec::new(),
                compares: false,
                again: Vec::new(),
                dry: false,
                anew: false,
                skipped: BTreeSet::new(),
            }
        }

        /// The session `n` of the relay on `w`, to its end, and whether it goes on with the piece of the one before.
        async fn session(&mut self, run: &mut Run, n: u64, w: Window) -> (SessionEnd, bool) {
            let local = Some(self.local());
            run.actor.history(w, Class::Nip77, SessionId(n), local);
            self.answers(run).await
        }

        /// As `session`, an audit.
        async fn audit(&mut self, run: &mut Run, n: u64, w: Window) -> (SessionEnd, bool) {
            run.actor.audit(w, SessionId(n), self.local());
            self.answers(run).await
        }

        fn local(&self) -> LocalSet {
            LocalSet {
                room: self.room,
                asks: self.asks.clone(),
                ..LocalSet::default()
            }
        }

        async fn answers(&mut self, run: &mut Run) -> (SessionEnd, bool) {
            let mut resumes = false;
            loop {
                match run.reports.recv().await.unwrap() {
                    Report::SessionOpen(o) => {
                        resumes = o.resumes;
                        if !resumes {
                            self.open.clear();
                            self.anew = true;
                        }
                    }
                    Report::Copy { copy, .. } => {
                        self.bodies.insert(copy.event().id);
                        self.times.insert(copy.event().id, copy.event().created_at);
                        if self.dry {
                            run.pool.credit().set(0);
                        }
                    }
                    Report::Need {
                        window,
                        ids,
                        most,
                        reply,
                        ..
                    } => reply.send(self.need(window, ids, most)).unwrap(),
                    Report::Bodies {
                        asked,
                        compared,
                        reply,
                        ..
                    } => {
                        if let Some(next) = self.next(asked, compared, reply.is_closed()) {
                            reply.send(next).unwrap();
                        }
                    }
                    Report::Cut { window, ids, .. } => self.cuts.push((window, ids)),
                    Report::SessionEnd(end) => return (end, resumes),
                    _ => {}
                }
            }
        }

        fn need(&mut self, window: Window, ids: Vec<EventId>, most: u64) -> Took {
            let anew = std::mem::take(&mut self.anew);
            if self.took.last().is_some_and(|(w, _)| *w == window) {
                if anew {
                    let left = ids.iter().filter(|id| !self.bodies.contains(id));
                    self.open = left.map(|id| (*id, 0)).collect();
                    self.listed.clone_from(&ids);
                }
                let ids: BTreeSet<EventId> = ids.into_iter().collect();
                self.failed.retain(|id| ids.contains(id));
                self.again.push(ids);
                return Took {
                    taken: true,
                    wanted: u64::try_from(self.open.len()).unwrap(),
                    room: self.room,
                };
            }
            self.named += ids.len();
            self.listed.clone_from(&ids);
            let new = ids.iter().filter(|id| !self.bodies.contains(id));
            let new = new.filter(|id| !self.skipped.contains(id));
            let new: Vec<(EventId, u8)> = new.map(|id| (*id, 0)).collect();
            let wanted = u64::try_from(new.len()).unwrap();
            let taken = wanted <= self.room.min(most);
            if taken {
                assert!(self.open.is_empty(), "a piece before the last one ended");
                self.open = new.into();
                self.took.push((window, wanted));
            }
            Took {
                taken,
                wanted,
                room: self.room,
            }
        }

        fn next(&mut self, asked: Option<Missed>, compared: bool, over: bool) -> Option<Next> {
            if let Some(asked) = asked {
                for (id, n) in self.given.drain(..) {
                    if asked.unsent.contains(&id) {
                        self.open.push_front((id, n));
                    } else if asked.missed.contains(&id) {
                        if n == 2 {
                            self.failed.insert(id);
                        } else {
                            self.open.push_back((id, n + 1));
                        }
                    }
                }
            }
            if over {
                return None;
            }
            if self.open.is_empty() {
                let again = self.compares && !compared && !self.failed.is_empty();
                let mut oldest = None;
                for id in &self.listed {
                    if let Some(at) = self.times.get(id) {
                        Oldest::holds(&mut oldest, *at, *id);
                    }
                }
                return Some(if again {
                    Next::Again
                } else {
                    Next::Done(oldest)
                });
            }
            self.left.push(self.open.len());
            self.given = self.open.drain(..self.open.len().min(500)).collect();
            Some(Next::Ask(self.given.iter().map(|(id, _)| *id).collect()))
        }
    }

    /// `n` signed events from a day after `T0` on, and a window of one month with all of them.
    fn signed(n: usize) -> (Vec<Event>, Window) {
        let events = synthetic_at(n, T0 + DAY);
        let last = events.iter().map(|e| e.created_at).max().unwrap();
        let w = Window {
            t_from: T0 + DAY - HOUR,
            t_to: last + HOUR,
        };
        (events, w)
    }

    /// The relay lists the members with the salt 7 and serves none of them.
    fn unserved() -> DownHook {
        Box::new(|text| {
            let hidden = text.starts_with(r#"["EVENT""#) && text.contains(&"07".repeat(24));
            (!hidden).then(|| text.to_owned())
        })
    }

    fn ids_of(events: &[Event]) -> BTreeSet<EventId> {
        events.iter().map(|e| e.id).collect()
    }

    /// Until the pause of the host of the relay is over.
    async fn wait_out(run: &Run) {
        if let Some(pause) = run.table.paused(&run.url) {
            let left = pause.until_ms - run.clock.unix_ms();
            tokio::time::advance(Duration::from_millis(u64::try_from(left).unwrap() + 1)).await;
        }
    }

    /// Property: a session asks the bodies of its piece on its own socket, 500 a request, and ends `ok` once each came:
    /// one history connection serves the lists and the bodies, the row counts the copies in `found` and none of their
    /// bytes. An id that the relay does not serve has three attempts, then it is unserved, and the session still ends. Source of truth: the events that the relay holds, its set with one id more, and the frames in the
    /// log of the tap; docs/spec/collect.md#nip77, docs/spec/data.md#fetch-bytes.
    #[tokio::test(start_paused = true)]
    async fn bodies_come_in_the_session() {
        let (mut events, w) = signed(1_200);
        let made_up = member(1, w.t_from + 10, 7);
        let all = ids_of(&events);
        events.push(made_up.clone());
        let play = Play {
            down: unserved(),
            ..Play::pass()
        };
        let (_net, tap, mut run) = tapped(events, 1_000_000, play).await;
        let mut stage = Stage::new(u64::MAX);
        let (end, _) = stage.session(&mut run, 101, w).await;
        assert_eq!((end.status, end.window), (Status::Ok, w));
        assert_eq!((end.found, end.remote_ids), (1_200, 1_201));
        assert_eq!(stage.bodies, all);
        assert_eq!(stage.failed, [made_up.id].into());
        assert_eq!(stage.left, [1_201, 702, 202, 1]);
        let log = tap.log();
        let asks = log
            .iter()
            .filter(|f| f.out && f.text.contains(r#""ids":["#));
        let conns: BTreeSet<_> = asks.map(|f| f.conn).collect();
        let neg = log.iter().filter(|f| f.out && f.head().0 == "NEG-OPEN");
        assert_eq!(neg.map(|f| f.conn).collect::<BTreeSet<_>>(), conns);
        assert_eq!(conns.len(), 1);
        let of = |kind: &str| -> usize {
            let of = log.iter().filter(|f| !f.out && conns.contains(&f.conn));
            of.filter(|f| f.head().0 == kind).map(|f| f.len).sum()
        };
        let bytes = usize::try_from(end.bytes).unwrap();
        assert_eq!(bytes, of("COUNT") + of("NEG-MSG"));
    }

    /// Property: a relay that answers one request and refuses the next one, each time, gets to the end: each session on the
    /// window goes on where the one before it stopped, so each body request has strictly fewer ids than the one
    /// before, no id is named twice, and the last session covers the window with every event of it. Source of truth:
    /// the tap, which refuses every second request of the history socket; the events that the relay holds.
    #[tokio::test(start_paused = true)]
    async fn a_pause_after_each_request_ends() {
        let (events, w) = signed(2_300);
        let all = ids_of(&events);
        let asked = AtomicU64::new(0);
        let play = Play {
            up: Box::new(move |text| {
                let counts = text.starts_with(r#"["COUNT""#)
                    || text.starts_with(r#"["NEG-OPEN""#)
                    || text.contains(r#""ids":["#);
                if counts && asked.fetch_add(1, Ordering::SeqCst) % 2 == 1 {
                    let sub = text.split('"').nth(3).unwrap();
                    let verb = if text.starts_with(r#"["NEG-OPEN""#) {
                        "NEG-ERR"
                    } else {
                        "CLOSED"
                    };
                    Up::Answer(format!(r#"["{verb}","{sub}","rate-limited: slow down"]"#))
                } else {
                    Up::Pass(text.to_owned())
                }
            }),
            ..Play::pass()
        };
        let (_net, tap, mut run) = tapped(events, 1_000_000, play).await;
        let mut stage = Stage::new(u64::MAX);
        let mut ends = Vec::new();
        for n in 0..12 {
            let (end, resumes) = stage.session(&mut run, 101 + n, w).await;
            assert_eq!(resumes, n > 0);
            let done = end.status == Status::Ok;
            assert_eq!(end.parked, !done);
            ends.push(end);
            if done {
                break;
            }
            wait_out(&run).await;
        }
        let (last, stopped) = ends.split_last().unwrap();
        assert_eq!((last.status, last.window), (Status::Ok, w));
        for end in stopped {
            assert_eq!((end.status, end.window.is_empty()), (Status::Refused, true));
        }
        assert_eq!(stage.bodies, all);
        assert_eq!((stage.named, last.remote_ids), (2_300, 2_300));
        let mut left = stage.left.clone();
        left.dedup();
        assert_eq!(left, [2_300, 1_800, 1_300, 800, 300]);
        let log = tap.log();
        let sent = |kind: &str| {
            let of = log.iter().filter(|f| f.out && f.head().0 == kind);
            of.count()
        };
        // One that was answered and one that was refused.
        assert!(sent("COUNT") <= 2 && sent("NEG-OPEN") <= 2, "{log:?}");
    }

    /// Property: credit 0 in the middle of a piece ends the session `no_credit`, which covers nothing; the next session,
    /// which is asked a later top and only the newest part of the window, names no id again, asks the ones left, and
    /// covers the piece whole. One whose window does not meet the piece starts anew. Source of truth: the events that the
    /// relay holds, and the credit that this test sets once 500 bodies came.
    #[tokio::test(start_paused = true)]
    async fn credit_0_leaves_the_piece_to_the_next_session() {
        let (events, w) = signed(1_400);
        let all = ids_of(&events);
        let (_net, _tap, mut run) = tapped(events, 1_000_000, Play::pass()).await;
        let mut stage = Stage::new(u64::MAX);
        let pool = run.pool.clone();
        let credit = pool.credit().get();
        run.actor
            .history(w, Class::Nip77, SESSION, Some(LocalSet::default()));
        let end = loop {
            match run.reports.recv().await.unwrap() {
                Report::Copy { copy, .. } => {
                    stage.bodies.insert(copy.event().id);
                    stage.times.insert(copy.event().id, copy.event().created_at);
                    pool.credit().set(0);
                }
                Report::Need {
                    window,
                    ids,
                    most,
                    reply,
                    ..
                } => reply.send(stage.need(window, ids, most)).unwrap(),
                Report::Bodies {
                    asked,
                    compared,
                    reply,
                    ..
                } => {
                    if let Some(next) = stage.next(asked, compared, reply.is_closed()) {
                        reply.send(next).unwrap();
                    }
                }
                Report::SessionEnd(end) => break end,
                _ => {}
            }
        };
        assert_eq!((end.status, end.parked), (Status::NoCredit, true));
        assert!(end.window.is_empty());
        let came = stage.bodies.len();
        assert!((1..1_400).contains(&came), "{came}");
        pool.credit().set(credit);
        let newer = Window {
            t_from: w.t_to - HOUR,
            t_to: w.t_to + HOUR,
        };
        let (end, resumes) = stage.session(&mut run, 102, newer).await;
        assert_eq!((end.status, end.window, resumes), (Status::Ok, w, true));
        assert_eq!((stage.named, stage.took.len()), (1_400, 1));
        assert_eq!(stage.bodies, all);

        pool.credit().set(0);
        let (end, _) = stage.session(&mut run, 103, w).await;
        assert_eq!(end.status, Status::NoCredit);
        pool.credit().set(credit);
        let older = Window {
            t_from: w.t_from - DAY,
            t_to: w.t_from,
        };
        let (end, resumes) = stage.session(&mut run, 104, older).await;
        assert_eq!((end.status, end.window), (Status::Ok, older));
        assert!(!resumes);

        // Collect gave up what a session left: the next one compares its window from the top. A revisit's is another.
        for (n, forget) in [(105, None), (107, Some(true)), (109, Some(false))] {
            pool.credit().set(0);
            let (end, _) = stage.session(&mut run, n, w).await;
            assert_eq!((end.status, end.parked), (Status::NoCredit, true));
            pool.credit().set(credit);
            if let Some(revisit) = forget {
                run.actor.forget(revisit);
            }
            let (end, resumes) = stage.session(&mut run, n + 1, w).await;
            assert_eq!((end.status, end.window), (Status::Ok, w));
            assert_eq!(resumes, forget != Some(false), "{forget:?}");
        }
    }

    /// Property: a piece is compared once more when collect says so, and collect gets the list of now: an id that the
    /// relay lists no more is not in it, and the session then ends as with none unserved. Source of truth: the 40 made-up
    /// ids of the relay's set, which the tap leaves out of the second `NEG-OPEN` by its `since`.
    #[tokio::test(start_paused = true)]
    async fn a_piece_is_compared_again() {
        let (mut events, w) = signed(300);
        events.extend((0..40).map(|i| member(i, w.t_from + 10, 7)));
        let opens = AtomicU64::new(0);
        let since = format!(r#""since":{}"#, w.t_from);
        let play = Play {
            up: Box::new(move |text| {
                let again =
                    text.starts_with(r#"["NEG-OPEN""#) && opens.fetch_add(1, Ordering::SeqCst) == 1;
                Up::Pass(match again {
                    true => text.replace(&since, &format!(r#""since":{}"#, T0 + DAY)),
                    false => text.to_owned(),
                })
            }),
            down: unserved(),
        };
        let (_net, _tap, mut run) = tapped(events.clone(), 1_000_000, play).await;
        let mut stage = Stage::new(u64::MAX);
        stage.compares = true;
        let (end, _) = stage.session(&mut run, 101, w).await;
        assert_eq!((end.status, end.window), (Status::Ok, w));
        assert_eq!(stage.again, [ids_of(&events[..300])]);
        assert_eq!((stage.failed.len(), end.remote_ids), (0, 340));
    }

    /// `n` signed events, `each` a second and an hour between two seconds, from a day after `T0` on, and a window with all.
    fn crowded(n: u64, each: u64) -> (Vec<Event>, Window) {
        let key = &fixtures::keys()[0];
        let at = |i: u64| T0 + DAY + i / each * HOUR;
        let event = |i: u64| fixtures::signed(key, at(i), Kind(1), Vec::new(), format!("{i}"));
        let w = Window {
            t_from: T0,
            t_to: at(n) + HOUR,
        };
        ((0..n).map(event).collect(), w)
    }

    /// A relay whose set has its newest `newest` events alone; it answers `COUNT`, with every event, when `count`.
    fn cuts_at(newest: usize, count: bool) -> Nip77 {
        Nip77 {
            newest,
            count,
            ..Nip77::default()
        }
    }

    /// The frames that the actor sent: those of a `NEG-OPEN`, and the `REQ`s below a set.
    fn asked(tap: &Tap) -> (usize, usize) {
        let log = tap.log();
        let sent = |of: &dyn Fn(&str) -> bool| log.iter().filter(|f| f.out && of(&f.text)).count();
        (
            sent(&|text| text.starts_with(r#"["NEG-OPEN""#)),
            sent(&|text| is_below(text)),
        )
    }

    fn is_below(text: &str) -> bool {
        text.starts_with(r#"["REQ""#)
            && text.contains(r#""since":"#)
            && text.contains(r#""until":"#)
    }

    /// The pieces go down to the bottom of the window: each one begins below the last, or is what a cut left of it, up to the
    /// second of the cut or below that one, and then it is shorter.
    fn tiles(stage: &Stage, w: Window) {
        let took: Vec<Window> = stage.took.iter().map(|(piece, _)| *piece).collect();
        assert_eq!(took.first().map(|p| p.t_to), Some(w.t_to));
        assert_eq!(took.last().map(|p| p.t_from), Some(w.t_from));
        for (last, next) in took.iter().zip(&took[1..]) {
            let left = stage.cuts.iter().any(|(cut, _)| {
                (cut.t_from, cut.t_from) == (last.t_from, next.t_from)
                    && (next.t_to == cut.t_to || next.t_to + 1 == cut.t_to)
            });
            let below = next.t_to == last.t_from;
            assert!(below || left && next.t_to < last.t_to, "{took:?}");
        }
    }

    /// Property: a relay that compares its newest 500 events alone is read to the bottom of the window: the session covers
    /// the window when every event of it came, each counted once in `remote_ids`, also when the limit falls inside a
    /// second; with `COUNT` and without. The relay is asked no more than one `REQ` for each `NEG-OPEN`. Source of truth: the
    /// events that the relay holds; its set, cut by the replay relay; docs/spec/collect.md#neg-cut.
    #[tokio::test(start_paused = true)]
    async fn a_cut_set_is_read_to_its_end() {
        for (each, count) in [(1, true), (40, true), (40, false), (333, false)] {
            let (events, w) = crowded(1_700, each);
            let all = ids_of(&events);
            let relay = cuts_at(500, count);
            let (_net, tap, mut run) = tapped_as(events, relay, Play::pass(), limits()).await;
            let mut stage = Stage::new(u64::MAX);
            let (end, _) = stage.session(&mut run, 101, w).await;
            assert_eq!((end.status, end.window), (Status::Ok, w), "{each} {count}");
            assert_eq!((&stage.bodies, end.remote_ids), (&all, 1_700));
            assert!(stage.cuts.len() >= 3, "{:?}", stage.cuts);
            tiles(&stage, w);
            let (negs, reqs) = asked(&tap);
            assert!(reqs <= negs, "{reqs} REQ for {negs} NEG-OPEN");
        }
    }

    /// Property: a whole set as large as the limit of another relay is taken as whole after one `REQ`, which gives the
    /// ids of its oldest second again and nothing more; with a `COUNT` below another count of the relay, after none. So a
    /// history of eleven windows costs a relay that counts one `REQ` more, and one that does not eleven.
    /// Source of truth: the set, which is every event of the relay; the frames in the log of the tap.
    #[tokio::test(start_paused = true)]
    async fn a_whole_set_is_whole() {
        let (events, w) = crowded(1_000, 3);
        let part = |n: u64| Window {
            t_from: T0 + DAY + 20 * n * HOUR,
            t_to: T0 + DAY + 20 * (n + 1) * HOUR,
        };
        for count in [false, true] {
            let relay = cuts_at(1_000, count);
            let (_net, tap, mut run) =
                tapped_as(events.clone(), relay, Play::pass(), limits()).await;
            let mut stage = Stage::new(u64::MAX);
            let (end, _) = stage.session(&mut run, 101, w).await;
            assert_eq!((end.status, end.window), (Status::Ok, w));
            assert_eq!((end.remote_ids, stage.cuts.len()), (1_000, 0));
            // Its one count proves nothing: it can be the most that the relay counts.
            assert_eq!(asked(&tap), (1, 1), "{count}");
            for n in (0..10).rev() {
                let (end, _) = stage.session(&mut run, 111 - n, part(n)).await;
                assert_eq!((end.status, end.window), (Status::Ok, part(n)));
                assert_eq!((end.remote_ids, stage.cuts.len()), (60, 0));
            }
            assert_eq!(asked(&tap), (11, if count { 1 } else { 11 }));
        }
    }

    /// Property: a relay whose sets are too short to read it by them ends the session `inconsistent`, which covers nothing
    /// and leaves nothing: at 100 ids, and with an empty set of a window in which it has events. A window in which it has
    /// none is covered. Source of truth: the events that the relay holds; docs/spec/collect.md#neg-cut.
    #[tokio::test(start_paused = true)]
    async fn short_sets_end_inconsistent() {
        let (events, w) = crowded(1_000, 3);
        let empty = Window {
            t_from: T0 - DAY,
            t_to: T0,
        };
        for newest in [0, 100] {
            for count in [false, true] {
                let relay = cuts_at(newest, count);
                let (_net, tap, mut run) =
                    tapped_as(events.clone(), relay, Play::pass(), limits()).await;
                let mut stage = Stage::new(u64::MAX);
                let (end, _) = stage.session(&mut run, 101, w).await;
                assert_eq!(end.status, Status::Inconsistent, "{newest} {count}");
                assert!(end.window.is_empty() && !end.parked);
                assert_eq!(asked(&tap), (3, 3), "{newest} {count}");
                let (end, _) = stage.session(&mut run, 102, empty).await;
                assert_eq!((end.status, end.window), (Status::Ok, empty));
            }
        }
    }

    /// Property: a relay that does not answer the `REQ` below its set, by a `CLOSED` or by silence, is asked by one more
    /// `NEG-OPEN` for what lies there: a whole set names nothing more, so the window is covered and no cut is counted;
    /// one that is cut names the rest. An empty set is taken at its word. Source of truth: the events of the relay; the tap,
    /// which answers each such `REQ`, or drops it.
    #[tokio::test(start_paused = true)]
    async fn no_answer_below_a_set_is_no_proof() {
        for (newest, closed) in [(1_000, true), (1_000, false), (400, true), (400, false)] {
            let (events, w) = crowded(1_000, 3);
            let all = ids_of(&events);
            let play = Play {
                up: Box::new(move |text| match is_below(text) {
                    true if closed => {
                        let sub = text.split('"').nth(3).unwrap();
                        Up::Answer(format!(r#"["CLOSED","{sub}","error: too broad"]"#))
                    }
                    true => Up::Later(Vec::new()),
                    false => Up::Pass(text.to_owned()),
                }),
                ..Play::pass()
            };
            let relay = cuts_at(newest, false);
            let (_net, tap, mut run) = tapped_as(events, relay, play, limits()).await;
            let mut stage = Stage::new(u64::MAX);
            let (end, _) = stage.session(&mut run, 101, w).await;
            assert_eq!(
                (end.status, end.window),
                (Status::Ok, w),
                "{newest} {closed}"
            );
            assert_eq!((&stage.bodies, end.remote_ids), (&all, 1_000));
            tiles(&stage, w);
            let negs = asked(&tap).0;
            assert_eq!(negs, if newest == 1_000 { 2 } else { 4 });
            let empty = Window {
                t_from: T0 - DAY,
                t_to: T0,
            };
            let (end, _) = stage.session(&mut run, 102, empty).await;
            assert_eq!((end.status, end.window), (Status::Ok, empty));
        }
    }

    /// Property: a relay that refuses the `REQ` below its set for its traffic pauses the host as for any other request, and
    /// the next session goes on at that `REQ`: it compares nothing again and asks no body again. Source of truth: the tap,
    /// which refuses the first such `REQ`, and its log.
    #[tokio::test(start_paused = true)]
    async fn a_pause_below_a_set_is_kept() {
        let (events, w) = crowded(800, 3);
        let refused = AtomicBool::new(false);
        let play = Play {
            up: Box::new(move |text| {
                if is_below(text) && !refused.swap(true, Ordering::SeqCst) {
                    let sub = text.split('"').nth(3).unwrap();
                    return Up::Answer(format!(r#"["CLOSED","{sub}","rate-limited: slow down"]"#));
                }
                Up::Pass(text.to_owned())
            }),
            ..Play::pass()
        };
        let relay = cuts_at(usize::MAX, false);
        let (_net, tap, mut run) = tapped_as(events, relay, play, limits()).await;
        let mut stage = Stage::new(u64::MAX);
        let (end, _) = stage.session(&mut run, 101, w).await;
        assert_eq!((end.status, end.parked), (Status::Refused, true));
        assert!(end.window.is_empty() && run.table.paused(&run.url).is_some());
        let asks = stage.left.len();
        wait_out(&run).await;
        let (end, resumes) = stage.session(&mut run, 102, w).await;
        assert_eq!((end.status, end.window, resumes), (Status::Ok, w, true));
        assert_eq!((end.remote_ids, stage.left.len()), (800, asks));
        assert_eq!(asked(&tap), (1, 2));
    }

    /// Property: events that the relay serves by `REQ` and leaves out of its set prove no cut when they are of a restricted
    /// kind: with 150 of them in one second below the set, more than the request asks, the window is covered after two more
    /// `NEG-OPEN`s, down to that second and below it, and the row claims nothing in the second. One of a kind that the session claims proves it. Source of truth: the replay relay, which keeps
    /// the events out of its set by their ids (`Hostile::HideFromSet`).
    #[tokio::test(start_paused = true)]
    async fn a_restricted_kind_proves_no_cut() {
        let hides = |e: &Event| e.id.0[0].is_multiple_of(2);
        let key = &fixtures::keys()[0];
        let of = |kind: u16, at: u64, hidden: bool, n: usize| -> Vec<Event> {
            let event =
                |i: usize| fixtures::signed(key, at, Kind(kind), Vec::new(), format!("{kind} {i}"));
            (0..)
                .map(event)
                .filter(|e| hides(e) == hidden)
                .take(n)
                .collect()
        };
        let w = Window {
            t_from: T0,
            t_to: T0 + DAY,
        };
        for (kind, cuts) in [(1_059, 0), (1, 1)] {
            let mut events = of(1, T0 + 9 * HOUR, false, 300);
            events.extend(of(kind, T0 + HOUR, true, 150));
            let mut cfg = config(events, 0, vec![Hostile::HideFromSet { broad_req: false }]);
            cfg.classes = vec![ReplayClass::Nip77(cuts_at(usize::MAX, false))];
            let net = replay(cfg).await;
            let tap = Tap::play(net.addr(0), Play::pass()).await;
            let mut run = spawn_limits(Some(tap.addr), None, limits());
            assert_eq!(run.open().await.method, Method::Live);
            let mut stage = Stage::new(u64::MAX);
            let (end, _) = stage.session(&mut run, 101, w).await;
            let (negs, _) = asked(&tap);
            if cuts == 0 {
                assert_eq!((end.status, end.window, negs), (Status::Ok, w, 3));
                let second = format!(r#""saturated":[{{"second":{},"#, T0 + HOUR);
                assert!(end.filter.contains(&second), "{}", end.filter);
                assert_eq!(end.remote_ids, 300);
            } else {
                // Its set names none of them, whatever the window.
                assert_eq!((end.status, negs), (Status::Inconsistent, 4));
            }
        }
    }

    /// Property: rows that a relay leaves out of its sets after the limit prove no whole set: with 600 of them, of a
    /// restricted kind, between its newest 300 events and 300 older ones, a relay that compares its newest 500 rows is not
    /// read as whole while an older event did not come. Source of truth: the events of the relay; the window that the row
    /// of the session claims.
    #[tokio::test(start_paused = true)]
    async fn left_out_rows_hide_no_cut() {
        let hides = |e: &Event| e.id.0[0].is_multiple_of(2);
        let key = &fixtures::keys()[0];
        let of = |kind: u16, from: u64, every: u64, hidden: bool, n: u64| -> Vec<Event> {
            (0..n)
                .map(|i| {
                    (0..)
                        .map(|k| {
                            let at = from + i * every;
                            fixtures::signed(key, at, Kind(kind), Vec::new(), format!("{i} {k}"))
                        })
                        .find(|e| hides(e) == hidden)
                        .unwrap()
                })
                .collect()
        };
        let w = Window {
            t_from: T0,
            t_to: T0 + DAY,
        };
        // One second for all of them, as a stranger can publish them, and one second for each.
        for every in [0, 10] {
            let mut events = of(1, T0 + HOUR, 10, false, 300);
            events.extend(of(1, T0 + 12 * HOUR, 10, false, 300));
            let shown = ids_of(&events);
            events.extend(of(1_059, T0 + 6 * HOUR, every, true, 600));
            let mut cfg = config(events, 0, vec![Hostile::HideFromSet { broad_req: false }]);
            cfg.classes = vec![ReplayClass::Nip77(cuts_at(500, false))];
            let net = replay(cfg).await;
            let tap = Tap::play(net.addr(0), Play::pass()).await;
            let mut run = spawn_limits(Some(tap.addr), None, limits());
            assert_eq!(run.open().await.method, Method::Live);
            let mut stage = Stage::new(u64::MAX);
            let (end, _) = stage.session(&mut run, 101, w).await;
            let came = shown.intersection(&stage.bodies).count();
            assert!(
                end.window != w || came == shown.len(),
                "{every}: {:?} covers the window with {came} of {} events, {:?}",
                end.status,
                shown.len(),
                asked(&tap)
            );
        }
    }

    /// Property: a `COUNT` that the set itself exceeds proves nothing: the question goes out. Source of truth: the
    /// events of the relay; the tap, which writes 0 into each `COUNT` answer.
    #[tokio::test(start_paused = true)]
    async fn a_count_below_the_set_spares_nothing() {
        let (events, w) = crowded(1_200, 3);
        let all = ids_of(&events);
        let play = Play {
            down: Box::new(|text| {
                Some(match text.starts_with(r#"["COUNT""#) {
                    true => {
                        let sub = text.split('"').nth(3).unwrap();
                        format!(r#"["COUNT","{sub}",{{"count":0}}]"#)
                    }
                    false => text.to_owned(),
                })
            }),
            ..Play::pass()
        };
        let relay = cuts_at(500, true);
        let (_net, tap, mut run) = tapped_as(events, relay, play, limits()).await;
        let mut stage = Stage::new(u64::MAX);
        let (end, _) = stage.session(&mut run, 101, w).await;
        let came = all.intersection(&stage.bodies).count();
        assert!(
            end.window != w || came == all.len(),
            "{:?} covers the window with {came} of {} events, {:?}",
            end.status,
            all.len(),
            asked(&tap)
        );
    }

    /// Property: a whole relay whose sets have ids of a kind at `skip`, of which collect keeps the id alone, is covered by
    /// its sets. Source of truth: the relay, whose sets are whole.
    #[tokio::test(start_paused = true)]
    async fn skipped_ids_are_no_cut() {
        let key = &fixtures::keys()[0];
        let skipped = |i: u64| i.is_multiple_of(2);
        let events: Vec<Event> = (0..2_000)
            .map(|i| {
                let kind = Kind(if skipped(i) { 20_001 } else { 1 });
                fixtures::signed(key, T0 + DAY + i * 600, kind, Vec::new(), format!("{i}"))
            })
            .collect();
        let w = Window {
            t_from: T0,
            t_to: T0 + 20 * DAY,
        };
        let relay = cuts_at(usize::MAX, false);
        let known = events.iter().filter(|e| e.kind == Kind(20_001));
        let known: BTreeSet<EventId> = known.map(|e| e.id).collect();
        let mut cfg = config(events, 1, Vec::new());
        cfg.classes = vec![ReplayClass::Nip77(relay)];
        let net = replay(cfg).await;
        let tap = Tap::play(net.addr(0), Play::pass()).await;
        // The policy of an installation: the ephemeral kinds are at `skip`.
        let mut run = spawn_stored(Some(tap.addr), Stored::default(), None, None);
        while !matches!(run.next().await, Report::SessionOpen(_)) {}
        let mut stage = Stage::new(150);
        stage.skipped = known;
        let (end, _) = stage.session(&mut run, 101, w).await;
        assert_eq!(
            (end.status, end.window),
            (Status::Ok, w),
            "{} pieces, {:?}, {}",
            stage.took.len(),
            asked(&tap),
            end.filter
        );
    }

    /// Property: a whole relay whose answers below its sets prove nothing is not read in ever shorter pieces: it gets at
    /// most two `NEG-OPEN`s for each one that it gets when the answers prove its sets, and two more. Source of truth: the
    /// same relay behind a tap that passes the `REQ`s below the sets.
    #[tokio::test(start_paused = true)]
    async fn no_proof_keeps_the_size_of_the_pieces() {
        let key = &fixtures::keys()[0];
        let at = |i: u64| T0 + DAY + 600 * i;
        let event = |i: u64| fixtures::signed(key, at(i), Kind(1), Vec::new(), format!("{i}"));
        let events: Vec<Event> = (0..3_000).map(event).collect();
        // Inside one month.
        let w = Window {
            t_from: T0,
            t_to: T0 + 25 * DAY,
        };
        let mut negs = Vec::new();
        for closed in [false, true] {
            let play = Play {
                up: Box::new(move |text| match is_below(text) && closed {
                    true => {
                        let sub = text.split('"').nth(3).unwrap();
                        Up::Answer(format!(r#"["CLOSED","{sub}","error: too broad"]"#))
                    }
                    false => Up::Pass(text.to_owned()),
                }),
                ..Play::pass()
            };
            let of = Limits {
                piece_first: 100,
                ..limits()
            };
            let relay = cuts_at(usize::MAX, false);
            let (_net, tap, mut run) = tapped_as(events.clone(), relay, play, of).await;
            let mut stage = Stage::new(u64::MAX);
            let (end, _) = stage.session(&mut run, 101, w).await;
            negs.push(asked(&tap).0);
            let came = stage.bodies.len();
            assert_eq!(
                (end.status, end.window),
                (Status::Ok, w),
                "{closed}: {came} events, NEG-OPENs: {negs:?}"
            );
            assert_eq!(stage.bodies, ids_of(&events));
        }
        assert!(negs[1] <= 2 * negs[0] + 2, "NEG-OPENs: {negs:?}");
    }

    /// Property: a whole relay that ends the connection at each `REQ` below its set is read to the bottom of the window by
    /// its sets, though it has no more connections in a row than its budget: no question keeps a piece for ever. Source of
    /// truth: the events of the relay; the tap, which closes at each such `REQ`. It gets two of them in a course: each
    /// session that ended `ok` was one, as the others left theirs to the next.
    #[tokio::test(start_paused = true)]
    async fn a_question_that_ends_the_socket_ends() {
        let key = &fixtures::keys()[0];
        let at = |i: u64| T0 + DAY + 600 * i;
        let event = |i: u64| fixtures::signed(key, at(i), Kind(1), Vec::new(), format!("{i}"));
        let events: Vec<Event> = (0..3_000).map(event).collect();
        let w = Window {
            t_from: T0,
            t_to: T0 + 25 * DAY,
        };
        let play = Play {
            up: Box::new(|text| match is_below(text) {
                true => Up::Close,
                false => Up::Pass(text.to_owned()),
            }),
            ..Play::pass()
        };
        let of = Limits {
            piece_first: 100,
            ..limits()
        };
        let relay = cuts_at(usize::MAX, false);
        let (_net, tap, mut run) = tapped_as(events.clone(), relay, play, of).await;
        let mut stage = Stage::new(u64::MAX);
        let (mut left, mut ends) = (w, Vec::new());
        for n in 0..60 {
            let (end, _) = stage.session(&mut run, 101 + n, left).await;
            ends.push((end.status, end.window.t_to - end.window.t_from));
            if end.status == Status::Ok {
                left.t_to = end.window.t_from;
            }
            if left.is_empty() {
                break;
            }
            tokio::time::advance(Duration::from_secs(300)).await;
        }
        assert!(
            left.is_empty(),
            "{} of 25 days left, {} events, {:?}: {ends:?}",
            (left.t_to - left.t_from) / DAY,
            stage.bodies.len(),
            asked(&tap)
        );
        let courses = ends.iter().filter(|(s, _)| *s == Status::Ok).count();
        assert!(asked(&tap).1 <= 2 * courses, "{:?}, {courses}", asked(&tap));
    }

    /// Property: an answer below a set that has the ids of its oldest second and no other can be one that the relay cut at a
    /// limit of its own: it does not prove the set whole. Source of truth: a relay that compares its newest 400 events and
    /// answers 50 a `REQ`, with 50 ids of its set in the second of the cut, 70 more there and 300 below it.
    #[tokio::test(start_paused = true)]
    async fn an_answer_as_long_as_a_limit_is_no_proof() {
        let key = &fixtures::keys()[0];
        let at = |t: u64, n: u64| fixtures::signed(key, t, Kind(1), Vec::new(), format!("{t} {n}"));
        let second = T0 + 12 * HOUR;
        let mut events: Vec<Event> = (1..=350).map(|n| at(second + 9 * n, n)).collect();
        events.extend((0..120).map(|n| at(second, n)));
        events.extend((1..=300).map(|n| at(second - 9 * n, n)));
        let all = ids_of(&events);
        let w = Window {
            t_from: T0,
            t_to: T0 + DAY,
        };
        let play = Play {
            up: Box::new(|text| {
                if !is_below(text) {
                    return Up::Pass(text.to_owned());
                }
                let (head, limit) = text.rsplit_once(r#""limit":"#).unwrap();
                let n: usize = limit.trim_end_matches(['}', ']']).parse().unwrap();
                Up::Pass(format!(r#"{head}"limit":{}}}]"#, n.min(50)))
            }),
            ..Play::pass()
        };
        let relay = cuts_at(400, false);
        let (_net, _tap, mut run) = tapped_as(events, relay, play, limits()).await;
        let mut stage = Stage::new(u64::MAX);
        let (end, _) = stage.session(&mut run, 101, w).await;
        assert_eq!((end.status, end.window), (Status::Ok, w));
        assert_eq!(stage.bodies, all);
    }

    /// Property: a second with as many ids as one page holds is not asked again: the session asks below it, covers the
    /// window, and its row claims nothing in that second, where the set can be cut and no request tells. With an event
    /// below it the set is cut. Source of truth: the events of the relay; the key `saturated` of the `filter`.
    #[tokio::test(start_paused = true)]
    async fn a_full_second_is_not_claimed() {
        let (events, w) = crowded(700, 450);
        let relay = cuts_at(usize::MAX, false);
        let (_net, tap, mut run) = tapped_as(events, relay, Play::pass(), limits()).await;
        let mut stage = Stage::new(u64::MAX);
        let (end, _) = stage.session(&mut run, 101, w).await;
        assert_eq!((end.status, end.window), (Status::Ok, w));
        let second = T0 + DAY;
        let saturated = format!(r#""saturated":[{{"second":{second},"kinds":[]}}]"#);
        assert!(end.filter.contains(&saturated), "{}", end.filter);
        let there = Window {
            t_from: second,
            t_to: second + 1,
        };
        assert_eq!((end.remote_ids, &stage.cuts), (700, &vec![(there, 0)]));
        assert_eq!(asked(&tap), (1, 1));
    }

    /// Property: one second with more events than a set, a page and an answer of the relay have ends: the session passes over it,
    /// says in its row that it claims nothing there, and covers the rest of the window with every event of it; the
    /// questions do not grow with the events of the second. Also when the relay cuts the answer below the set, or
    /// gives none. A stranger decides how many events a second has. Source of truth: the events of the relay by their
    /// `created_at`; the log of the tap; docs/spec/collect.md#neg-cut.
    #[tokio::test(start_paused = true)]
    async fn a_second_above_every_size_is_passed_over() {
        let key = &fixtures::keys()[0];
        let at = |t: u64, n: u64| fixtures::signed(key, t, Kind(1), Vec::new(), format!("{t} {n}"));
        let second = T0 + 12 * HOUR;
        let w = Window {
            t_from: T0,
            t_to: T0 + DAY,
        };
        for flood in [600, 1_800] {
            for (newest, answers) in [(500, 500), (500, 50), (500, 0), (300, 500), (300, 50)] {
                let mut events: Vec<Event> = (0..250).map(|n| at(second + 1 + 9 * n, n)).collect();
                events.extend((0..250).map(|n| at(second - 1 - 9 * n, n)));
                let beside = ids_of(&events);
                events.extend((0..flood).map(|n| at(second, n)));
                let play = Play {
                    up: Box::new(move |text| {
                        if !is_below(text) {
                            return Up::Pass(text.to_owned());
                        }
                        let (head, limit) = text.rsplit_once(r#""limit":"#).unwrap();
                        let n: usize = limit.trim_end_matches(['}', ']']).parse().unwrap();
                        match answers {
                            0 => {
                                let sub = text.split('"').nth(3).unwrap();
                                Up::Answer(format!(r#"["CLOSED","{sub}","error: too broad"]"#))
                            }
                            most => Up::Pass(format!(r#"{head}"limit":{}}}]"#, n.min(most))),
                        }
                    }),
                    ..Play::pass()
                };
                let relay = cuts_at(newest, false);
                let (_net, tap, mut run) = tapped_as(events, relay, play, limits()).await;
                let mut stage = Stage::new(u64::MAX);
                let (end, _) = stage.session(&mut run, 101, w).await;
                let case = format!("{flood} events, sets of {newest}, answers of {answers}");
                assert_eq!((end.status, end.window), (Status::Ok, w), "{case}");
                let saturated = format!(r#""saturated":[{{"second":{second},"kinds":[]}}]"#);
                assert!(end.filter.contains(&saturated), "{case}: {}", end.filter);
                assert!(beside.is_subset(&stage.bodies), "{case}");
                tiles(&stage, w);
                let (negs, reqs) = asked(&tap);
                assert!(
                    negs <= 4 && reqs <= 4,
                    "{case}: {negs} NEG-OPEN, {reqs} REQ"
                );
            }
        }
    }

    /// Property: an event with an old `created_at` that the relay gets while the piece runs costs one more piece, which
    /// brings it, and counts against nobody. Source of truth: the event, published at the first request for bodies.
    #[tokio::test(start_paused = true)]
    async fn an_event_that_comes_late_is_found() {
        let (mut events, w) = crowded(600, 3);
        let late = events.remove(0);
        let all = ids_of(&events);
        let relay = cuts_at(usize::MAX, false);
        let (net, tap, mut run) = tapped_as(events, relay, Play::pass(), limits()).await;
        let mut stage = Stage::new(u64::MAX);
        run.actor
            .history(w, Class::Nip77, SESSION, Some(stage.local()));
        let need = loop {
            if let Report::Need {
                window,
                ids,
                most,
                reply,
                ..
            } = run.reports.recv().await.unwrap()
            {
                break (window, ids, most, reply);
            }
        };
        net.publish(0, late.clone());
        let (window, ids, most, reply) = need;
        reply.send(stage.need(window, ids, most)).unwrap();
        let (end, _) = stage.answers(&mut run).await;
        assert_eq!((end.status, end.window), (Status::Ok, w));
        assert_eq!(end.remote_ids, 600);
        assert_eq!(stage.bodies.len(), all.len() + 1);
        assert!(stage.bodies.contains(&late.id));
        assert_eq!((stage.cuts.len(), asked(&tap)), (1, (2, 2)));
    }

    /// Property: a piece has the ids that the memory of collect has room for, and no more than four times those that the
    /// relay serves in 2 min: it is cut by its `COUNT`, or without one by the length of the piece that was too large;
    /// the pieces lie end to end down to the bottom of the window, and each event comes once. A second is cut for the
    /// memory alone: one with more ids than room ends the session above it, and the next one, which starts with it,
    /// `refused_size`.
    /// With every body here one session names the whole window whatever the room. Source of truth:
    /// docs/spec/collect.md#nip77, "Pieces"; the members of each set, counted here.
    #[tokio::test(start_paused = true)]
    async fn pieces_follow_the_room() {
        let (events, w) = signed(3_000);
        for (counts, room, first) in [
            (true, 700, u64::MAX),
            (true, u64::MAX, 600),
            (false, 700, u64::MAX),
            (false, u64::MAX, 600),
        ] {
            let case = format!("{counts} {room} {first}");
            let play = if counts { Play::pass() } else { no_count() };
            let limits = Limits {
                piece_first: first,
                ..limits()
            };
            let (_net, _tap, mut run) = tapped_with(events.clone(), 1_000_000, play, limits).await;
            let mut stage = Stage::new(room);
            let (end, _) = stage.session(&mut run, 101, w).await;
            assert_eq!((end.status, end.window), (Status::Ok, w), "{case}");
            assert_eq!(end.found, 3_000, "{case}");
            let mut top = w.t_to;
            for (piece, ids) in &stage.took {
                assert_eq!(piece.t_to, top, "{case}");
                top = piece.t_from;
                assert!(*ids <= room, "{case}: {ids}");
            }
            assert_eq!(top, w.t_from, "{case}");
            let (_, ids) = stage.took[0];
            assert!(ids <= first.saturating_mul(4), "{case}: {ids}");
            if counts {
                assert_eq!(stage.named, 3_000, "{case}");
                assert!(ids <= first, "{case}: {ids}");
            }
            // Every body is here now.
            stage.took.clear();
            let (end, _) = stage.session(&mut run, 102, w).await;
            assert_eq!((end.status, end.window), (Status::Ok, w), "{case}");
            assert_eq!(
                stage.left.iter().filter(|n| **n > 0).count(),
                stage.left.len()
            );
        }

        let at = T0 + 5 * DAY;
        let w = Window {
            t_from: T0,
            t_to: T0 + 10 * DAY,
        };
        let mut set: Vec<Event> = (0..300).map(|i| member(i, at, 7)).collect();
        set.extend((300..360).map(|i| member(i, at + DAY + i, 7)));
        let play = Play {
            down: unserved(),
            ..Play::pass()
        };
        let (_net, _tap, mut run) = tapped(set, 1_000_000, play).await;
        let mut stage = Stage::new(100);
        let (end, _) = stage.session(&mut run, 101, w).await;
        assert_eq!((end.status, end.parked), (Status::Ok, false));
        assert_eq!(end.window.t_to, w.t_to);
        assert_eq!(stage.took.iter().map(|(_, n)| n).sum::<u64>(), 60);
        let w = Window {
            t_to: end.window.t_from,
            ..w
        };
        let (end, _) = stage.session(&mut run, 102, w).await;
        assert_eq!((end.status, end.parked), (Status::RefusedSize, false));
        assert!(end.window.is_empty());
        assert_eq!(w.t_to, at + 1);
    }

    /// Property: weeks with no event that is new here cost few requests: each piece after one with few ids starts at
    /// twice its length. The set lies in the oldest hours of 28 days, in one month; at the share of the first piece, 50 of 3,000 ids,
    /// the pieces above it would be over 400. Source of truth: docs/spec/collect.md#nip77, "Pieces"; the pieces, counted
    /// here: about one for each doubling of the length and of the distance to the set.
    #[tokio::test(start_paused = true)]
    async fn quiet_weeks_take_few_pieces() {
        let (events, w) = signed(3_000);
        let w = Window {
            t_to: w.t_from + 28 * DAY,
            ..w
        };
        let limits = Limits {
            piece_first: 50,
            ..limits()
        };
        let (_net, _tap, mut run) = tapped_with(events, 1_000_000, Play::pass(), limits).await;
        let mut stage = Stage::new(u64::MAX);
        let (end, _) = stage.session(&mut run, 101, w).await;
        assert_eq!((end.status, end.window), (Status::Ok, w));
        assert_eq!(end.found, 3_000);
        let quiet = stage.took.iter().filter(|(_, ids)| *ids == 0).count();
        assert!((1..=30).contains(&quiet), "{:?}", stage.took);
    }

    /// Property: a session that had its relay for `Limits::visit` ends `ok` after the piece that it is in, with the stretch
    /// of the pieces that it finished, and the next one goes on right below. Source of truth: a limit of 0, with which
    /// every session has one piece; the events that the relay holds.
    #[tokio::test(start_paused = true)]
    async fn a_visit_ends_after_its_piece() {
        let (events, mut left) = signed(1_500);
        let all = ids_of(&events);
        let limits = Limits {
            piece_first: 500,
            visit: Duration::ZERO,
            ..limits()
        };
        let (_net, _tap, mut run) = tapped_with(events, 1_000_000, Play::pass(), limits).await;
        let mut stage = Stage::new(u64::MAX);
        let mut n = 0;
        while !left.is_empty() {
            let (end, resumes) = stage.session(&mut run, 101 + n, left).await;
            assert_eq!((end.status, end.window.t_to), (Status::Ok, left.t_to));
            assert_eq!((end.parked, resumes), (false, false));
            left.t_to = end.window.t_from;
            n += 1;
            assert_eq!(u64::try_from(stage.took.len()).unwrap(), n);
        }
        assert!(n > 2, "{n} sessions");
        assert_eq!(stage.bodies, all);
    }

    /// Property: an audit that its visit ends is whole: its final row asked the stretch that it finished and nothing below,
    /// while a session of history says the whole window that it was given. Source of truth: as
    /// `a_visit_ends_after_its_piece`; docs/spec/collect.md#nip77, "The visit".
    #[tokio::test(start_paused = true)]
    async fn an_audit_ends_with_its_visit() {
        let (events, w) = signed(1_500);
        let all = ids_of(&events);
        let limits = Limits {
            piece_first: 500,
            visit: Duration::ZERO,
            ..limits()
        };
        let (_net, _tap, mut run) = tapped_with(events, 1_000_000, Play::pass(), limits).await;
        let mut stage = Stage::new(u64::MAX);
        let (mut left, mut n) = (w, 0);
        while !left.is_empty() {
            let (end, _) = stage.audit(&mut run, 101 + n, left).await;
            assert_eq!((end.status, end.window.t_to), (Status::Ok, left.t_to));
            assert_eq!(end.asked_from, end.window.t_from);
            let since = format!(r#""since":{},"#, end.window.t_from);
            assert!(end.filter.contains(&since), "{}", end.filter);
            assert!(end.filter.contains(r#""audit":true"#), "{}", end.filter);
            left.t_to = end.window.t_from;
            n += 1;
        }
        assert!(n > 2, "{n} audits");
        assert_eq!(stage.bodies, all);
        let (end, _) = stage.session(&mut run, 200, w).await;
        assert!(end.window.t_from > w.t_from);
        assert_eq!(end.asked_from, w.t_from);
    }

    /// Property: an audit that credit 0 stops in its piece leaves nothing: the next one compares the window from the top.
    /// What a session of history or a revisit left stays beside it, and the next session of that kind goes on with it.
    /// Source of truth: docs/spec/collect.md#nip77, "An open piece"; the credit that this test sets.
    #[tokio::test(start_paused = true)]
    async fn an_audit_leaves_nothing() {
        let (events, w) = signed(1_400);
        let all = ids_of(&events);
        let (_net, _tap, mut run) = tapped(events, 1_000_000, Play::pass()).await;
        let (mut stage, mut audit) = (Stage::new(u64::MAX), Stage::new(u64::MAX));
        (stage.dry, audit.dry) = (true, true);
        let pool = run.pool.clone();
        let credit = pool.credit().get();
        let end = |(end, resumes): (SessionEnd, bool)| (end.status, end.parked, resumes);
        let left = (Status::NoCredit, true, false);
        assert_eq!(end(stage.session(&mut run, 101, w).await), left);
        pool.credit().set(credit);
        let nothing = (Status::NoCredit, false, false);
        assert_eq!(end(audit.audit(&mut run, 102, w).await), nothing);
        pool.credit().set(credit);
        (stage.dry, audit.dry) = (false, false);
        let whole = (Status::Ok, false, false);
        assert_eq!(end(audit.audit(&mut run, 103, w).await), whole);
        // The relay gave the list of the whole window once more.
        assert_eq!((audit.took.len(), audit.again), (1, vec![all]));
        let resumed = (Status::Ok, false, true);
        assert_eq!(end(stage.session(&mut run, 104, w).await), resumed);
        assert_eq!((stage.named, stage.took.len()), (1_400, 1));
    }

    /// The kinds that a history session asks a relay whose probe found `filter`.
    fn asks(filter: ReqFilter) -> HistoryAsks {
        let policy = KindPolicy::new(&[], Level::Full).unwrap();
        let (_, lists) = watch::channel(Arc::new(LiveLists::of(&policy, []).unwrap()));
        let stored = Stored {
            history_filter: Some(filter),
            ..Stored::default()
        };
        spawn_stored(None, stored, None, Some(lists)).actor.asks()
    }

    /// Property: a session goes on with an open piece only when it asks the kinds that the piece was compared with; one
    /// that asks others, more or fewer, compares its window from the top, so its row names only kinds that it asked.
    /// Source of truth: the events that the relay holds, all of a kind that both filters ask; the lists of docs/spec/collect.md#second-filter.
    #[tokio::test(start_paused = true)]
    async fn a_piece_goes_on_with_its_kinds_alone() {
        let (events, w) = signed(1_400);
        let all = ids_of(&events);
        let (open, known) = (asks(ReqFilter::All), asks(ReqFilter::Known));
        assert_ne!(open, known);
        for (first, then) in [(&known, &known), (&open, &known), (&known, &open)] {
            let (_net, _tap, mut run) = tapped(events.clone(), 1_000_000, Play::pass()).await;
            let credit = run.pool.credit().get();
            let mut stage = Stage::new(u64::MAX);
            stage.dry = true;
            stage.asks = Some(first.clone());
            let (end, _) = stage.session(&mut run, 101, w).await;
            assert_eq!((end.status, end.parked), (Status::NoCredit, true));
            run.pool.credit().set(credit);
            stage.dry = false;
            stage.asks = Some(then.clone());
            let (end, resumes) = stage.session(&mut run, 102, w).await;
            assert_eq!((end.status, end.window), (Status::Ok, w));
            let same = first == then;
            assert_eq!((resumes, stage.again.len()), (same, usize::from(!same)));
            assert!(stage.again.iter().all(|list| *list == all));
            let listed = end.filter.contains(r#""listed":"#);
            assert_eq!(listed, then.kinds().is_some(), "{}", end.filter);
        }
    }

    /// Property: a session whose socket is lost in its piece, while the proxy is down, leaves nothing, and the next one
    /// compares the window from the top; when the relay itself takes no new connection, the piece stays. Source of truth:
    /// docs/spec/collect.md#own-fault, #tor (the reasons of a proxy); the tap, which closes the socket at the first
    /// request of bodies.
    #[tokio::test(start_paused = true)]
    async fn a_fault_of_our_own_leaves_nothing() {
        let (events, w) = signed(600);
        let mut cfg = config(events, 1, Vec::new());
        cfg.classes = vec![ReplayClass::Nip77(Nip77::default())];
        let net = replay(cfg).await;
        let answers = |reason, then| fake::Play {
            greeting: NO_AUTH.to_vec(),
            reply: Some(vec![5, reason, 0, 1, 0, 0, 0, 0, 0, 0]),
            then,
        };
        // "Connection refused" by the onion service, and "network unreachable", which only the proxy can say of itself.
        for (reason, fault) in [(5, None), (3, Some(OwnFault::Proxy))] {
            let cut = AtomicBool::new(true);
            let play = Play {
                up: Box::new(move |text| {
                    let bodies = text.starts_with(r#"["REQ""#) && text.contains(r#""ids""#);
                    if bodies && cut.swap(false, Ordering::Relaxed) {
                        return Up::Close;
                    }
                    Up::Pass(text.to_owned())
                }),
                ..Play::pass()
            };
            let tap = Tap::play(net.addr(0), play).await;
            let proxy = fake::Proxy::to(tap.addr).await;
            let guard = Guard::default().with_tor(Proxy::parse(&proxy.url()).unwrap());
            let mut run = spawn_onion(&format!("{}d.onion", "a".repeat(55)), guard, tap.addr);
            // It reports its dials too.
            while !matches!(run.reports.recv().await, Some(Report::SessionOpen(_))) {}

            let mut stage = Stage::new(u64::MAX);
            run.actor
                .history(w, Class::Nip77, SESSION, Some(LocalSet::default()));
            let end = loop {
                match run.reports.recv().await.unwrap() {
                    Report::Need {
                        window,
                        ids,
                        most,
                        reply,
                        ..
                    } => {
                        proxy.switch(answers(reason, Then::Close));
                        reply.send(stage.need(window, ids, most)).unwrap();
                    }
                    Report::Bodies {
                        asked,
                        compared,
                        reply,
                        ..
                    } => {
                        if let Some(next) = stage.next(asked, compared, reply.is_closed()) {
                            reply.send(next).unwrap();
                        }
                    }
                    Report::SessionEnd(end) => break end,
                    _ => {}
                }
            };
            let parks = fault.is_none();
            assert_eq!(run.actor.own_fault(), fault);
            assert_eq!((end.status, end.parked), (Status::Interrupted, parks));
            assert!(end.window.is_empty());

            proxy.switch(answers(0, Then::To(tap.addr)));
            while run.actor.is_held() {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            let (end, resumes) = stage.session(&mut run, 102, w).await;
            assert_eq!((end.status, end.window), (Status::Ok, w));
            assert_eq!((resumes, stage.again.len()), (parks, usize::from(!parks)));
        }
    }

    /// Property: a window of 2,500 members that the relay refuses above 1,000, naming that maximum, is cut by its
    /// `COUNT` into 3 pieces of equal length; each is counted again and reconciled, newest first, and gives one
    /// `Piece` whose `count`, `need` and `have` are the test's own counts in its bounds. Hostile: a relay whose
    /// `COUNT` is 7 above what its set holds: `count` is the relay's number, `need` and `have` what it reconciled.
    #[tokio::test(start_paused = true)]
    async fn reports_pieces() {
        let w = Window {
            t_from: T0,
            t_to: T0 + DAY,
        };
        let set = spread(2_500, w, 1);
        // A quarter of the set is local, and 30 local ids are not in the set.
        let mut local: Vec<(u64, EventId)> = set
            .iter()
            .step_by(4)
            .map(|e| (e.created_at, e.id))
            .collect();
        local.extend(spread(30, w, 2).iter().map(|e| (e.created_at, e.id)));
        let thirds: Vec<Window> = [2, 1, 0]
            .into_iter()
            .map(|i| Window {
                t_from: T0 + DAY * i / 3,
                t_to: T0 + DAY * (i + 1) / 3,
            })
            .collect();
        let remote: BTreeSet<EventId> = set.iter().map(|e| e.id).collect();
        let want = |lie: u64| -> Vec<Piece> {
            thirds
                .iter()
                .map(|&p| {
                    let count = set.iter().filter(|e| inside(p, e.created_at)).count();
                    let mine: Vec<&(u64, EventId)> =
                        local.iter().filter(|(at, _)| inside(p, *at)).collect();
                    let known = mine.iter().filter(|(_, id)| remote.contains(id)).count();
                    let count = u64::try_from(count).unwrap();
                    let known = u64::try_from(known).unwrap();
                    let have = u64::try_from(mine.len()).unwrap() - known;
                    (p, Some(count + lie), count - known, have)
                })
                .collect()
        };
        for lie in [0, 7] {
            let (_net, mut run) = nip77(set.clone(), 1_000, max_and_lie(1_000, lie)).await;
            run.actor.history(
                w,
                Class::Nip77,
                SESSION,
                Some(LocalSet::from(local.clone())),
            );
            let (got, end) = pieces(&mut run).await;
            assert_eq!((end.status, end.window), (Status::Ok, w), "lie {lie}");
            assert_eq!(got, want(lie), "lie {lie}");
            assert_eq!(end.remote_ids, 2_500);
        }
    }

    /// One generated case: the window, the `created_at` offsets of the relay's set inside it, and the largest set
    /// the relay serves. The set lies in the first `dense` hours of the window, so that pieces of 1 h can still be
    /// above the maximum (`refused_size`), and the maximum is mostly far below the set, so that the window halves
    /// many times.
    fn case() -> impl Strategy<Value = (Window, Vec<u64>, usize)> {
        let max_sync = prop_oneof![3 => 1..60usize, 1 => 60..1_500usize];
        (1..=192u64, max_sync)
            .prop_flat_map(|(hours, max_sync)| {
                let len = hours * HOUR;
                (Just(len), 1..=hours, Just(max_sync))
            })
            .prop_flat_map(|(len, dense, max_sync)| {
                (
                    Just(len),
                    collection::vec(0..dense * HOUR, 0..1_500),
                    Just(max_sync),
                )
            })
            .prop_map(|(len, offsets, max_sync)| {
                let w = Window {
                    t_from: T0,
                    t_to: T0 + len,
                };
                (w, offsets, max_sync)
            })
    }

    /// A relay without `COUNT`: the tap answers each `COUNT` with `CLOSED`.
    fn no_count() -> Play {
        Play {
            up: Box::new(|text| {
                if text.starts_with(r#"["COUNT""#) {
                    let sub = text.split('"').nth(3).unwrap();
                    Up::Answer(format!(
                        r#"["CLOSED","{sub}","error: COUNT is not served"]"#
                    ))
                } else {
                    Up::Pass(text.to_owned())
                }
            }),
            ..Play::pass()
        }
    }

    proptest! {
        // Each case runs a replay relay and an actor: fewer cases than a pure property.
        #![proptest_config(ProptestConfig {
            cases: 48,
            ..crate::common::config("proptest-regressions/sync.txt")
        })]

        /// Property: against a relay without `COUNT` that answers a set above its maximum with `NEG-ERR blocked`
        /// (no maximum named), whatever the window and the point of refusal, the session halves its window and
        /// reports each piece it reconciled once, with `count` `None`, inside the window and apart from the others;
        /// the `Piece` reports of an `ok` session tile what it covers with no gap or overlap, and each `need` is the
        /// relay's set in its bounds (the local set is empty). It covers the window down to an hour that the relay
        /// refuses: each next session goes on from there, and the last one covers the bottom or ends `refused_size`.
        #[test]
        fn pieces_tile_window((w, offsets, max_sync) in case()) {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .start_paused(true)
                .build()
                .unwrap();
            let set: Vec<Event> = offsets
                .iter()
                .zip(0..)
                .map(|(o, i)| member(i, w.t_from + o, 3))
                .collect();
            let (got, end, last) = runtime.block_on(async {
                let (_net, mut run) = nip77(set.clone(), max_sync, no_count()).await;
                run.actor.history(w, Class::Nip77, SESSION, None);
                let (got, end) = pieces(&mut run).await;
                let (mut last, mut left) = (end.status, w);
                left.t_to = end.window.t_from;
                // Each session has a piece of an hour at least.
                for n in 0..200 {
                    if last != Status::Ok || left.is_empty() {
                        break;
                    }
                    run.actor.history(left, Class::Nip77, SessionId(102 + n), None);
                    let (_, next) = run.until_end().await;
                    assert!(next.status != Status::Ok || next.window.t_from < left.t_to);
                    (last, left.t_to) = (next.status, next.window.t_from);
                }
                (got, end, (last, left.is_empty()))
            });
            prop_assert!(matches!(last, (Status::Ok, true) | (Status::RefusedSize, _)), "{:?}", last);
            let mut sorted: Vec<Window> = got.iter().map(|p| p.0).collect();
            sorted.sort_by_key(|p| p.t_from);
            for pair in sorted.windows(2) {
                prop_assert!(pair[0].t_to <= pair[1].t_from, "overlap: {:?}", sorted);
            }
            for (p, count, need, have) in &got {
                prop_assert!(w.t_from <= p.t_from && p.t_from < p.t_to && p.t_to <= w.t_to, "{:?}", p);
                prop_assert_eq!(*count, None);
                let held = set.iter().filter(|e| inside(*p, e.created_at)).count();
                prop_assert_eq!(*need, u64::try_from(held).unwrap(), "{:?}", p);
                prop_assert_eq!(*have, 0);
            }
            if end.status == Status::Ok {
                prop_assert_eq!(sorted.first().map(|p| p.t_from), Some(end.window.t_from));
                prop_assert_eq!(sorted.last().map(|p| p.t_to), Some(w.t_to));
                for pair in sorted.windows(2) {
                    prop_assert_eq!(pair[0].t_to, pair[1].t_from, "gap: {:?}", sorted);
                }
            } else {
                prop_assert_eq!(end.status, Status::RefusedSize);
            }
        }
    }
}
