//! Property: the status snapshot of an actor (`Handle::status`) holds the values of the relay status row that only the
//! actor knows (docs/spec/flow.md#status, docs/spec/data.md#postgresql, `relay_status`), and follows what the relay
//! did: the socket state of docs/spec/collect.md#backoff, the outcome and the run of failed connections, the attempts
//! and the next one on the failure ladder, the live time and rate, the token bucket and the read pauses, the history
//! credit, bytes and silences. A reader takes a clone: it holds nothing of the actor, and the last snapshot reads after
//! the actor ended. No field holds relay text. On a paused tokio clock, with no sleep: the clock moves while the actor
//! waits. Sources of truth: the replay relay's push log, request and upgrade counts; the lookups of a logging resolver;
//! the frames on the wire (`common::tap`); the byte pool; the metrics of the actor's table; the ladder table of
//! docs/spec/collect.md#backoff, by hand.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

mod status {
    use std::collections::HashSet;
    use std::sync::Arc;
    use std::time::Duration;

    use bigbrotr_core::path::{Opens, Path, Tried};
    use bigbrotr_core::permit::PoolKind;
    use bigbrotr_core::refusal::Refusal;
    use bigbrotr_core::relay_state::CheckReason;
    use bigbrotr_core::{Class, Method, SessionId, Window};
    use bigbrotr_net::actor::status::{Fault, Outcome, Socket};
    use bigbrotr_net::actor::{OwnFault, Report, Stop};
    use bigbrotr_net::metrics::{NetMetrics, StateLabel};
    use bigbrotr_replay::Hostile;
    use bigbrotr_replay::fixtures::{self, SYNTHETIC_BASE};
    use tokio::time::Instant;

    use crate::common::actor::{
        BASE_MS, Run, config, limits, replay, spawn, spawn_at, spawn_limits, turn,
    };
    use crate::common::tap::{Play, Tap, Up};

    /// Turns of the runtime in which the actor reaches its next wait while the clock is held (`settle`).
    const TURNS: usize = 1_000;
    /// The first UTC midnight after `BASE_MS`: 2023-11-15T00:00:00Z.
    const MIDNIGHT_MS: i64 = 1_700_006_400_000;

    /// The runtime runs the actor to its next wait, and the clock does not move: the test only yields.
    async fn settle() {
        for _ in 0..TURNS {
            turn().await;
        }
    }

    /// The reports up to the first that `last` accepts, the copies among them dropped with their permits.
    async fn until(run: &mut Run, last: impl Fn(&Report) -> bool) -> Vec<Report> {
        let mut seen = Vec::new();
        loop {
            let r = run.next().await;
            let done = last(&r);
            seen.push(r);
            if done {
                return seen;
            }
        }
    }

    /// The `Instant` of the Unix milliseconds `ms` of the paused clock of `run`.
    fn instant_of(run: &Run, ms: i64) -> Instant {
        let now = Instant::now();
        let now_ms = run.clock.unix_ms_at(now);
        if ms >= now_ms {
            now + Duration::from_millis(u64::try_from(ms - now_ms).unwrap())
        } else {
            now - Duration::from_millis(u64::try_from(now_ms - ms).unwrap())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn follows_replay() {
        answers().await;
        no_name().await;
        rate_limited().await;
        silent_history().await;
    }

    /// Property: while the census says that the network takes no new connection, a relay that no dial reaches has no
    /// failure of its own: no attempt, no outcome and no run, and its tries are those of the path, 2 s doubling. Once a
    /// probe passes it is tried at once, and what fails then is its own. Source of truth: the lookups that the resolver
    /// saw at the paused clock; docs/spec/collect.md#broken-path.
    #[tokio::test(start_paused = true)]
    async fn a_broken_path_is_no_failure_of_the_relay() {
        let mut run = spawn(None, None);
        run.table.path(Some((1, Path::Broken)));
        let mut last = run.lookups.recv().await.unwrap();
        for wait in [2, 4, 8, 16, 32, 60, 60] {
            let at = run.lookups.recv().await.unwrap();
            assert_eq!((at - last).as_secs(), wait);
            last = at;
        }
        settle().await;
        let s = run.actor.status();
        assert_eq!(run.actor.own_fault(), Some(OwnFault::Path));
        assert!(!run.actor.is_held(), "what is open goes on");
        assert_eq!(
            (s.last_error, s.socket),
            (Some(Fault::Path), Socket::Backoff)
        );
        assert_eq!((s.outcome, s.failed_run, s.attempts), (None, 0, 0));

        run.table.path(None);
        let over = Instant::now();
        assert!(run.lookups.recv().await.unwrap() - over < Duration::from_secs(1));
        settle().await;
        let s = run.actor.status();
        assert_eq!(run.actor.own_fault(), None);
        assert_eq!((s.failed_run, s.attempts), (1, 1));
        assert_eq!(s.last_error, Some(CheckReason::NoName.into()));
    }

    /// Property: the time in which the network takes no new connection is no time of the run of failures: a relay that failed
    /// once before the probe said so, and once after 2 h of that, waits 4 s, not the hour of a relay that fails for 2 h.
    /// Source of truth: the ladder of docs/spec/collect.md#backoff (2 s, doubling in the first hour), with its spread of
    /// 20%, and #own-fault ("it moves no wait of the relay"); the lookups that the resolver saw.
    #[tokio::test(start_paused = true)]
    async fn the_time_of_a_broken_path_is_not_that_of_the_relay() {
        let mut run = spawn(None, None);
        run.lookups.recv().await.unwrap();
        settle().await;
        assert_eq!(run.actor.status().failed_run, 1);
        run.table.path(Some((1, Path::Broken)));
        let from = Instant::now();
        while from.elapsed() < Duration::from_secs(7_200) {
            run.lookups.recv().await.unwrap();
        }
        run.table.path(None);
        let last = run.lookups.recv().await.unwrap();
        settle().await;
        assert_eq!(run.actor.status().failed_run, 2);
        let wait = run.lookups.recv().await.unwrap() - last;
        assert!(wait <= Duration::from_millis(4_801), "{wait:?}");
    }

    /// A relay that answers: the socket is `connected`, the outcome `answered`, the bucket full before the first
    /// event, and the live time is the time of its last pushed event (the push log of the replay relay).
    async fn answers() {
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);
        assert_eq!(run.open().await.method, Method::Live);
        // Before the first event the bucket is full (docs/spec/collect.md#live): its burst, not 0.
        settle().await;
        let bucket = run.actor.status().bucket;
        assert!(
            (bucket - f64::from(limits().burst)).abs() < 1e-9,
            "{bucket}"
        );
        let now_s = u64::try_from(BASE_MS / 1_000).unwrap();
        for e in fixtures::synthetic_at(3, now_s) {
            net.publish(0, e);
            // The clock is held until the copy is read, so the push time is its arrival time.
            assert!(matches!(run.held().await, Report::Copy { .. }));
        }
        settle().await;
        let last = net.pushed().last().unwrap().at;
        let s = run.actor.status();
        assert_eq!(s.socket, Socket::Connected);
        assert_eq!(s.outcome, Some(Outcome::Answered));
        assert_eq!(s.live_event_at_ms, Some(run.clock.unix_ms_at(last)));
        assert_eq!((s.failed_run, s.attempts, s.next_attempt_ms), (0, 0, None));
        assert_eq!(net.counters(0).upgrades.len(), 1);
        let one = Tried {
            asked: 1,
            passed: 1,
        };
        let done = run.table.opens();
        assert_eq!((done.turns, done.v4, done.fresh), (1, one, one));
        // It goes away: the port refuses each dial after that, and only the first of them is one to a relay whose dial
        // before did not fail.
        net.kill(0).await;
        for _ in 0..3 {
            run.lookups.recv().await.unwrap();
        }
        settle().await;
        let done = run.table.opens();
        assert!(done.v4.asked >= 3, "{done:?}");
        assert_eq!((done.fresh.asked, done.fresh.passed), (2, 2));
    }

    /// A name that does not exist: `backoff`; `attempts` is the lookups that the resolver saw, the run of failures
    /// is 3 after 3, and the next attempt is the third wait of the ladder (8 s ± 20%) after the third lookup.
    async fn no_name() {
        let mut run = spawn(None, None);
        let mut at = Vec::new();
        for _ in 0..3 {
            at.push(run.lookups.recv().await.unwrap());
        }
        settle().await;
        assert!(run.lookups.try_recv().is_err(), "a fourth lookup");
        let s = run.actor.status();
        assert_eq!(s.socket, Socket::Backoff);
        assert_eq!((s.attempts, s.failed_run), (3, 3));
        assert_eq!(run.table.opens(), Opens::default(), "nothing was dialled");
        assert_eq!(s.outcome, Some(Outcome::Failed(CheckReason::NoName)));
        assert_eq!(s.last_error, Some(CheckReason::NoName.into()));
        let third = run.clock.unix_ms_at(at[2]);
        let next = s.next_attempt_ms.unwrap() - third;
        assert!((6_400..=9_600).contains(&next), "{next} ms");
        // The fourth attempt comes at that time, and counts.
        let fourth = run.lookups.recv().await.unwrap();
        assert_eq!(run.clock.unix_ms_at(fourth), s.next_attempt_ms.unwrap());
        settle().await;
        assert_eq!(run.actor.status().attempts, 4);
    }

    /// A relay that answers the live `REQ` with `CLOSED rate-limited:`: `refused` up to the end of the pause of its
    /// host, `connected` after it, when the relay answers again.
    async fn rate_limited() {
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);
        assert_eq!(run.open().await.method, Method::Live);
        net.closed(0, "rate-limited: slow down");
        until(&mut run, |r| matches!(r, Report::Refused { .. })).await;
        settle().await;
        let pause = run.table.paused(&run.url).expect("the host is paused");
        let s = run.actor.status();
        assert_eq!(s.socket, Socket::Refused);
        assert_eq!(s.next_attempt_ms, Some(pause.until_ms));
        assert_eq!(
            s.outcome,
            Some(Outcome::Refused(Refusal::ClosedRateLimited))
        );
        tokio::time::sleep_until(instant_of(&run, pause.until_ms - 1)).await;
        settle().await;
        assert_eq!(run.actor.status().socket, Socket::Refused);
        let open = until(
            &mut run,
            |r| matches!(r, Report::SessionOpen(o) if o.method == Method::Live),
        )
        .await;
        assert!(!open.is_empty());
        assert!(run.clock.unix_ms_at(Instant::now()) >= pause.until_ms);
        settle().await;
        let s = run.actor.status();
        assert_eq!((s.socket, s.next_attempt_ms), (Socket::Connected, None));
    }

    /// A live dial that starts in the refusal pause of its host: `refused`, and the next attempt is the end of the
    /// pause, when the table lets the dial out (`Table::admit`); before, the snapshot kept the time of the ladder wait
    /// that had passed. Source of truth: the pause that the test writes into the table; the replay relay's upgrades.
    #[tokio::test(start_paused = true)]
    async fn dial_in_a_pause() {
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);
        assert_eq!(run.open().await.method, Method::Live);
        net.kill(0).await;
        until(
            &mut run,
            |r| matches!(r, Report::SessionEnd(e) if e.method == Method::Live),
        )
        .await;
        settle().await;
        let s = run.actor.status();
        assert_eq!(s.socket, Socket::Backoff);
        let retry_ms = s.next_attempt_ms.unwrap();
        let pause = run
            .table
            .refused(&run.url, Refusal::Http(429), Some(300), 0);
        assert!(pause.until_ms > retry_ms + 200_000);
        tokio::time::sleep_until(instant_of(&run, retry_ms)).await;
        settle().await;
        let s = run.actor.status();
        assert_eq!(
            (s.socket, s.next_attempt_ms),
            (Socket::Refused, Some(pause.until_ms))
        );
        net.restart(0).await.unwrap();
        until(
            &mut run,
            |r| matches!(r, Report::SessionOpen(o) if o.method == Method::Live),
        )
        .await;
        let upgrades = net.counters(0).upgrades;
        assert_eq!(upgrades.len(), 2);
        assert_eq!(run.clock.unix_ms_at(upgrades[1]), pause.until_ms);
        settle().await;
        let s = run.actor.status();
        assert_eq!((s.socket, s.next_attempt_ms), (Socket::Connected, None));
    }

    /// A live dial that waits for a new connection of the budget: `spent`, with the time at which the next one is back,
    /// and `connected` from then on. Source of truth: docs/spec/collect.md#limits, by hand: the 12 of the relay
    /// are gone, and the first is back 200 s after the retry; the upgrades of the replay relay.
    #[tokio::test(start_paused = true)]
    async fn dial_with_a_spent_budget() {
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);
        assert_eq!(run.open().await.method, Method::Live);
        net.kill(0).await;
        until(
            &mut run,
            |r| matches!(r, Report::SessionEnd(e) if e.method == Method::Live),
        )
        .await;
        settle().await;
        let retry_ms = run.actor.status().next_attempt_ms.unwrap();
        let next_ms = retry_ms + 200_000;
        // The other roles took 11; the one of this actor, which no role wrote, comes on top.
        run.table.told(&run.url, next_ms + 10 * 300_000, 0);
        assert_eq!(run.actor.status().socket, Socket::Backoff);
        net.restart(0).await.unwrap();
        tokio::time::sleep_until(instant_of(&run, retry_ms)).await;
        settle().await;
        let s = run.actor.status();
        assert_eq!(
            (s.socket, s.next_attempt_ms),
            (Socket::Spent, Some(next_ms))
        );
        until(
            &mut run,
            |r| matches!(r, Report::SessionOpen(o) if o.method == Method::Live),
        )
        .await;
        settle().await;
        let upgrades = net.counters(0).upgrades;
        assert_eq!(upgrades.len(), 2);
        assert!(run.clock.unix_ms_at(upgrades[1]) >= next_ms);
        let s = run.actor.status();
        assert_eq!((s.socket, s.next_attempt_ms), (Socket::Connected, None));
    }

    /// A relay that its probe flags `broad filters refused` while its live part waits on the failure ladder: after that
    /// wait the live part makes no attempt until a probe clears the flag, so its state is `probe`, with no time of an
    /// attempt, and not the `backoff` of a wait that is over. Source of truth: docs/spec/collect.md#class; the upgrades
    /// of the replay relay, which answers every broad filter with an empty `EOSE` and serves by id.
    #[tokio::test(start_paused = true)]
    async fn flagged_in_a_wait_of_the_ladder() {
        let old = u64::try_from(BASE_MS / 1_000).unwrap() - 7_200;
        let events = fixtures::synthetic_at(1, old);
        let hostile = vec![Hostile::EmptyAnswer];
        let net = replay(config(events.clone(), 0, hostile)).await;
        let mut run = spawn(Some((&net, 0)), None);
        assert_eq!(run.open().await.method, Method::Live);
        net.kill(0).await;
        until(
            &mut run,
            |r| matches!(r, Report::SessionEnd(e) if e.method == Method::Live),
        )
        .await;
        settle().await;
        // The socket worked before it was lost, so history may dial in this wait (docs/spec/collect.md#history-reach).
        net.restart(0).await.unwrap();
        let got = run.actor.probe(vec![events[0].id]).await.unwrap();
        assert!(got.probe.broad_filters_refused);
        let s = run.actor.status();
        assert_eq!(
            (s.socket, s.outcome),
            (Socket::Backoff, Some(Outcome::Answered))
        );
        let upgrades = net.counters(0).upgrades.len();
        let next_ms = s.next_attempt_ms.unwrap();
        tokio::time::sleep_until(instant_of(&run, next_ms)).await;
        settle().await;
        assert_eq!(net.counters(0).upgrades.len(), upgrades, "a live dial");
        let s = run.actor.status();
        assert_eq!((s.socket, s.next_attempt_ms), (Socket::Probe, None));
    }

    /// The series of `bb_net_sockets{state}` that the actors fill: one per actor with a live part.
    fn sockets(metrics: &NetMetrics) -> Vec<(Socket, i64)> {
        [
            Socket::Probe,
            Socket::Connected,
            Socket::Backoff,
            Socket::Refused,
            Socket::Revisit,
        ]
        .into_iter()
        .map(|state| {
            let label = StateLabel {
                state: state.as_str().to_owned(),
            };
            (state, metrics.sockets.get_or_create(&label).get())
        })
        .filter(|&(_, n)| n != 0)
        .collect()
    }

    /// `bb_net_sockets{state}` counts each actor with a live part once, in the socket state of its snapshot: `probe`
    /// at its start, `connected`, `backoff` when the relay is gone, `refused` in the pause of the host, `connected`
    /// again; a second actor beside it counts too, and each leaves the gauge at its end. Source of truth: the status
    /// snapshot of each actor, read at the same instant; the count of actors.
    #[tokio::test(start_paused = true)]
    async fn sockets_by_state() {
        let net = replay(config(Vec::new(), 2, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);
        assert_eq!(sockets(&run.metrics), [(Socket::Probe, 1)]);
        assert_eq!(run.open().await.method, Method::Live);
        settle().await;
        assert_eq!(sockets(&run.metrics), [(Socket::Connected, 1)]);
        let mut beside = run.beside(net.addr(1), bigbrotr_core::RelayId(8));
        assert_eq!(beside.open().await.method, Method::Live);
        settle().await;
        assert_eq!(sockets(&run.metrics), [(Socket::Connected, 2)]);
        let rest = beside.stop(Stop::Clean).await;
        assert!(!rest.is_empty());
        assert_eq!(sockets(&run.metrics), [(Socket::Connected, 1)]);

        net.kill(0).await;
        until(
            &mut run,
            |r| matches!(r, Report::SessionEnd(e) if e.method == Method::Live),
        )
        .await;
        settle().await;
        assert_eq!(run.actor.status().socket, Socket::Backoff);
        assert_eq!(sockets(&run.metrics), [(Socket::Backoff, 1)]);
        let retry_ms = run.actor.status().next_attempt_ms.unwrap();
        run.table
            .refused(&run.url, Refusal::Http(429), Some(300), 0);
        tokio::time::sleep_until(instant_of(&run, retry_ms)).await;
        settle().await;
        assert_eq!(sockets(&run.metrics), [(Socket::Refused, 1)]);
        net.restart(0).await.unwrap();
        until(
            &mut run,
            |r| matches!(r, Report::SessionOpen(o) if o.method == Method::Live),
        )
        .await;
        settle().await;
        assert_eq!(sockets(&run.metrics), [(Socket::Connected, 1)]);
        let metrics = run.metrics.clone();
        run.stop(Stop::Clean).await;
        assert_eq!(sockets(&metrics), []);
    }

    /// A relay that stays silent on a history request: the walk ends after 30 s, one silence close. The oracle: the
    /// history `REQ`s on the wire that got no frame back.
    async fn silent_history() {
        let net = replay(config(fixtures::synthetic(10), 1, Vec::new())).await;
        let play = Play {
            // The history requests never reach the relay: nothing answers them.
            up: Box::new(|text| {
                if text.starts_with(r#"["REQ","h"#) {
                    Up::Later(Vec::new())
                } else {
                    Up::Pass(text.to_owned())
                }
            }),
            ..Play::pass()
        };
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_at(Some(tap.addr), None);
        assert_eq!(run.open().await.method, Method::Live);
        let w = Window {
            t_from: SYNTHETIC_BASE,
            t_to: SYNTHETIC_BASE + 10,
        };
        run.actor.history(w, Class::Paged, SessionId(101), None);
        let end = until(
            &mut run,
            |r| matches!(r, Report::SessionEnd(e) if e.session == SessionId(101)),
        )
        .await;
        let Some(Report::SessionEnd(end)) = end.last() else {
            unreachable!()
        };
        assert_eq!(end.status, bigbrotr_core::session::Status::Interrupted);
        let history = tap.history();
        let unanswered: HashSet<&str> = history
            .iter()
            .filter(|f| f.out && f.head().0 == "REQ")
            .map(|f| f.head().1)
            .filter(|sub| !history.iter().any(|f| !f.out && f.head().1 == *sub))
            .collect();
        assert_eq!(unanswered.len(), 1);
        assert_eq!(run.actor.status().silence_closes, 1);
    }

    /// `served_today` is the bytes of the frames that the relay sent on the history socket that UTC day (the frames
    /// on the wire), and `credit_bytes` the history permits that the actor holds, read from the pool: while a page
    /// waits for its slot, at a spot check, and 0 after the session. At the UTC day change the bytes start again at
    /// 0, and the next day counts only its own.
    #[tokio::test(start_paused = true)]
    async fn bytes_and_credit() {
        let net = replay(config(fixtures::synthetic(300), 1, Vec::new())).await;
        let tap = Tap::spawn(net.addr(0), None).await;
        let mut run = spawn_at(Some(tap.addr), None);
        assert_eq!(run.open().await.method, Method::Live);
        let served = |tap: &Tap| -> u64 {
            tap.history()
                .iter()
                .filter(|f| !f.out)
                .map(|f| u64::try_from(f.len).unwrap())
                .sum()
        };
        let w = Window {
            t_from: SYNTHETIC_BASE,
            t_to: SYNTHETIC_BASE + 300,
        };

        // 1. The page waits for its slot: the host ceiling of this minute is full.
        while run.table.try_request(&run.url).is_ok() {}
        run.actor.history(w, Class::Paged, SessionId(101), None);
        assert_eq!(run.open().await.session, SessionId(101));
        settle().await;
        let held = run.pool.in_use(PoolKind::History);
        assert!(held > 0, "the page reserves its answer");
        assert_eq!(run.actor.status().credit_bytes, held);

        // 2. The spot check: the copies before it are dropped here, so the pool holds what the actor holds.
        let mut copies = 0;
        let session = loop {
            match run.next().await {
                Report::Copy { .. } => copies += 1,
                Report::Checkpoint { session, .. } => break session,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(copies, 300);
        settle().await;
        let held = run.pool.in_use(PoolKind::History);
        assert!(held > 0, "the rest of the reservation of the page");
        assert_eq!(run.actor.status().credit_bytes, held);

        // 3. After the session.
        run.actor.check(session, Vec::new());
        assert_eq!(run.end().await.session, SessionId(101));
        settle().await;
        let s = run.actor.status();
        assert_eq!((s.credit_bytes, run.pool.in_use(PoolKind::History)), (0, 0));
        let first_day = served(&tap);
        assert!(first_day > 0);
        assert_eq!(s.served_today, first_day);

        // The next UTC day: 0, then the bytes of that day only.
        tokio::time::sleep_until(instant_of(&run, MIDNIGHT_MS)).await;
        let s = run.actor.status();
        assert_eq!(s.served_today, 0);
        assert_eq!(s.day, MIDNIGHT_MS / 86_400_000);
        run.actor.history(w, Class::Paged, SessionId(102), None);
        loop {
            match run.next().await {
                Report::Checkpoint { session, .. } => run.actor.check(session, Vec::new()),
                Report::SessionEnd(e) if e.session == SessionId(102) => break,
                _ => {}
            }
        }
        settle().await;
        assert_eq!(run.actor.status().served_today, served(&tap) - first_day);
    }

    /// Hostile: a relay that pushes live at 1,000 events a second, above a bucket of 100 a second and a burst of 200.
    /// The level of the bucket stays within 0 and 200 at every copy; the read pauses of the snapshot grow by what
    /// `bb_net_read_pause_seconds_total` grows; and a snapshot that the test keeps while the actor reads 1,000 more
    /// copies holds the actor back in nothing: the copies come, and the kept one stays as it was. The live rate of a
    /// span past the burst is the bucket rate.
    #[tokio::test(start_paused = true)]
    async fn flood_above_the_bucket() {
        let flood = Hostile::Flood {
            months: 0,
            per_s: 1_000,
        };
        let net = replay(config(Vec::new(), 0, vec![flood])).await;
        let mut small = limits();
        small.live_per_s = 100;
        small.burst = 200;
        let mut run = spawn_limits(Some(net.addr(0)), None, small);
        let mut copies = 0;
        let mut kept = None;
        while copies < 2_500 {
            if let Report::Copy { .. } = run.next().await {
                copies += 1;
                let s = run.actor.status();
                assert!((0.0..=200.0).contains(&s.bucket), "{}", s.bucket);
                if copies == 100 {
                    let metric = run.metrics.read_pause_seconds.get();
                    kept = Some((s.clone(), s, metric));
                }
            }
        }
        let (kept, copy, metric) = kept.unwrap();
        assert_eq!(kept, copy, "a kept snapshot never changes");
        let now = run.actor.status();
        assert!(now.live_event_at_ms > kept.live_event_at_ms);
        let grew = run.metrics.read_pause_seconds.get() - metric;
        assert!(grew > 1.0, "the bucket held the reads: {grew} s");
        let ours = (now.read_pause - kept.read_pause).as_secs_f64();
        assert!((ours - grew).abs() < 1e-6, "{ours} s against {grew} s");
        // The second span of the rate, from 10 s to 20 s, is past the burst: the bucket rate, never the push rate.
        assert!((99.0..=101.0).contains(&now.live_rate), "{}", now.live_rate);
        // A socket that ended reads no event: its rate is 0.
        run.actor.stop(Stop::Removed);
        assert_eq!(run.actor.join().await.live_rate, 0.0);
    }

    /// Restricted: a relay that ends the live subscription with `CLOSED restricted:` and its own text, after a
    /// `NOTICE` with text: the socket closes, `last_error` is the reason name `restricted`, and no field holds a byte
    /// of either text. After `stop` and `join` the last snapshot reads, with the socket as the actor left it:
    /// `backoff` here, and `connected` for an actor stopped on its open socket.
    #[tokio::test(start_paused = true)]
    async fn stopped_and_no_relay_text() {
        const MARK: &str = "zq-relay-words-9";
        let net = replay(config(Vec::new(), 2, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);
        assert_eq!(run.open().await.method, Method::Live);
        net.notice(0, &format!("slow {MARK}"));
        net.closed(0, &format!("restricted: {MARK}"));
        assert_eq!(
            run.end().await.status,
            bigbrotr_core::session::Status::RefusedAuth
        );
        settle().await;
        let s = run.actor.status();
        assert_eq!(s.socket, Socket::Backoff);
        assert_eq!(s.last_error, Some(CheckReason::Restricted.into()));
        assert!(!format!("{s:?}").contains(MARK), "{s:?}");
        run.actor.stop(Stop::Clean);
        let last = run.actor.join().await;
        assert_eq!(last, s);

        let mut open = spawn(Some((&net, 1)), None);
        assert_eq!(open.open().await.method, Method::Live);
        open.actor.stop(Stop::Removed);
        let last = open.actor.join().await;
        assert_eq!(last.socket, Socket::Connected);
        assert_eq!(last.outcome, Some(Outcome::Answered));
    }

    /// Race: two readers in their own tasks read the snapshot every 100 ms while the relay goes away and comes back,
    /// so the actor ends its live session, waits on the ladder and connects again. Both see the same states in order,
    /// `connected`, `backoff`, `connected`, and the actor reconnects while they read: a read holds nothing of it.
    #[tokio::test(start_paused = true)]
    async fn readers_while_it_reconnects() {
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let Run {
            actor,
            mut reports,
            mut lookups,
            ..
        } = spawn(Some((&net, 0)), None);
        let actor = Arc::new(actor);
        let live_open = |r: Option<Report>| matches!(r, Some(Report::SessionOpen(o)) if o.method == Method::Live);
        assert!(live_open(reports.recv().await));
        let (done, until_done) = tokio::sync::watch::channel(false);
        let reader = |actor: Arc<bigbrotr_net::actor::Handle>,
                      mut done: tokio::sync::watch::Receiver<bool>| {
            tokio::spawn(async move {
                let mut seen: Vec<Socket> = Vec::new();
                while !*done.borrow_and_update() {
                    let s = actor.status().socket;
                    if seen.last() != Some(&s) {
                        seen.push(s);
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                seen
            })
        };
        let readers = [
            reader(Arc::clone(&actor), until_done.clone()),
            reader(Arc::clone(&actor), until_done),
        ];
        lookups.recv().await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        net.kill(0).await;
        // The first attempt after the loss fails on the closed port, the next one finds the relay again.
        lookups.recv().await.unwrap();
        net.restart(0).await.unwrap();
        loop {
            if live_open(reports.recv().await) {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        done.send_replace(true);
        for r in readers {
            assert_eq!(
                r.await.unwrap(),
                [Socket::Connected, Socket::Backoff, Socket::Connected]
            );
        }
        // The connection that answered ends the run of failed ones and the wait of the ladder.
        let s = actor.status();
        assert_eq!(
            (s.socket, s.failed_run, s.next_attempt_ms),
            (Socket::Connected, 0, None)
        );
    }
}
