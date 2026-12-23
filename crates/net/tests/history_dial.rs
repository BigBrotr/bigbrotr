//! Property: a history request whose dial of the history socket waits in the per-address table, for a place of a
//! full address, for the relay's new connections of the hour or across the refusal pause of its host, holds no
//! history permit while it waits (docs/spec/flow.md#idle-pools, docs/spec/flow.md#permits, items 3 and 4); a dial
//! that meets the pause does not wait for its end: the request ends `Paused`, its session `refused`
//! (docs/spec/collect.md#backoff, rule 3). Once the socket is open the request goes out with the permit of its
//! answer, as every history request does. One case for each history request of #1861: a page of a REQ walk, a body
//! fetch, a NIP-77 session with the answers of its samples. Taking the permits again is a new take under the credit, and no
//! history wait outlasts the credit: at credit 0 a request does not go out, its session ends `no_credit` and a fetch names
//! its ids unsent, with no wait for credit (docs/spec/collect.md#scheduler, "Budget"; docs/spec/collect.md#spot-checks;
//! docs/spec/collect.md#nip77), whether the credit falls to 0 during the dial or during the wait for room before it.
//! Sources of truth: the pool's own count of the bytes in use (`Pool::in_use`); the per-address table, filled by the
//! test by hand (`OTHER_SOCKETS` places of the address, `CONNECTIONS_PER_RELAY` connections of the hour); the replay
//! relay's count of upgrades; the tap, which reads the pool when each request of the actor reaches it; and the start
//! values of docs/spec/flow.md#permits, item 3 (2,500 B per event), by hand.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

// The tests sit in `mod history_dial` so that their names are `history_dial::<name>`.
mod history_dial {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::Duration;

    use bigbrotr_core::permit::{Pool, PoolKind};
    use bigbrotr_core::refusal::Pause;
    use bigbrotr_core::session::Status;
    use bigbrotr_core::url::RelayUrl;
    use bigbrotr_core::{Class, EventId, Method, SessionId, Window};
    use bigbrotr_net::actor::{LocalSet, Report, Stop};
    use bigbrotr_net::addr::{
        CONNECTIONS_PER_RELAY, Clock, Kind, OTHER_SOCKETS, Reach, SocketSlot, Table,
    };
    use bigbrotr_net::neg::ListRoom;
    use bigbrotr_replay::fixtures::{self, SYNTHETIC_BASE};
    use tokio::io::AsyncWriteExt;
    use tokio_tungstenite::tungstenite::Message;

    use crate::common::actor::{
        BASE_MS, POOL_BYTES, Run, config, limits, replay, spawn, spawn_probe, spawn_rooms, turn,
    };
    use crate::common::raw::{Conn, Raw, frame};
    use crate::common::tap::{Play, Tap, Up};

    /// The session of the work under test.
    const SESSION: SessionId = SessionId(101);
    /// The events of the relay, one a second from `SYNTHETIC_BASE` on.
    const EVENTS: usize = 10;
    /// The ids of the local set of a NIP-77 session: made up, so the relay has none of them.
    const LOCAL_IDS: u64 = 1_000;
    /// Turns of the runtime with the paused clock held: enough for a dial on loopback to reach its wait.
    const TURNS: usize = 1_000;
    /// A refusal pause of 600 s, longer than every step of a test that the pause ends.
    const PAUSE_MS: i64 = 600_000;

    /// The window of every session: it holds the `EVENTS` events of the relay.
    fn window() -> Window {
        Window {
            t_from: SYNTHETIC_BASE,
            t_to: SYNTHETIC_BASE + u64::try_from(EVENTS).unwrap(),
        }
    }

    /// A history request of #1861, the first of its session.
    #[derive(Clone, Copy, Debug)]
    enum Work {
        /// A page of a paged REQ walk: it reserves its page, 500 × 2,500 B.
        Walk,
        /// A body fetch of the relay's ten ids: it reserves 10 × 2,500 B.
        Fetch,
        /// A NIP-77 session: the answers of its three samples of 20 ids hold 60 × 2,500 B from its start but for the
        /// dials of its socket; its first request, `COUNT`, reserves nothing of its own, and its local set nothing of
        /// this pool.
        Sync,
    }

    impl Work {
        const ALL: [Work; 3] = [Work::Walk, Work::Fetch, Work::Sync];

        /// The work goes to the history queue of the actor, as collect gives it.
        fn give(self, s: &Setup) {
            match self {
                Work::Walk => s.run.actor.history(window(), Class::Paged, SESSION, None),
                Work::Fetch => s.run.actor.fetch(s.ids.clone(), SESSION),
                Work::Sync => {
                    let local: Vec<_> = (0..LOCAL_IDS)
                        .map(|i| {
                            let mut id = [0xab; 32];
                            id[..8].copy_from_slice(&i.to_be_bytes());
                            (SYNTHETIC_BASE + i % 10, EventId(id))
                        })
                        .collect();
                    s.run.actor.history(
                        window(),
                        Class::Nip77,
                        SESSION,
                        Some(LocalSet::from(local)),
                    );
                }
            }
        }

        /// The history permits of the actor when its first request reaches the relay (docs/spec/flow.md#permits).
        fn reserved(self) -> u64 {
            match self {
                Work::Walk => 500 * 2_500,
                Work::Fetch => u64::try_from(EVENTS).unwrap() * 2_500,
                Work::Sync => 3 * 20 * 2_500,
            }
        }

        /// The end of the work when the relay served it.
        fn served(self) -> Ended {
            match self {
                Work::Walk | Work::Sync => Ended::Session(Status::Ok),
                Work::Fetch => Ended::Fetched {
                    missed: 0,
                    unsent: 0,
                    refused: false,
                    budget: false,
                },
            }
        }

        /// The end of the work whose first request could not go out for the pause of the host: the session ends
        /// `refused`, and a fetch names each id unsent, stopped by the pause.
        fn paused(self) -> Ended {
            match self {
                Work::Walk | Work::Sync => Ended::Session(Status::Refused),
                Work::Fetch => Ended::Fetched {
                    missed: 0,
                    unsent: EVENTS,
                    refused: true,
                    budget: false,
                },
            }
        }

        /// The end of the work whose first request could not go out at credit 0: the session ends `no_credit`, and a
        /// fetch names each id unsent, stopped by the credit and not by a refusal: the relay failed no attempt
        /// (docs/spec/collect.md#nip77).
        fn budget(self) -> Ended {
            match self {
                Work::Walk | Work::Sync => Ended::Session(Status::NoCredit),
                Work::Fetch => Ended::Fetched {
                    missed: 0,
                    unsent: EVENTS,
                    refused: false,
                    budget: true,
                },
            }
        }
    }

    /// What keeps the dial of the history socket waiting in the per-address table (`Table::admit`).
    #[derive(Clone, Copy, Debug)]
    enum Wait {
        /// The `OTHER_SOCKETS` places of the address are held, as idle history sockets of other relays hold them.
        Place,
        /// The relay has used its `CONNECTIONS_PER_RELAY` new connections of the hour.
        Hour,
    }

    impl Wait {
        /// The table of the actor holds what makes its next dial to `at` wait; the places that it holds, whose drop
        /// ends the wait. The hour ends when the paused clock gets there.
        fn hold(self, run: &Run, at: SocketAddr) -> Vec<SocketSlot> {
            match self {
                Wait::Place => (0..OTHER_SOCKETS)
                    .map(|_| run.table.socket(at.ip(), Kind::Other).unwrap())
                    .collect(),
                Wait::Hour => {
                    for _ in 0..CONNECTIONS_PER_RELAY {
                        drop(run.table.try_admit(&run.url, &[at], Kind::Other).unwrap());
                    }
                    Vec::new()
                }
            }
        }
    }

    /// How the work of `SESSION` ended.
    #[derive(Debug, PartialEq, Eq)]
    enum Ended {
        /// The status of its session.
        Session(Status),
        /// The `Fetched` of a body fetch: the sizes of its lists, whether a refusal or a pause stopped it, and whether
        /// credit 0 did.
        Fetched {
            missed: usize,
            unsent: usize,
            refused: bool,
            budget: bool,
        },
    }

    /// A replay relay with `EVENTS` events behind a tap that reads the history pool of the actor at each of its
    /// frames, and the history part of the actor of that relay (`actor::spawn_probe`), whose NIP-77 sessions ask
    /// samples: every dial is a dial of the history socket.
    struct Setup {
        net: bigbrotr_replay::Handle,
        tap: Tap,
        run: Run,
        ids: Vec<EventId>,
        /// The message type of each frame of the actor, and the history permits of the actor when it reached the tap.
        seen: Arc<Mutex<Vec<(String, u64)>>>,
        /// The tap closes the connection of so many of the next frames of the actor, and the relay gets none of them.
        close: Arc<AtomicUsize>,
    }

    impl Setup {
        async fn new() -> Self {
            let corpus = fixtures::synthetic(EVENTS);
            let ids = corpus.iter().map(|e| e.id).collect();
            let net = replay(config(corpus, 1, Vec::new())).await;
            let pool: Arc<OnceLock<Pool>> = Arc::default();
            let seen = Arc::new(Mutex::new(Vec::new()));
            let (read, log) = (pool.clone(), seen.clone());
            let close = Arc::new(AtomicUsize::new(0));
            let closes = close.clone();
            let play = Play {
                up: Box::new(move |text| {
                    let held = read.get().unwrap().in_use(PoolKind::History);
                    let kind = text.split('"').nth(1).unwrap_or_default().to_owned();
                    log.lock().unwrap().push((kind, held));
                    let left = closes.load(Ordering::SeqCst);
                    if left > 0 {
                        closes.store(left - 1, Ordering::SeqCst);
                        return Up::Close;
                    }
                    Up::Pass(text.to_owned())
                }),
                ..Play::pass()
            };
            let tap = Tap::play(net.addr(0), play).await;
            let history = Pool::new(POOL_BYTES, POOL_BYTES, POOL_BYTES);
            history.credit().set(POOL_BYTES);
            assert!(pool.set(history.clone()).is_ok());
            let rooms = (history, ListRoom::new(POOL_BYTES));
            let run = spawn_rooms(tap.addr, limits(), rooms, true);
            Self {
                net,
                tap,
                run,
                ids,
                seen,
                close,
            }
        }

        /// The history permits of the actor when its first request reached the tap.
        fn first(&self) -> Option<u64> {
            self.seen.lock().unwrap().first().map(|(_, held)| *held)
        }

        /// The connections that reached the relay.
        fn upgrades(&self) -> usize {
            self.net.counters(0).upgrades.len()
        }

        /// The history permits that the actor holds, by the pool and by its status, which must agree.
        fn held(&self) -> u64 {
            let held = self.run.pool.in_use(PoolKind::History);
            assert_eq!(self.run.actor.status().credit_bytes, held);
            held
        }

        /// The refusal pause of the host of the relay begins now, for `PAUSE_MS`.
        fn pause(&self) -> Pause {
            let pause = Pause {
                until_ms: self.run.clock.unix_ms() + PAUSE_MS,
                wait_s: 600,
            };
            self.run.table.pause(&self.run.url, pause);
            pause
        }
    }

    /// Runs every task that can run, with the paused clock held: what waits for room or for time stays waiting.
    async fn settle(run: &Run) {
        let at = run.clock.unix_ms();
        for _ in 0..TURNS {
            turn().await;
        }
        assert_eq!(run.clock.unix_ms(), at, "the clock moved");
    }

    /// Waits, with the paused clock held, until the history socket opens: the relay counts its upgrade.
    async fn opened(s: &Setup, case: &str) {
        for _ in 0..TURNS {
            if s.upgrades() == 1 {
                break;
            }
            turn().await;
        }
        assert_eq!(s.upgrades(), 1, "{case}: the socket did not open");
    }

    /// The reports up to the end of the work of `SESSION`; a spot check gets no ids, so it passes. The
    /// copies drop here, and their permits with them.
    async fn ended(run: &mut Run) -> Ended {
        loop {
            match run.next().await {
                Report::Checkpoint { session, .. } => run.actor.check(session, Vec::new()),
                Report::SessionEnd(e) if e.session == SESSION => return Ended::Session(e.status),
                Report::Fetched {
                    session,
                    missed,
                    unsent,
                    refused,
                    budget,
                    ..
                } if session == SESSION => {
                    return Ended::Fetched {
                        missed: missed.len(),
                        unsent: unsent.len(),
                        refused,
                        budget,
                    };
                }
                _ => {}
            }
        }
    }

    /// Box 1 of #1861: while the dial of its history socket waits for a place of a full address, or for the relay's
    /// new connections of the hour, a walk page, a body fetch and a NIP-77 session with its samples hold no history
    /// permit. When the wait ends, the socket opens, the request goes out with the permit of its answer, the relay
    /// serves it, and every byte is back in the pool.
    #[tokio::test(start_paused = true)]
    async fn dial_waits_hold_no_permit() {
        for wait in [Wait::Place, Wait::Hour] {
            for work in Work::ALL {
                let case = format!("{work:?} waits for {wait:?}");
                let mut s = Setup::new().await;
                let held = wait.hold(&s.run, s.tap.addr);
                work.give(&s);
                // The dial looked the name up; it now waits in the table.
                s.run.lookups.recv().await.unwrap();
                settle(&s.run).await;
                assert_eq!(s.upgrades(), 0, "{case}: the dial did not wait");
                assert_eq!(s.held(), 0, "{case}: a history permit while the dial waits");
                let waits = |s: &Setup| s.run.table.reach(&s.run.url) == Reach::Wait;
                assert!(waits(&s), "{case}: no socket, and none in its dial");
                assert_eq!(s.run.table.history_sockets(), 0, "{case}");
                drop(held);
                assert_eq!(ended(&mut s.run).await, work.served(), "{case}");
                assert!(!waits(&s), "{case}: after the wait");
                assert_eq!(s.upgrades(), 1, "{case}");
                assert_eq!(s.first(), Some(work.reserved()), "{case}: the request out");
                assert_eq!(s.held(), 0, "{case}: after the work");
            }
        }
    }

    /// Box 2 of #1861: the refusal pause of the host begins while the dial waits for a place or for the hour. The
    /// request ends `Paused` while the pause runs, with no connection and no history permit; the session ends
    /// `refused`, and a fetch names each id unsent. The places that the test holds are still held: the dial did not
    /// wait for one either. The relay waits for its host while its dial waits for the hour, not for a place
    /// (`Status::host_wait`, `Table::holding`), and no longer once the pause ended the dial (the finding of #606 on
    /// the review of the merge in #1887).
    #[tokio::test(start_paused = true)]
    async fn dial_meets_pause() {
        for wait in [Wait::Place, Wait::Hour] {
            for work in Work::ALL {
                let case = format!("{work:?} waits for {wait:?}");
                let mut s = Setup::new().await;
                let held = wait.hold(&s.run, s.tap.addr);
                work.give(&s);
                s.run.lookups.recv().await.unwrap();
                settle(&s.run).await;
                assert_eq!(
                    s.run.actor.status().host_wait,
                    matches!(wait, Wait::Hour),
                    "{case}: the wait for the host before the pause"
                );
                let pause = s.pause();
                assert_eq!(ended(&mut s.run).await, work.paused(), "{case}");
                assert!(
                    !s.run.actor.status().host_wait,
                    "{case}: a wait for the host after the pause"
                );
                assert_eq!(
                    s.run.table.paused(&s.run.url),
                    Some(pause),
                    "{case}: the request ended after the pause"
                );
                assert_eq!((s.upgrades(), s.held()), (0, 0), "{case}");
                drop(held);
            }
        }
    }

    /// The pause begins after the request checked it and before its dial, while it waits for room in the history
    /// pool: the dial meets the pause at its first try, and the request ends as in `dial_meets_pause`, holding no
    /// permit. Before #1861 the dial waited for the end of the pause with the reservation held.
    #[tokio::test(start_paused = true)]
    async fn pause_before_the_dial() {
        for work in Work::ALL {
            let case = format!("{work:?}");
            let mut s = Setup::new().await;
            // Room for no reservation of the work: it waits for room after its check of the pause.
            s.run.pool.credit().set(1);
            work.give(&s);
            settle(&s.run).await;
            assert!(
                s.run.lookups.try_recv().is_err(),
                "{case}: a dial without room"
            );
            let pause = s.pause();
            s.run.pool.credit().set(POOL_BYTES);
            assert_eq!(ended(&mut s.run).await, work.paused(), "{case}");
            assert_eq!(s.run.table.paused(&s.run.url), Some(pause), "{case}");
            assert_eq!((s.upgrades(), s.held()), (0, 0), "{case}");
        }
    }

    /// The credit falls to 0 after the request checked it and before its dial, while it waits for room in the history
    /// pool (the finding of #606 on round 2 of the review of #1878): the walk page, the samples of the NIP-77
    /// session and the body fetch wait no longer. The work ends at once, with no dial and no permit held: `no_credit`,
    /// or each id unsent. Before the fix each waited for credit with no end (no end in 48 h of the paused clock).
    /// Restricted: a credit of 1 B is no credit 0, and the work waits for room with no end. Race: a credit that falls
    /// to 0 and comes back before the wait reads it ends nothing, and the work is served. Source of truth: the credit
    /// that the test sets, the pool's own count, the lookups of the actor's resolver (one per dial).
    #[tokio::test(start_paused = true)]
    async fn credit_0_before_the_dial() {
        for blink in [false, true] {
            for work in Work::ALL {
                let case = format!("{work:?}, back at once: {blink}");
                let mut s = Setup::new().await;
                s.run.pool.credit().set(1);
                work.give(&s);
                settle(&s.run).await;
                assert!(
                    s.run.lookups.try_recv().is_err(),
                    "{case}: a dial without room"
                );
                let mut reports = Vec::new();
                while let Ok(r) = s.run.reports.try_recv() {
                    reports.push(r);
                }
                assert!(
                    reports.iter().all(|r| matches!(r, Report::SessionOpen(_))),
                    "{case}: an end at credit 1 B: {reports:?}"
                );
                s.run.pool.credit().set(0);
                if blink {
                    s.run.pool.credit().set(POOL_BYTES);
                    assert_eq!(ended(&mut s.run).await, work.served(), "{case}");
                    assert_eq!(s.upgrades(), 1, "{case}");
                } else {
                    assert_eq!(ended(&mut s.run).await, work.budget(), "{case}");
                    assert!(s.run.lookups.try_recv().is_err(), "{case}: a dial");
                    assert_eq!(s.upgrades(), 0, "{case}");
                }
                assert_eq!(s.held(), 0, "{case}");
            }
        }
    }

    /// The race of `stop` with a dial that waits for a place: the actor ends at once, holds no permit, and no request
    /// reaches the relay; the session ends `interrupted`, and a fetch reports nothing (docs/spec/collect.md#nip77).
    #[tokio::test(start_paused = true)]
    async fn stop_while_the_dial_waits() {
        for work in Work::ALL {
            let case = format!("{work:?}");
            let mut s = Setup::new().await;
            let held = Wait::Place.hold(&s.run, s.tap.addr);
            work.give(&s);
            s.run.lookups.recv().await.unwrap();
            settle(&s.run).await;
            let Setup { net, run, .. } = s;
            let pool = run.pool.clone();
            let rest = run.stop(Stop::Removed).await;
            assert_eq!(pool.in_use(PoolKind::History), 0, "{case}");
            assert!(net.counters(0).upgrades.is_empty(), "{case}");
            let fetched = rest.iter().any(|r| matches!(r, Report::Fetched { .. }));
            let end = rest.iter().find_map(|r| match r {
                Report::SessionEnd(e) if e.session == SESSION => Some(e.status),
                _ => None,
            });
            match work {
                Work::Fetch => assert!(!fetched && end.is_none(), "{case}: {rest:?}"),
                Work::Walk | Work::Sync => assert_eq!(end, Some(Status::Interrupted), "{case}"),
            }
            drop(held);
        }
    }

    /// The race of `stop` with the permits that a dial gave back: the socket opened, and the permits wait for room
    /// to come back (the credit fell to 1 byte during the dial). The actor holds none of them while they wait, sends
    /// no request without them, and ends at `stop` with every byte in the pool.
    #[tokio::test(start_paused = true)]
    async fn stop_while_the_permits_come_back() {
        for work in Work::ALL {
            let case = format!("{work:?}");
            let mut s = Setup::new().await;
            let held = Wait::Place.hold(&s.run, s.tap.addr);
            work.give(&s);
            s.run.lookups.recv().await.unwrap();
            settle(&s.run).await;
            s.run.pool.credit().set(1);
            drop(held);
            // The socket opens on loopback while the clock is held.
            opened(&s, &case).await;
            settle(&s.run).await;
            assert_eq!(s.held(), 0, "{case}");
            assert!(
                s.seen.lock().unwrap().is_empty(),
                "{case}: a request without its permit"
            );
            let Setup { tap, run, .. } = s;
            let pool = run.pool.clone();
            drop(run.stop(Stop::Removed).await);
            assert_eq!(pool.in_use(PoolKind::History), 0, "{case}");
            assert!(tap.log().iter().all(|f| !f.out), "{case}");
        }
    }

    /// When the governor removes the credit while a dial waits.
    #[derive(Clone, Copy, Debug)]
    enum Zero {
        /// The credit is 0 when the socket opens.
        AtTheOpen,
        /// The credit is 1 B when the socket opens, so the permits that the dial gave back wait for room; then it
        /// falls to 0.
        WhileTheyWait,
    }

    /// The governor removes the credit while the dial of a history request waits for a place of a full address
    /// (the failing input of the review of #1878). No request waits for credit: the permits that the dial gave back do
    /// not come back, nothing goes out, and the work ends at once, also when the credit falls to 0 while they wait for
    /// room: the walk and the NIP-77 session end `no_credit`, and the body fetch names each id unsent. Before the fix the
    /// walk waited for credit with no end (no session end in 48 h of the paused clock), and so did the fetch (the
    /// finding of #606 on round 2 of that review), which held the place of its socket for as long as the credit
    /// stayed 0. The socket stays: when the credit comes back, the work goes out on it, with no second connection.
    #[tokio::test(start_paused = true)]
    async fn credit_falls_to_zero_during_the_dial() {
        for zero in [Zero::AtTheOpen, Zero::WhileTheyWait] {
            for work in Work::ALL {
                let case = format!("{work:?}, credit 0 {zero:?}");
                let mut s = Setup::new().await;
                let held = Wait::Place.hold(&s.run, s.tap.addr);
                work.give(&s);
                s.run.lookups.recv().await.unwrap();
                settle(&s.run).await;
                s.run.pool.credit().set(match zero {
                    Zero::AtTheOpen => 0,
                    Zero::WhileTheyWait => 1,
                });
                drop(held);
                opened(&s, &case).await;
                settle(&s.run).await;
                assert_eq!(s.held(), 0, "{case}: a permit at the open");
                s.run.pool.credit().set(0);
                assert_eq!(ended(&mut s.run).await, work.budget(), "{case}");
                assert!(
                    s.seen.lock().unwrap().is_empty(),
                    "{case}: a request at credit 0"
                );
                assert_eq!(s.held(), 0, "{case}: at credit 0");
                s.run.pool.credit().set(POOL_BYTES);
                work.give(&s);
                assert_eq!(ended(&mut s.run).await, work.served(), "{case}");
                assert_eq!(s.upgrades(), 1, "{case}: a second connection");
                assert_eq!(s.first(), Some(work.reserved()), "{case}");
                assert_eq!(s.held(), 0, "{case}: after the work");
            }
        }
    }

    /// The spot check of a walk must dial: the host of the relay reset the history connection while the walk waited
    /// for the ids of its check, so the `CLOSE` of the page fails and the socket is gone. The governor removed the
    /// credit meanwhile. The dial gives the rest of the page's reservation back, and at credit 0 it does not come
    /// back: the check does not go out, as one with no reservation left, and the walk ends `no_credit` at its last
    /// passed check (docs/spec/collect.md#spot-checks). Before the fix the check waited for credit with no end. The
    /// id asked is one that the relay holds: a check that went out would end the session `inconsistent`.
    #[tokio::test(start_paused = true)]
    async fn check_that_must_dial_at_credit_0() {
        let mut s = Setup::new().await;
        Work::Walk.give(&s);
        let session = loop {
            if let Report::Checkpoint { session, .. } = s.run.next().await {
                break session;
            }
        };
        assert_eq!(s.upgrades(), 1);
        // The pages of the walk, each `REQ` after the `CLOSE` of the one before.
        let pages = s.seen.lock().unwrap().len();
        s.tap.reset.notify_waiters();
        settle(&s.run).await;
        s.run.pool.credit().set(0);
        s.run.actor.check(session, vec![s.ids[0]]);
        assert_eq!(ended(&mut s.run).await, Ended::Session(Status::NoCredit));
        assert_eq!(s.upgrades(), 2, "the check dialled");
        assert_eq!(
            s.seen.lock().unwrap().len(),
            pages,
            "a frame after the pages"
        );
        assert_eq!(s.held(), 0);
    }

    /// The class probe sends no step without history credit, as a walk sends no page (docs/spec/collect.md#scheduler,
    /// "Budget"): a probe whose first dial waits for a place of a full address while the governor removes the credit
    /// gives no result once the socket opens, with no step out and no permit held. Before the fix the first step,
    /// which reserves no bytes, took its permit at credit 0, went out, and waited for credit to read its answer: no
    /// result within the hour.
    #[tokio::test(start_paused = true)]
    async fn probe_at_credit_0_after_the_dial() {
        let mut s = Setup::new().await;
        let held = Wait::Place.hold(&s.run, s.tap.addr);
        let result = s.run.actor.probe(s.ids.clone());
        s.run.lookups.recv().await.unwrap();
        settle(&s.run).await;
        s.run.pool.credit().set(0);
        drop(held);
        let result = tokio::time::timeout(Duration::from_secs(3_600), result).await;
        assert!(
            matches!(result, Ok(Err(_))),
            "a result, or a wait: {result:?}"
        );
        assert_eq!(s.upgrades(), 1);
        assert!(s.seen.lock().unwrap().is_empty(), "a step at credit 0");
        assert_eq!(s.held(), 0);
    }

    /// A restricted address: the name of the relay resolves to a private address, which the dial guard refuses
    /// (docs/spec/collect.md#dial-guard). The dial fails at once, before the table: the request ends unsent, the
    /// session `interrupted`, a fetch names each id unsent but not refused, no connection is made, and the permits
    /// that the dial gave back stay in the pool.
    #[tokio::test(start_paused = true)]
    async fn restricted_address() {
        for work in Work::ALL {
            let case = format!("{work:?}");
            let mut s = Setup::new().await;
            *s.run.address.lock().unwrap() = Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)));
            work.give(&s);
            let want = match work {
                Work::Walk | Work::Sync => Ended::Session(Status::Interrupted),
                Work::Fetch => Ended::Fetched {
                    missed: 0,
                    unsent: EVENTS,
                    refused: false,
                    budget: false,
                },
            };
            assert_eq!(ended(&mut s.run).await, want, "{case}");
            assert_eq!((s.upgrades(), s.held()), (0, 0), "{case}");
            s.run.lookups.recv().await.unwrap();
            assert!(s.run.lookups.try_recv().is_err(), "{case}: a second dial");
        }
    }

    /// The body fetch of one id that no relay holds is over, and the relay of `run` answered it.
    async fn fetched_one(run: &mut Run) {
        assert_eq!(
            ended(run).await,
            Ended::Fetched {
                missed: 1,
                unsent: 0,
                refused: false,
                budget: false,
            }
        );
    }

    /// Property: with a pool of one history socket (`Table::history_pool`) three relays get their body fetches, each on
    /// a socket that closes when the next relay needs the place, not at its idle close 600 s later, and at most one is
    /// open or in its dial at one time. Race: the three fetches come at once, then twice more while the sockets change
    /// hands. Restricted: the smallest pool. Hostile: the relay whose idle socket holds the place goes away without a
    /// word: its place still goes to the next one. Source of truth: docs/spec/collect.md#limits ("History sockets");
    /// the upgrades that each relay counts, the clock and the places of the table.
    #[tokio::test(start_paused = true)]
    async fn idle_socket_gives_its_place() {
        let net = replay(config(fixtures::synthetic(EVENTS), 3, Vec::new())).await;
        let first = spawn_probe(net.addr(0));
        let table = first.table.clone();
        table.history_pool(1);
        let (second, third) = (
            first.beside_probe(net.addr(1)),
            first.beside_probe(net.addr(2)),
        );
        let mut runs = [first, second, third];
        let id = vec![EventId([0xee; 32])];
        let started = runs[0].clock.unix_ms();
        for round in 1..=3 {
            for run in &runs {
                run.actor.fetch(id.clone(), SESSION);
            }
            for run in &mut runs {
                fetched_one(run).await;
                assert!(table.history_sockets() <= 1, "round {round}");
            }
        }
        let upgrades = |i: usize| net.counters(i).upgrades.len();
        assert!((0..3).all(|i| (1..=3).contains(&upgrades(i))));
        assert!(
            (0..3).map(upgrades).sum::<usize>() >= 5,
            "one for each change"
        );

        runs[0].actor.fetch(id.clone(), SESSION);
        fetched_one(&mut runs[0]).await;
        settle(&runs[0]).await;
        net.kill(0).await;
        runs[1].actor.fetch(id, SESSION);
        fetched_one(&mut runs[1]).await;
        let waited_ms = runs[0].clock.unix_ms() - started;
        assert!(waited_ms < 60_000, "an idle close: {waited_ms} ms");
        for run in runs {
            drop(run.stop(Stop::Clean).await);
        }
        assert_eq!(table.history_sockets(), 0);
    }

    /// Property: the live socket of a relay that drops in minute 35 of the hour is open again within a minute, though two
    /// relays share a pool of one history socket and each asks a body at each minute, so each request takes the socket of
    /// the other one: history opens 4 connections to each relay and waits for the next hour, where it goes on. Source of
    /// truth: docs/spec/collect.md#limits (12 an hour to a relay, 6 of them of live, 2 of the census); the upgrades and
    /// the live subscriptions of the replay relays, on the paused clock. Race: requests of history wait for the hour when
    /// the live socket drops, and again when it drops once more at the end of the wait. Restricted: the smallest pool.
    #[tokio::test(start_paused = true)]
    async fn live_comes_back_beside_history() {
        const HOUR_MS: i64 = 3_600_000;
        let net = replay(config(fixtures::synthetic(EVENTS), 2, Vec::new())).await;
        let first = spawn(Some((&net, 0)), None);
        let second = first.beside_probe(net.addr(1));
        let (clock, table) = (first.clock.clone(), first.table.clone());
        table.history_pool(1);
        // The next hour: the wall clock steps to its start.
        let hour_ms = BASE_MS - BASE_MS.rem_euclid(HOUR_MS) + HOUR_MS;
        clock.step(hour_ms - clock.unix_ms());
        let mut runs = [first, second];
        let urls = [runs[0].url.clone(), runs[1].url.clone()];
        // Up to `minute` of the hour, with a body request to each relay at each minute from `from` on.
        let mut pass = async |from: i64, minute: i64| {
            for m in from..minute {
                for (run, url) in runs.iter_mut().zip(&urls) {
                    let now = clock.unix_ms();
                    table.others(url, now - now.rem_euclid(HOUR_MS), 2, 10);
                    run.actor.fetch(vec![EventId([0xee; 32])], SESSION);
                }
                let end = Duration::from_millis(
                    u64::try_from(hour_ms + (m + 1) * 60_000 - clock.unix_ms()).unwrap(),
                );
                let [a, b] = &mut runs;
                // The channels stay empty: a full one holds the actor.
                let _ = tokio::time::timeout(end, async {
                    loop {
                        tokio::select! {
                            r = a.reports.recv() => drop(r.unwrap()),
                            r = b.reports.recv() => drop(r.unwrap()),
                        }
                    }
                })
                .await;
            }
        };
        let upgrades = || [0, 1].map(|i| net.counters(i).upgrades.len());
        pass(0, 35).await;
        assert_eq!(net.live_subscriptions(0), 1);
        assert_eq!(upgrades(), [1 + 4, 4]);
        for (from, minute, drops) in [(35, 36, 1), (36, 37, 2)] {
            net.kill(0).await;
            net.restart(0).await.unwrap();
            pass(from, minute).await;
            assert_eq!(net.live_subscriptions(0), 1, "drop {drops}");
            assert_eq!(upgrades(), [1 + 4 + drops, 4], "drop {drops}");
        }
        pass(37, 60).await;
        assert_eq!(upgrades(), [1 + 4 + 2, 4], "to the end of the hour");
        pass(60, 65).await;
        let [_, more] = upgrades();
        assert!(more > 4, "history goes on in the next hour");
        for run in runs {
            drop(run.stop(Stop::Clean).await);
        }
    }

    /// The case that #1861 measured: twelve relays on the address of a thirteenth hold its twelve history places
    /// with idle history sockets, and are then stopped; those sockets give their places back only at their idle
    /// close, 600 s after their last request. A walk of the thirteenth relay waits for a place all that time and
    /// holds no history permit; after the idle close it gets its place, the relay serves the walk, and the pool is
    /// back at zero.
    #[tokio::test(start_paused = true)]
    async fn idle_sockets_of_stopped_relays() {
        let others = OTHER_SOCKETS;
        let corpus = fixtures::synthetic(EVENTS);
        let net = replay(config(corpus, others + 1, Vec::new())).await;
        let mut run = spawn_probe(net.addr(0));
        let mut idle = Vec::new();
        for i in 1..=others {
            let mut other = run.beside_probe(net.addr(i));
            other.actor.fetch(vec![EventId([0xee; 32])], SESSION);
            loop {
                if let Report::Fetched { missed, .. } = other.next().await {
                    assert_eq!(missed.len(), 1);
                    break;
                }
            }
            idle.push(other);
        }
        for i in 1..=others {
            net.kill(i).await;
        }
        run.actor.history(window(), Class::Paged, SESSION, None);
        assert_eq!(run.open().await.method, Method::Req);
        run.lookups.recv().await.unwrap();
        settle(&run).await;
        assert!(net.counters(0).upgrades.is_empty(), "the walk did not wait");
        assert_eq!(run.pool.in_use(PoolKind::History), 0);
        assert_eq!(ended(&mut run).await, Ended::Session(Status::Ok));
        assert_eq!(net.counters(0).upgrades.len(), 1);
        assert_eq!(run.pool.in_use(PoolKind::History), 0);
        for other in idle {
            drop(other.stop(Stop::Clean).await);
        }
    }

    /// Property: a relay that closes the history socket while it stands without work costs the next work one new
    /// connection and nothing else: the work is served, and it writes one row. So for a walk, a body fetch and a NIP-77
    /// session. The close comes while the actor has no work, and then the place of the socket is free at once, or it
    /// crosses the first request of the work, which the relay never reads. Hostile: a relay that closes the next
    /// connection at its request too: the work ends there, with no third connection. Source of truth:
    /// docs/spec/collect.md#limits ("History sockets"); the upgrades that the relay counts, the frames in the log of the
    /// tap, the events of the relay.
    #[tokio::test(start_paused = true)]
    async fn idle_socket_closed_by_relay() {
        for work in Work::ALL {
            for closes in [0, 1, 2] {
                let what = format!("{work:?}, {closes} requests closed");
                let mut s = Setup::new().await;
                work.give(&s);
                assert_eq!(ended(&mut s.run).await, work.served(), "{what}");
                settle(&s.run).await;
                assert_eq!(s.run.table.history_sockets(), 1, "{what}");
                if closes == 0 {
                    s.tap.reset.notify_waiters();
                    settle(&s.run).await;
                    assert_eq!(s.run.table.history_sockets(), 0, "{what}");
                }
                s.close.store(closes, Ordering::SeqCst);
                work.give(&s);
                let end = ended(&mut s.run).await;
                let lost = match work {
                    Work::Walk | Work::Sync => Ended::Session(Status::Interrupted),
                    Work::Fetch => Ended::Fetched {
                        missed: EVENTS,
                        unsent: 0,
                        refused: false,
                        budget: false,
                    },
                };
                assert_eq!(
                    end,
                    if closes == 2 { lost } else { work.served() },
                    "{what}"
                );
                assert_eq!(s.upgrades(), 2, "{what}");
                let rows = usize::from(!matches!(work, Work::Fetch)) * 2;
                assert_eq!(s.run.asked, vec![SESSION; rows], "{what}");
                let rest = s.run.stop(Stop::Clean).await;
                let ends = |r: &Report| matches!(r, Report::SessionEnd(_) | Report::Fetched { .. });
                assert!(!rest.iter().any(ends), "{what}: {rest:?}");
            }
        }
    }

    /// Restricted: the relay closes the idle history socket at the first request of the next work, and it has no new
    /// connection left in the hour: the work ends at once, unsent, and holds its session, its window and its month for no
    /// next hour. Source of truth: docs/spec/collect.md#history-reach ("Work that would wait for the next hour is not
    /// given"); the clock of the test and the upgrades that the relay counts.
    #[tokio::test(start_paused = true)]
    async fn closed_idle_socket_waits_for_no_hour() {
        for work in Work::ALL {
            let mut s = Setup::new().await;
            work.give(&s);
            assert_eq!(ended(&mut s.run).await, work.served(), "{work:?}");
            settle(&s.run).await;
            s.run.asked.clear();
            let at = s.run.clock.unix_ms();
            let hour = at - at.rem_euclid(3_600_000);
            s.run
                .table
                .others(&s.run.url, hour, CONNECTIONS_PER_RELAY, 0);
            s.close.store(1, Ordering::SeqCst);
            work.give(&s);
            let end = ended(&mut s.run).await;
            let waited = s.run.clock.unix_ms() - at;
            let unsent = match work {
                Work::Walk | Work::Sync => Ended::Session(Status::Interrupted),
                Work::Fetch => Ended::Fetched {
                    missed: 0,
                    unsent: EVENTS,
                    refused: false,
                    budget: false,
                },
            };
            assert_eq!((end, s.upgrades()), (unsent, 1), "{work:?}, {waited} ms");
            assert!(waited < 60_000, "{work:?} waited {waited} ms");
            assert!(s.run.asked.is_empty(), "{work:?}");
        }
    }

    /// Restricted: a relay leaves the `NEG-OPEN` of 4 h without an answer, and another role takes the last connections of
    /// its hour meanwhile. The silence ends the socket, so the next piece needs a dial: the session ends at once, covers
    /// nothing and holds its month for no next hour. It has its row, as the relay was asked. With a connection left it
    /// goes on with shorter pieces and covers its window. The next piece starts with its `COUNT`, or with its `NEG-OPEN`
    /// on a relay without `COUNT`. Source of truth: docs/spec/collect.md#history-reach; the clock of the test and the
    /// upgrades that the relay counts.
    #[tokio::test(start_paused = true)]
    async fn silent_piece_waits_for_no_hour() {
        let w = Window {
            t_from: SYNTHETIC_BASE,
            t_to: SYNTHETIC_BASE + 4 * 3_600,
        };
        for (counts, left) in [(true, false), (false, false), (true, true), (false, true)] {
            let what = format!("COUNT: {counts}, a connection left: {left}");
            let net = replay(config(fixtures::synthetic(EVENTS), 1, Vec::new())).await;
            let silent = AtomicUsize::new(0);
            let table: Arc<OnceLock<_>> = Arc::default();
            let of_run = table.clone();
            let play = Play {
                up: Box::new(move |text| {
                    if text.starts_with(r#"["COUNT""#) && !counts {
                        let sub = text.split('"').nth(3).unwrap();
                        return Up::Answer(format!(r#"["CLOSED","{sub}","unsupported: COUNT"]"#));
                    }
                    if text.starts_with(r#"["NEG-OPEN""#)
                        && silent.fetch_add(1, Ordering::SeqCst) == 0
                    {
                        if !left {
                            let (table, url, hour): &(Table, RelayUrl, i64) = of_run.get().unwrap();
                            table.others(url, *hour, CONNECTIONS_PER_RELAY, 0);
                        }
                        return Up::Later(Vec::new());
                    }
                    Up::Pass(text.to_owned())
                }),
                ..Play::pass()
            };
            let tap = Tap::play(net.addr(0), play).await;
            let mut run = spawn_probe(tap.addr);
            let at = run.clock.unix_ms();
            let hour = at - at.rem_euclid(3_600_000);
            let told = (run.table.clone(), run.url.clone(), hour);
            assert!(table.set(told).is_ok());
            let local = Some(LocalSet::from(Vec::new()));
            run.actor.history(w, Class::Nip77, SESSION, local);
            let end = loop {
                if let Report::SessionEnd(e) = run.next().await {
                    break e;
                }
            };
            let waited = run.clock.unix_ms() - at;
            assert!(end.asked, "{what}");
            let upgrades = net.counters(0).upgrades.len();
            if left {
                assert_eq!(
                    (end.status, end.window, upgrades),
                    (Status::Ok, w, 2),
                    "{what}"
                );
            } else {
                assert_eq!(
                    (end.status, upgrades),
                    (Status::Interrupted, 1),
                    "{what}, {waited} ms"
                );
                assert!(end.window.is_empty(), "{what}");
                assert!(waited < 60_000, "{what}: waited {waited} ms");
            }
        }
    }

    /// Property: a relay that is silent on a set of more than `serves` hours costs a session at most two silences, so three
    /// connections, the ones that live and the census leave history in an hour: its 48 h are covered in one session,
    /// with `COUNT` or without. Else each session of the relay ends for want of a connection, covers nothing, and the next
    /// one asks the same pieces again. Source of truth: docs/spec/collect.md#nip77 ("Windows"); the upgrades that the relay
    /// counts.
    #[tokio::test(start_paused = true)]
    async fn silent_pieces_fit_the_hour() {
        const HOUR: u64 = 3_600;
        let w = Window {
            t_from: SYNTHETIC_BASE,
            t_to: SYNTHETIC_BASE + 48 * HOUR,
        };
        for (counts, serves) in [(true, 1), (true, 3), (true, 12), (false, 1), (false, 3)] {
            let what = format!("COUNT: {counts}, {serves} h");
            let net = replay(config(fixtures::synthetic(EVENTS), 1, Vec::new())).await;
            let play = Play {
                up: Box::new(move |text| {
                    let bound = |key: &str| -> u64 {
                        let rest = text.split_once(key).unwrap().1;
                        let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap();
                        rest[..end].parse().unwrap()
                    };
                    if text.starts_with(r#"["COUNT""#) && !counts {
                        let sub = text.split('"').nth(3).unwrap();
                        return Up::Answer(format!(r#"["CLOSED","{sub}","unsupported: COUNT"]"#));
                    }
                    if text.starts_with(r#"["NEG-OPEN""#)
                        && bound(r#""until":"#) + 1 - bound(r#""since":"#) > serves * HOUR
                    {
                        return Up::Later(Vec::new());
                    }
                    Up::Pass(text.to_owned())
                }),
                ..Play::pass()
            };
            let tap = Tap::play(net.addr(0), play).await;
            let mut run = spawn_probe(tap.addr);
            let mut ends = Vec::new();
            for _ in 0..3 {
                let at = run.clock.unix_ms();
                let hour = at - at.rem_euclid(3_600_000);
                run.table
                    .others(&run.url, hour, CONNECTIONS_PER_RELAY - 3, 0);
                let local = Some(LocalSet::from(Vec::new()));
                run.actor.history(w, Class::Nip77, SESSION, local);
                let end = loop {
                    if let Report::SessionEnd(e) = run.next().await {
                        break e;
                    }
                };
                ends.push((end.status, end.window, net.counters(0).upgrades.len()));
                if end.status == Status::Ok {
                    break;
                }
                let now = run.clock.unix_ms();
                let next = u64::try_from(hour + 3_600_000 - now).unwrap();
                tokio::time::sleep(Duration::from_millis(next)).await;
            }
            assert_eq!(ends, [(Status::Ok, w, 3)], "{what}");
        }
    }

    /// Property: a history session whose request cannot go out says so (`SessionEnd::asked`), and collect hears of no
    /// request of it (`Report::Asked`), so it gets no row: the relay is down before the first request, or the socket that
    /// the work found open closes at it and the relay is gone. Source of truth: docs/spec/collect.md#sessions; the frames
    /// in the log of the tap.
    #[tokio::test(start_paused = true)]
    async fn session_that_asks_nothing() {
        for work in [Work::Walk, Work::Sync] {
            for stood in [false, true] {
                let what = format!("{work:?}, a socket that stood: {stood}");
                let mut s = Setup::new().await;
                if stood {
                    work.give(&s);
                    assert_eq!(ended(&mut s.run).await, work.served(), "{what}");
                    assert_eq!(s.run.asked, [SESSION], "{what}");
                    s.run.asked.clear();
                }
                settle(&s.run).await;
                s.close.store(1, Ordering::SeqCst);
                *s.run.address.lock().unwrap() = None;
                let before = s.tap.history().len();
                work.give(&s);
                let end = loop {
                    match s.run.next().await {
                        Report::SessionEnd(e) => break e,
                        Report::SessionOpen(o) => assert!(!o.asked, "{what}"),
                        other => panic!("{what}: {other:?}"),
                    }
                };
                assert_eq!(
                    (end.status, end.asked),
                    (Status::Interrupted, false),
                    "{what}"
                );
                assert_eq!((end.messages, end.bytes), (0, 0), "{what}");
                assert!(s.run.asked.is_empty(), "{what}");
                // The one request into the socket that stood.
                let sent = s.tap.history().len() - before;
                assert_eq!(sent, usize::from(stood), "{what}");
                assert_eq!(s.run.table.history_sockets(), 0, "{what}");
            }
        }
    }

    /// Race: collect stops after the first request of a session went out and before the relay answers. The session says
    /// nothing of the relay, so it gets no row (`SessionEnd::asked`). Source of truth: docs/spec/collect.md#asked; the
    /// request that the relay of the test reads and leaves unanswered.
    #[tokio::test(start_paused = true)]
    async fn stop_before_the_answer_gives_no_row() {
        for class in [Class::Paged, Class::Nip77] {
            let raw = Raw::bind().await;
            let run = spawn_probe(raw.addr);
            let local = (class == Class::Nip77).then(|| LocalSet::from(Vec::new()));
            run.actor.history(window(), class, SESSION, local);
            let mut conn = raw.accept().await;
            assert!(
                matches!(conn.next().await, Some(Message::Text(_))),
                "{class:?}"
            );
            let rest = run.stop(Stop::Clean).await;
            let ends: Vec<_> = rest
                .iter()
                .filter_map(|r| match r {
                    Report::SessionEnd(e) => Some((e.status, e.asked, e.messages)),
                    _ => None,
                })
                .collect();
            assert_eq!(ends, [(Status::Interrupted, false, 0)], "{class:?}");
        }
    }

    /// Property: the history socket is read while the actor has no work: a ping gets its pong, so the relay has no
    /// reason to close, and a frame that answers no request changes nothing; the next request goes out on the same
    /// socket. Hostile: a relay that goes on sending what nobody asked for loses the socket after the bytes of one
    /// message at the limit, in frames of any size. Source of truth: RFC 6455, section 5.5.3;
    /// docs/spec/collect.md#limits ("History sockets"); the frames that the test writes and reads.
    #[tokio::test(start_paused = true)]
    async fn idle_socket_is_read() {
        let flood: [Vec<u8>; 3] = [
            frame(
                true,
                1,
                format!(r#"["NOTICE","{}"]"#, "x".repeat(10_000)).as_bytes(),
            ),
            frame(true, 9, b""),
            frame(true, 2, &[0; 60_000]),
        ];
        for unasked in flood {
            let raw = Raw::bind().await;
            let mut run = spawn_probe(raw.addr);
            let id = vec![EventId([0xee; 32])];
            run.actor.fetch(id.clone(), SESSION);
            let mut conn = raw.accept().await;
            let serve = async |conn: &mut Conn, run: &mut Run| {
                let sub = loop {
                    let Some(Message::Text(text)) = conn.next().await else {
                        panic!("want a request");
                    };
                    if text.starts_with(r#"["REQ""#) {
                        break text.split('"').nth(3).unwrap().to_owned();
                    }
                };
                conn.send(&frame(true, 1, format!(r#"["EOSE","{sub}"]"#).as_bytes()))
                    .await;
                fetched_one(run).await;
            };
            serve(&mut conn, &mut run).await;
            conn.send(&frame(
                true,
                1,
                br#"["NOTICE","rate-limited: not a request"]"#,
            ))
            .await;
            conn.send(&frame(true, 9, b"are you there")).await;
            let pong = loop {
                match conn.next().await.unwrap() {
                    Message::Pong(bytes) => break bytes,
                    Message::Text(close) => assert!(close.starts_with(r#"["CLOSE""#), "{close}"),
                    other => panic!("{other:?}"),
                }
            };
            assert_eq!(pong.as_ref(), b"are you there");
            assert!(
                run.table.paused(&run.url).is_none(),
                "no request was refused"
            );
            run.actor.fetch(id, SESSION);
            serve(&mut conn, &mut run).await;
            assert_eq!(run.table.history_sockets(), 1);

            let started = run.clock.unix_ms();
            let mut sent = 0;
            while conn.write.write_all(&unasked).await.is_ok() {
                sent += unasked.len();
                assert!(sent < 8_000_000, "the socket takes all of it");
                turn().await;
            }
            settle(&run).await;
            assert_eq!(run.table.history_sockets(), 0);
            assert_eq!(run.clock.unix_ms(), started, "not the idle close");
        }
    }
}
