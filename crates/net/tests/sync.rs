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
    use bigbrotr_net::actor::status::{NoLive, ReqFilter};
    use bigbrotr_net::actor::{
        HistoryAsks, Limits, LocalSet, Missed, Next, OwnFault, Report, SessionEnd, Stored, Took,
    };
    use bigbrotr_net::addr::Clock;
    use bigbrotr_net::dial::Guard;
    use bigbrotr_net::socks::Proxy;
    use bigbrotr_replay::fixtures::{sized_at, synthetic_at};
    use bigbrotr_replay::{Class as ReplayClass, Nip77};
    use proptest::collection;
    use proptest::prelude::*;
    use tokio::sync::watch;

    use crate::common::actor::{
        Run, config, limits, replay, spawn_limits, spawn_onion, spawn_stored,
    };
    use crate::common::socks::{self as fake, NO_AUTH, Then};
    use crate::common::tap::{DownHook, Frame, Play, Tap, Up};
    use crate::common::{DAY, times};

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
        let mut cfg = config(set, 1, Vec::new());
        cfg.classes = vec![ReplayClass::Nip77(Nip77 {
            max_sync,
            ..Nip77::default()
        })];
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
        /// The pieces taken, each with its ids, and the need ids of every list.
        took: Vec<(Window, u64)>,
        named: usize,
        /// The ids left at each body request, and the lists that the relay gave for `Next::Again`.
        left: Vec<usize>,
        compares: bool,
        again: Vec<BTreeSet<EventId>>,
        /// The credit goes to 0 with the first body that comes.
        dry: bool,
        /// It holds as many ids as one session may, with each piece.
        full: bool,
        /// It wants the lists alone: the relay holds ids that no `REQ` gets.
        lists: bool,
        /// The `created_at` of each body, and the least one of the ids of the open piece that were here before it.
        at: BTreeMap<EventId, u64>,
        oldest: Option<u64>,
        /// The session that runs compares its window from the top.
        anew: bool,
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
                took: Vec::new(),
                named: 0,
                left: Vec::new(),
                compares: false,
                again: Vec::new(),
                dry: false,
                full: false,
                lists: false,
                at: BTreeMap::new(),
                oldest: None,
                anew: false,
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
                        }
                        self.anew = !resumes;
                    }
                    Report::Copy { copy, .. } => {
                        self.came(copy.event());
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
                    Report::SessionEnd(end) => return (end, resumes),
                    _ => {}
                }
            }
        }

        fn came(&mut self, e: &Event) {
            self.bodies.insert(e.id);
            self.at.insert(e.id, e.created_at);
        }

        fn need(&mut self, window: Window, ids: Vec<EventId>, most: u64) -> Took {
            self.oldest = ids.iter().filter_map(|id| self.at.get(id)).min().copied();
            let anew = std::mem::take(&mut self.anew);
            if self.took.last().is_some_and(|(w, _)| *w == window) {
                let listed: BTreeSet<EventId> = ids.iter().copied().collect();
                self.failed.retain(|id| listed.contains(id));
                self.again.push(listed);
                if !anew {
                    return Took {
                        taken: true,
                        wanted: 0,
                        room: self.room,
                        full: self.full,
                    };
                }
                self.took.pop();
            }
            self.named += ids.len();
            let new = ids.iter().filter(|id| !self.bodies.contains(id));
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
                full: self.full,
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
                return Some(match (again, self.lists) {
                    (true, _) => Next::Again,
                    (_, true) => Next::Listed,
                    _ => Next::Done(self.oldest),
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
                    stage.came(copy.event());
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
        stage.lists = true;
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

    /// Property: a session that had its relay for `Limits::visit`, or of which collect holds as many ids as it may, ends `ok`
    /// after the piece that it is in, with the stretch of the pieces that it finished, and the next one goes on right below.
    /// Source of truth: a limit of 0, and a collect that says so with each piece, with which every session has one; the
    /// events that the relay holds.
    #[tokio::test(start_paused = true)]
    async fn a_visit_ends_after_its_piece() {
        for full in [false, true] {
            let (events, mut left) = signed(1_500);
            let all = ids_of(&events);
            let visit = match full {
                true => limits().visit,
                false => Duration::ZERO,
            };
            let limits = Limits {
                piece_first: 500,
                visit,
                ..limits()
            };
            let (_net, _tap, mut run) = tapped_with(events, 1_000_000, Play::pass(), limits).await;
            let mut stage = Stage::new(u64::MAX);
            stage.full = full;
            let mut n = 0;
            while !left.is_empty() {
                let (end, resumes) = stage.session(&mut run, 101 + n, left).await;
                assert_eq!((end.status, end.window.t_to), (Status::Ok, left.t_to));
                assert_eq!((end.parked, resumes), (false, false));
                left.t_to = end.window.t_from;
                n += 1;
                assert_eq!(u64::try_from(stage.took.len()).unwrap(), n, "{full}");
            }
            assert!(n > 2, "{full}: {n} sessions");
            assert_eq!(stage.bodies, all);
        }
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

    /// The broad questions of a log: each `REQ` of history that names no id.
    fn questions(log: &[Frame]) -> Vec<String> {
        let reqs = log.iter().filter(|f| f.out && f.head().0 == "REQ");
        let broad = reqs.filter(|f| f.text.contains(r#""since":"#));
        broad.map(|f| f.text.clone()).collect()
    }

    /// `play` in place of the relay for a broad question of a session, with its subscription id.
    fn at_the_question(answer: impl Fn(&str) -> Option<Up> + Send + Sync + 'static) -> Play {
        Play {
            up: Box::new(move |text| {
                let asks = text.starts_with(r#"["REQ""#) && text.contains(r#""since":"#);
                let sub = text.split('"').nth(3).unwrap_or_default();
                let played = asks.then(|| answer(sub)).flatten();
                played.unwrap_or_else(|| Up::Pass(text.to_owned()))
            }),
            ..Play::pass()
        }
    }

    /// The answer of a relay to `sub`: `events`, then `EOSE`.
    fn events_of(sub: &str, events: &[&String]) -> Up {
        let events = events.iter().map(|e| format!(r#"["EVENT","{sub}",{e}]"#));
        let texts = events.chain([format!(r#"["EOSE","{sub}"]"#)]);
        Up::Later(texts.map(|t| (Duration::ZERO, t)).collect())
    }

    /// Property: a set is whole when the pages below it, asked once the bodies came, bring no event that it does not name: one up
    /// to the oldest second that it names, and one below it down to the start of the piece. A piece of which every id is here
    /// already asks from the oldest one that collect knows, and an empty one asks its whole window. Source of truth: the events
    /// that the relay holds, and its frames.
    #[tokio::test(start_paused = true)]
    async fn two_questions_show_a_whole_set() {
        let (events, w) = signed(1_200);
        let oldest = events.iter().map(|e| e.created_at).min().unwrap();
        let empty = Window {
            t_from: T0,
            t_to: T0 + HOUR,
        };
        let (_net, tap, mut run) = tapped(events, 1_000_000, Play::pass()).await;
        let mut stage = Stage::new(u64::MAX);
        let mut asked = 0;
        for (n, w, untils) in [
            (101, w, vec![oldest, oldest - 1]),
            (102, w, vec![oldest, oldest - 1]),
            (103, empty, vec![empty.t_to - 1]),
        ] {
            let (end, _) = stage.session(&mut run, n, w).await;
            assert_eq!((end.status, end.window), (Status::Ok, w));
            assert_eq!((end.cut, end.unclaimed), (None, None));
            let asks = questions(&tap.history());
            assert_eq!(asks.len(), asked + untils.len(), "{asks:?}");
            for until in untils {
                let filter = format!(r#"{{"since":{},"until":{until},"limit":500}}"#, w.t_from);
                assert!(asks[asked].contains(&filter), "{asks:?}");
                asked += 1;
            }
        }
        assert_eq!(stage.bodies.len(), 1_200);
    }

    /// Property: a relay whose sets hold only its newest events, and say nothing of the rest, covers nothing with one that
    /// lacks an event: the session ends at that piece and names it for the pages, with the pieces above it covered; what came
    /// of it stays. An audit too. Source of truth: the events of the relay, its sets of 250 ids at most, and the windows, by
    /// hand: 100 events in ten days, and 600 in the hour below them.
    #[tokio::test(start_paused = true)]
    async fn a_cut_set_goes_to_pages() {
        let dense = synthetic_at(600, T0 + DAY);
        let sparse = synthetic_at(100, T0 + 2 * DAY);
        let w = Window {
            t_from: T0,
            t_to: T0 + 12 * DAY,
        };
        let events: Vec<Event> = dense.into_iter().chain(sparse).collect();
        let mut cfg = config(events.clone(), 1, Vec::new());
        cfg.classes = vec![ReplayClass::Nip77(Nip77 {
            newest: 250,
            ..Nip77::default()
        })];
        let net = replay(cfg).await;
        let limits = Limits {
            piece_first: 400,
            ..limits()
        };
        for audit in [false, true] {
            let mut run = spawn_limits(Some(net.addr(0)), None, limits);
            assert_eq!(run.open().await.method, Method::Live);
            let mut stage = Stage::new(u64::MAX);
            let (end, _) = match audit {
                true => stage.audit(&mut run, 101, w).await,
                false => stage.session(&mut run, 101, w).await,
            };
            let cut = end.cut.unwrap();
            assert_eq!((end.status, end.parked), (Status::Ok, false));
            assert_eq!((end.window.t_from, end.window.t_to), (cut.t_to, w.t_to));
            assert!(!end.window.is_empty() && !cut.is_empty());
            // Its set of 250 ids lacks events of the relay, and no set above it does. The question brings a page of them.
            let inside = |w: Window| events.iter().filter(move |e| w.contains(e.created_at));
            assert!((251..750).contains(&inside(cut).count()));
            assert!(inside(cut).all(|e| stage.bodies.contains(&e.id)));
            assert!(inside(end.window).all(|e| stage.bodies.contains(&e.id)));

            // A session of it alone, in one piece, covers nothing.
            let mut run = spawn_limits(Some(net.addr(0)), None, self::limits());
            assert_eq!(run.open().await.method, Method::Live);
            let (end, _) = match audit {
                true => stage.audit(&mut run, 102, cut).await,
                false => stage.session(&mut run, 102, cut).await,
            };
            assert_eq!((end.status, end.cut), (Status::Ok, Some(cut)));
            assert!(end.window.is_empty(), "{:?}", end.window);
        }
    }

    /// Property: only an answer of the relay shows a set whole. One that the relay closes, or breaks off twice, one with
    /// nothing from the second in which the set names an event, and ten of ten that are too large to read, prove nothing:
    /// nobody claims the piece, and the session ends all the same, as the relay will answer so again. One with an event of
    /// the piece that the set does not name sends it to pages, also when it lies above the question. A second that a
    /// stranger or large messages fill is a gap, and the rest of the piece is claimed. Source of truth: the frames that the
    /// tap sends in place of the relay, by hand.
    #[tokio::test(start_paused = true)]
    async fn what_an_answer_says_of_a_set() {
        enum Says {
            Unclaimed,
            Cut,
            Whole,
        }
        let (events, w) = signed(300);
        let json = |e: &Event| String::from_utf8(e.to_json()).unwrap();
        let other = json(&synthetic_at(1, T0 + DAY - 60)[0]);
        let newest = json(events.iter().max_by_key(|e| e.created_at).unwrap());
        let foreign = json(&synthetic_at(1, T0 - 30 * DAY)[0]);
        let above = json(&sized_at(400, w.t_to - 1));
        let one = |e: String| at_the_question(move |sub| Some(events_of(sub, &[&e])));
        // The oldest event of the set, and 19 above the message limit.
        let oldest = json(events.iter().min_by_key(|e| e.created_at).unwrap());
        let with_oldest = [oldest.clone(), above];
        let first = AtomicBool::new(true);
        let large = move |sub: &str| {
            let above = "a".repeat(limits().message_max);
            let mut texts = vec![format!(r#"["EVENT","{sub}",{oldest}]"#)];
            texts.extend((0..19).map(|_| format!(r#"["EVENT","{sub}",{{"content":"{above}"}}]"#)));
            texts.push(format!(r#"["EOSE","{sub}"]"#));
            let all = texts.into_iter().map(|t| (Duration::ZERO, t)).collect();
            first
                .swap(false, Ordering::Relaxed)
                .then_some(Up::Later(all))
        };
        let begun = AtomicBool::new(false);
        let once = move |_: &str| (!begun.swap(true, Ordering::Relaxed)).then_some(Up::Close);
        let plays: [(&str, Says, Play); 11] = [
            (
                "silence",
                Says::Unclaimed,
                at_the_question(|_| Some(Up::Later(Vec::new()))),
            ),
            (
                "closed for a login, and there is no key",
                Says::Unclaimed,
                at_the_question(|sub| {
                    Some(Up::Answer(format!(
                        r#"["CLOSED","{sub}","auth-required: sign in"]"#
                    )))
                }),
            ),
            (
                "closed",
                Says::Unclaimed,
                at_the_question(|sub| {
                    Some(Up::Answer(format!(
                        r#"["CLOSED","{sub}","error: too broad"]"#
                    )))
                }),
            ),
            (
                "lost",
                Says::Unclaimed,
                at_the_question(|_| Some(Up::Close)),
            ),
            ("lost once", Says::Whole, at_the_question(once)),
            (
                "empty",
                Says::Unclaimed,
                at_the_question(|sub| Some(Up::Answer(format!(r#"["EOSE","{sub}"]"#)))),
            ),
            ("not in the filter", Says::Unclaimed, one(newest)),
            ("foreign alone", Says::Unclaimed, one(foreign)),
            ("not named", Says::Cut, one(other)),
            (
                "not named, above the question",
                Says::Cut,
                at_the_question(move |sub| {
                    let [oldest, above] = &with_oldest;
                    Some(events_of(sub, &[oldest, above]))
                }),
            ),
            (
                "20 with the large ones",
                Says::Whole,
                at_the_question(large),
            ),
        ];
        for (case, says, play) in plays {
            let (_net, _tap, mut run) = tapped(events.clone(), 1_000_000, play).await;
            let mut stage = Stage::new(u64::MAX);
            let (end, _) = stage.session(&mut run, 101, w).await;
            let got = (end.status, end.cut, end.unclaimed, end.parked);
            let want = match says {
                Says::Unclaimed => (Status::Ok, None, Some(w), false),
                Says::Cut => (Status::Ok, Some(w), None, false),
                Says::Whole => (Status::Ok, None, None, false),
            };
            assert_eq!(got, want, "{case}");
            assert_eq!(end.window == w, matches!(says, Says::Whole), "{case}");
            let named = end.filter.contains(r#""saturated":"#);
            assert_eq!(named, case == "20 with the large ones", "{case}");
            // An event that the set does not name comes with the question, and stays.
            let more = usize::from(case == "not named");
            assert_eq!(stage.bodies.len(), 300 + more, "{case}");
        }

        // 19 events in the oldest second, 20, and more than a page, each of them named.
        let at = w.t_from + 5;
        let gap = format!(r#""saturated":[{{"second":{at}"#);
        for (n, named) in [(19, false), (20, true), (600, true)] {
            let second = (0..n).map(|i| sized_at(400 + i, at));
            let events = events.iter().cloned().chain(second).collect();
            let (_net, _tap, mut run) = tapped(events, 1_000_000, Play::pass()).await;
            let mut stage = Stage::new(u64::MAX);
            let (end, _) = stage.session(&mut run, 101, w).await;
            assert_eq!((end.cut, end.window), (None, w), "{n}");
            assert_eq!(end.filter.contains(&gap), named, "{n}: {}", end.filter);
            assert_eq!(stage.bodies.len(), 300 + n);
        }
    }

    /// Property: whatever a relay answers, always the same way, the sessions of its history come to the end of the window in a
    /// bounded number: they cover it, or pages ask what is left. Here it closes, stays silent or gives an error at each set
    /// of more than an hour, at the set with one second in it, and at each `COUNT`. A probe follows three ends in a row, as
    /// the runner asks for one. Source of truth: the frames of the tap, by hand.
    #[tokio::test(start_paused = true)]
    async fn an_answer_that_never_changes_ends_the_history() {
        let (events, w) = signed(300);
        let at = events[150].created_at;
        let of_sets = |broken: fn(u64, u64, u64) -> bool, how: fn(&str) -> Up| Play {
            up: Box::new(move |text| {
                if !text.starts_with(r#"["NEG-OPEN""#) {
                    return Up::Pass(text.to_owned());
                }
                let (since, until) = times(text).unwrap();
                match broken(since, until, at) {
                    true => how(text.split('"').nth(3).unwrap()),
                    false => Up::Pass(text.to_owned()),
                }
            }),
            ..Play::pass()
        };
        let long = |since: u64, until: u64, _| until - since >= HOUR;
        let with = |since: u64, until: u64, at| (since..=until).contains(&at);
        let error = |sub: &str| Up::Answer(format!(r#"["NEG-ERR","{sub}","error: timeout"]"#));
        let counts = Play {
            up: Box::new(|text| match text.starts_with(r#"["COUNT""#) {
                true => Up::Close,
                false => Up::Pass(text.to_owned()),
            }),
            ..Play::pass()
        };
        let plays: [(&str, bool, Play); 7] = [
            ("closes at a long set", false, of_sets(long, |_| Up::Close)),
            (
                "silent at a long set",
                false,
                of_sets(long, |_| Up::Later(Vec::new())),
            ),
            ("error at a long set", false, of_sets(long, error)),
            ("closes at one second", true, of_sets(with, |_| Up::Close)),
            (
                "silent at one second",
                true,
                of_sets(with, |_| Up::Later(Vec::new())),
            ),
            ("error at one second", true, of_sets(with, error)),
            ("closes at a count", false, counts),
        ];
        for (case, by_pages, play) in plays {
            let (_net, _tap, mut run) = tapped(events.clone(), 1_000_000, play).await;
            let mut stage = Stage::new(u64::MAX);
            let (mut left, mut n, mut in_a_row) = (w, 100, 0);
            while !left.is_empty() {
                n += 1;
                assert!(n < 110, "{case}: no end above {}", left.t_to);
                let (end, _) = stage.session(&mut run, n, left).await;
                if end.status == Status::RefusedSize {
                    break;
                }
                in_a_row = match end.window.is_empty() {
                    true => in_a_row + 1,
                    false => 0,
                };
                left.t_to = end.window.t_from;
                if in_a_row == 3 {
                    let probed = run.actor.probe(Vec::new()).await.unwrap();
                    assert_eq!(probed.probe.class, Class::Nip77, "{case}");
                    in_a_row = 0;
                }
            }
            assert_eq!(!left.is_empty(), by_pages, "{case}");
            assert!(left.is_empty() || left.t_to > at, "{case}");
        }
    }

    /// Property: a relay that adds an event of another month to each answer proves its sets as any other: the event is not
    /// kept and says nothing of the set. Source of truth: the 300 events of the relay, and the one that the tap adds.
    #[tokio::test(start_paused = true)]
    async fn a_foreign_event_in_each_answer_hides_no_proof() {
        let (events, w) = signed(300);
        let json = |e: &Event| String::from_utf8(e.to_json()).unwrap();
        let oldest = json(events.iter().min_by_key(|e| e.created_at).unwrap());
        let foreign = json(&synthetic_at(1, T0 - 30 * DAY)[0]);
        let play = Play {
            up: Box::new(move |text| {
                let sub = text.split('"').nth(3).unwrap_or_default();
                match text.starts_with(r#"["REQ""#) && text.contains(r#""since":"#) {
                    true => events_of(sub, &[&foreign, &oldest]),
                    false => Up::Pass(text.to_owned()),
                }
            }),
            ..Play::pass()
        };
        let (_net, tap, mut run) = tapped(events, 1_000_000, play).await;
        let mut stage = Stage::new(u64::MAX);
        let (end, _) = stage.session(&mut run, 101, w).await;
        assert_eq!((end.status, end.window, end.cut), (Status::Ok, w, None));
        assert_eq!(stage.bodies.len(), 300);
        assert_eq!(questions(&tap.history()).len(), 2);
    }

    /// Property: a set that a relay cut just above 30 events that it leaves out, all of one second as a stranger can publish
    /// them, is not whole: the page reaches past them, and pages ask the piece. With no event below them the set is whole.
    /// Source of truth: the events that the relay shows, and the answers that the tap makes from them.
    #[tokio::test(start_paused = true)]
    async fn events_that_a_relay_leaves_out_show_no_set_whole() {
        let newer = synthetic_at(300, T0 + 12 * HOUR);
        let least = newer.iter().map(|e| e.created_at).min().unwrap();
        let w = Window {
            t_from: T0,
            t_to: T0 + DAY,
        };
        for older in [300, 0] {
            let shown: Vec<Event> = newer
                .iter()
                .cloned()
                .chain(synthetic_at(older, T0 + HOUR))
                .collect();
            let text = |e: &Event| Some(String::from_utf8(e.to_json()).unwrap());
            let mut rows: Vec<(u64, Option<String>)> =
                shown.iter().map(|e| (e.created_at, text(e))).collect();
            rows.extend((0..30).map(|_| (least - 1, None)));
            rows.sort_by_key(|row| std::cmp::Reverse(row.0));
            let play = Play {
                up: Box::new(move |text| {
                    if !text.starts_with(r#"["REQ""#) || !text.contains(r#""since":"#) {
                        return Up::Pass(text.to_owned());
                    }
                    let sub = text.split('"').nth(3).unwrap();
                    let of = |key: &str| {
                        let digits = text.split(&format!(r#""{key}":"#)).nth(1).unwrap();
                        let digits = digits.split(|c: char| !c.is_ascii_digit()).next().unwrap();
                        digits.parse::<u64>().unwrap()
                    };
                    let inside = rows
                        .iter()
                        .filter(|row| (of("since")..=of("until")).contains(&row.0));
                    let taken = inside.take(usize::try_from(of("limit")).unwrap());
                    let events = taken.filter_map(|row| row.1.as_ref());
                    let mut texts: Vec<String> = events
                        .map(|e| format!(r#"["EVENT","{sub}",{e}]"#))
                        .collect();
                    texts.push(format!(r#"["EOSE","{sub}"]"#));
                    Up::Later(texts.into_iter().map(|t| (Duration::ZERO, t)).collect())
                }),
                ..Play::pass()
            };
            let mut cfg = config(shown.clone(), 1, Vec::new());
            cfg.classes = vec![ReplayClass::Nip77(Nip77 {
                newest: 300,
                ..Nip77::default()
            })];
            let net = replay(cfg).await;
            let tap = Tap::play(net.addr(0), play).await;
            let mut run = spawn_limits(Some(tap.addr), None, limits());
            assert_eq!(run.open().await.method, Method::Live);
            let mut stage = Stage::new(u64::MAX);
            let (end, _) = stage.session(&mut run, 101, w).await;
            assert_eq!(end.status, Status::Ok);
            let cut = (older > 0).then_some(w);
            let asks = questions(&tap.history());
            assert_eq!(end.cut, cut, "{older}: {:?}, {asks:?}", end.window);
            assert_eq!(end.window == w, cut.is_none(), "{older}");
        }
    }

    /// Property: a pause or credit 0 at the question leaves the piece with every body that came, and each next session asks the
    /// question alone until the relay answers it. Source of truth: the frames of the relay, and the credit that this test sets.
    #[tokio::test(start_paused = true)]
    async fn a_pause_at_the_question_asks_it_once_more() {
        let (events, w) = signed(300);
        for pauses in [1, 2] {
            let left = AtomicU64::new(pauses);
            let play = at_the_question(move |sub| {
                let more =
                    left.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
                let text = format!(r#"["CLOSED","{sub}","rate-limited: slow down"]"#);
                more.is_ok().then_some(Up::Answer(text))
            });
            let (_net, tap, mut run) = tapped(events.clone(), 1_000_000, play).await;
            let mut stage = Stage::new(u64::MAX);
            for n in 0..pauses {
                let (end, resumes) = stage.session(&mut run, 101 + n, w).await;
                assert_eq!((end.status, end.parked), (Status::Refused, true));
                assert!(end.window.is_empty() && end.cut.is_none());
                assert_eq!(resumes, n > 0);
                wait_out(&run).await;
            }
            let (end, resumes) = stage.session(&mut run, 110, w).await;
            assert_eq!((end.status, end.window), (Status::Ok, w));
            assert_eq!((end.cut, resumes), (None, true));
            let log = tap.history();
            // The questions that brought the pauses, and two that the relay answered.
            let asked = usize::try_from(pauses).unwrap() + 2;
            assert_eq!(questions(&log).len(), asked);
            let sent = |head: &str| log.iter().filter(|f| f.out && f.head().0 == head).count();
            // The bodies came in one request.
            assert_eq!((sent("NEG-OPEN"), sent("REQ")), (1, asked + 1));
        }

        let (_net, tap, mut run) = tapped(events, 1_000_000, Play::pass()).await;
        let credit = run.pool.credit().get();
        let mut stage = Stage::new(u64::MAX);
        stage.dry = true;
        let (end, _) = stage.session(&mut run, 101, w).await;
        assert_eq!((end.status, end.parked), (Status::NoCredit, true));
        assert_eq!(
            (stage.bodies.len(), questions(&tap.history()).len()),
            (300, 0)
        );
        run.pool.credit().set(credit);
        let (end, resumes) = stage.session(&mut run, 102, w).await;
        assert_eq!((end.status, end.window, resumes), (Status::Ok, w, true));
        assert_eq!(questions(&tap.history()).len(), 2);
    }

    /// Property: a relay that refuses broad filters, as its probe found, is not asked: its sets are read down to the bottom, and
    /// their events come, but no session claims a second of them. Source of truth: the events of the relay, its frames, and
    /// docs/spec/collect.md#set-proof.
    #[tokio::test(start_paused = true)]
    async fn sets_of_a_relay_that_refuses_the_question_claim_nothing() {
        let (events, w) = signed(1_200);
        let mut cfg = config(events.clone(), 1, Vec::new());
        cfg.classes = vec![ReplayClass::Nip77(Nip77::default())];
        let net = replay(cfg).await;
        let tap = Tap::play(net.addr(0), Play::pass()).await;
        let stored = Stored {
            no_live: Some(NoLive::BroadFiltersRefused),
            broad_filters_refused: Some(true),
            ..Stored::default()
        };
        let mut run = spawn_stored(Some(tap.addr), stored, None, None);
        let mut stage = Stage::new(u64::MAX);
        let (end, _) = stage.session(&mut run, 101, w).await;
        assert_eq!((end.status, end.unclaimed), (Status::Ok, Some(w)));
        assert!(end.window.is_empty() && end.cut.is_none());
        assert_eq!(stage.bodies, ids_of(&events));
        assert!(questions(&tap.history()).is_empty());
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
