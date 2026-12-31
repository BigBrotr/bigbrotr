//! Property: history and audit reads stay under one bandwidth budget per process (docs/spec/flow.md#governor,
//! "Bandwidth"): from the start the bytes read for history up to any instant t stay within `bandwidth` × t, a large
//! take is not starved by small ones, a stop leaves no byte taken, live is never held by it, and
//! `bb_net_received_bytes_total{method}` counts every byte read (docs/spec/flow.md#metrics).
//! Source of truth: the byte meter in front of each relay (`common::meter`), a TCP proxy that shares no code with the
//! actor: what it wrote minus what the kernel still queues is what the actor read; the replay server's own request
//! times; and the rate of the budget, by hand.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;
#[path = "../../replay/tests/common/rounds.rs"]
mod rounds;

// The tests sit in `mod bandwidth` so that their names are `bandwidth::<name>`, the names of the issue.
mod bandwidth {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use bigbrotr_core::session::Status;
    use bigbrotr_core::{Class, Event, Method, SessionId, Window};
    use bigbrotr_net::actor::{Fingerprints, Limits, Report, SessionEnd, Stop};
    use bigbrotr_net::bandwidth::Bandwidth;
    use bigbrotr_net::metrics::NetMetrics;
    use bigbrotr_replay::{Class as RelayClass, Hostile, Nip77, Rate, Refusal, fixtures};
    use futures_util::FutureExt;
    use tokio::task::JoinHandle;
    use tokio::time::Instant;

    use crate::common::actor::{Paused, Run, config, limits, replay, spawn_budget, turn};
    use crate::common::meter::Meter;
    use crate::common::tap::{Play, Tap, Up};
    use crate::rounds;

    /// The interval of the checks of the bound.
    const STEP: Duration = Duration::from_millis(250);
    /// A test that waits longer than this on the paused clock has lost its actor.
    const LOST: Duration = Duration::from_secs(3_600);
    const DAY: u64 = 86_400;

    /// `days` days of `per_day` events from `fixtures::SYNTHETIC_BASE` on, and the window that holds them.
    fn days(days: u64, per_day: usize) -> (Vec<Event>, Window) {
        let corpus = (0..days)
            .flat_map(|d| fixtures::synthetic_at(per_day, fixtures::SYNTHETIC_BASE + d * DAY))
            .collect();
        let w = Window {
            t_from: fixtures::SYNTHETIC_BASE,
            t_to: fixtures::SYNTHETIC_BASE + days * DAY,
        };
        (corpus, w)
    }

    /// No copy is known: every copy gets the full check.
    fn unknown() -> Fingerprints {
        Arc::new(|_| None)
    }

    /// A tap that pads each `EVENT` frame of the subscriptions that start with `sub` with spaces after its `[`, up to
    /// `size` bytes: valid NIP-01 JSON, more bytes per copy.
    fn pad(sub: &'static str, size: usize) -> Play {
        pad_head(format!(r#"["EVENT","{sub}"#), size, |_| {})
    }

    /// A tap that pads each frame of the relay that starts with `head` as `pad` does, and calls `first` before it
    /// passes the first of them.
    fn pad_head(head: String, size: usize, first: impl Fn(&str) + Send + Sync + 'static) -> Play {
        let seen = std::sync::atomic::AtomicBool::new(false);
        Play {
            up: Box::new(|text| Up::Pass(text.to_owned())),
            down: Box::new(move |text| {
                if !text.starts_with(&head) {
                    return Some(text.to_owned());
                }
                if !seen.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    first(text);
                }
                if text.len() < size {
                    Some(format!("[{}{}", " ".repeat(size - text.len()), &text[1..]))
                } else {
                    Some(text.to_owned())
                }
            }),
        }
    }

    /// A tap as `pad_head` that, when the relay starts the first frame of `head`, queues `n` takes of the whole budget
    /// `bw`: `n` s of takes, ahead of every read of the socket past the first take of that request. Returns the
    /// instants at which those takes are given.
    fn hold(
        head: String,
        size: usize,
        bw: &Bandwidth,
        n: usize,
    ) -> (Play, Arc<Mutex<Vec<Instant>>>) {
        let given = Arc::new(Mutex::new(Vec::new()));
        let (bw, out) = (bw.clone(), given.clone());
        let play = pad_head(head, size, move |_| {
            for _ in 0..n {
                let (bw, given) = (bw.clone(), given.clone());
                tokio::spawn(async move {
                    let mut take = bw.take(bw.size()).await;
                    given.lock().unwrap().push(Instant::now());
                    take.spend(take.bytes());
                });
            }
        });
        (play, out)
    }

    fn budget(rate: u64) -> Bandwidth {
        Bandwidth::new(rate, Arc::new(Paused::new())).unwrap()
    }

    /// The bytes that `rate` gives in the time since `start`.
    fn given(rate: u64, start: Instant) -> u64 {
        let ms = u64::try_from(start.elapsed().as_millis()).unwrap();
        rate * ms / 1_000
    }

    fn received(metrics: &[NetMetrics], method: Method) -> u64 {
        metrics.iter().map(|m| m.received(method).get()).sum()
    }

    /// Reads the reports of `run` until `n` history sessions ended: each checkpoint gets no ids, so its check passes;
    /// copies are dropped. Returns the history session ends and the live ones.
    async fn drive(mut run: Run, n: usize) -> (Run, Vec<SessionEnd>, Vec<SessionEnd>) {
        let (mut history, mut live) = (Vec::new(), Vec::new());
        while history.len() < n {
            match run.next().await {
                Report::Checkpoint { session, .. } => run.actor.check(session, Vec::new()),
                Report::SessionEnd(e) if e.method == Method::Live => live.push(e),
                Report::SessionEnd(e) => history.push(e),
                _ => {}
            }
        }
        (run, history, live)
    }

    /// Checks the bound every `STEP` until every task ended: what the actors read of `meters` (written minus queued)
    /// and what their counters of `methods` count stay within `rate` × the time since `start`, plus the HTTP answers
    /// of the upgrades, which are read before the socket takes from the budget.
    async fn watch<T>(
        tasks: &[JoinHandle<T>],
        meters: &[&Meter],
        metrics: &[NetMetrics],
        methods: &[Method],
        rate: u64,
        start: Instant,
    ) {
        loop {
            tokio::time::sleep(STEP).await;
            let http: u64 = meters.iter().map(|m| m.http()).sum();
            let allowed = given(rate, start) + http;
            let counted: u64 = methods.iter().map(|m| received(metrics, *m)).sum();
            assert!(
                counted <= allowed,
                "at {:?} counted {counted} B > {allowed} B",
                start.elapsed()
            );
            let read = Meter::read_all(meters);
            assert!(
                read <= allowed,
                "at {:?} the actors read {read} B of the meters, more than {allowed} B",
                start.elapsed(),
            );
            if tasks.iter().all(JoinHandle::is_finished) {
                return;
            }
            assert!(start.elapsed() < LOST, "the history did not end");
        }
    }

    /// 8 replay relays serve 2 months, 4 by `REQ` pages and 4 by NIP-77, to actors under one budget of 100 KB/s: from
    /// the start, the bytes read for history up to each instant stay within 100 KB/s × t, so at 60 s within 6 MB, and
    /// the meters' bytes stay within that plus the receive queues of the history sockets. At the end
    /// `bb_net_received_bytes_total{method}` equals the meters per method. The `EVENT` frames of the pages are padded
    /// to 2,500 B, the size that a page reserves per event, so that more than 6 MB come with few copies to verify.
    /// The first requests leave 1.8 s of the budget unused, which hides a rate too high until it gives more than that:
    /// 60 s show an error of 3 %.
    #[tokio::test(start_paused = true)]
    async fn caps_history() {
        const RATE: u64 = 100_000;
        let (corpus, w) = days(60, 11);
        let mut cfg = config(corpus, 8, Vec::new());
        cfg.classes = (0..8)
            .map(|i| {
                if i < 4 {
                    RelayClass::Paged
                } else {
                    RelayClass::Nip77(Nip77::default())
                }
            })
            .collect();
        let net = replay(cfg).await;
        let start = Instant::now();
        let bw = budget(RATE);
        let (mut meters, mut tasks, mut metrics) = (Vec::new(), Vec::new(), Vec::new());
        let mut taps = Vec::new();
        for i in 0..8 {
            let relay = if i < 4 {
                let tap = Tap::play(net.addr(i), pad("h", 2_500)).await;
                let addr = tap.addr;
                taps.push(tap);
                addr
            } else {
                net.addr(i)
            };
            let meter = Meter::spawn(relay).await;
            let run = spawn_budget(meter.addr, false, limits(), Some(bw.clone()), unknown());
            let class = if i < 4 { Class::Paged } else { Class::Nip77 };
            run.actor.history(w, class, SessionId(1), None);
            metrics.push(run.metrics.clone());
            tasks.push(tokio::spawn(drive(run, 1)));
            meters.push(meter);
        }
        let all: Vec<&Meter> = meters.iter().collect();
        watch(
            &tasks,
            &all,
            &metrics,
            &[Method::Req, Method::Neg],
            RATE,
            start,
        )
        .await;
        assert!(
            start.elapsed() > Duration::from_secs(60),
            "the history took {:?}: the cap did not hold it for 60 s",
            start.elapsed()
        );
        let mut runs = Vec::new();
        for task in tasks {
            let (run, ends, _) = task.await.unwrap();
            assert_eq!(ends[0].status, Status::Ok, "{:?}", ends[0]);
            runs.push(run);
        }
        // Every byte written was read: the counters equal the meters, per method.
        assert_eq!(all.iter().map(|m| m.queued()).sum::<u64>(), 0);
        let req: u64 = meters[..4].iter().map(Meter::sent).sum();
        let neg: u64 = meters[4..].iter().map(Meter::sent).sum();
        assert_eq!(received(&metrics, Method::Req), req);
        assert_eq!(received(&metrics, Method::Neg), neg);
        assert_eq!(received(&metrics, Method::Live), 0);
        for run in runs {
            run.stop(Stop::Clean).await;
        }
    }

    /// Hostile: a relay answers each page with 4 times its permit (each `EVENT` frame padded with spaces to 10,000 B,
    /// so a page of 500 is 5 MB against 1.25 MB reserved). Its reads stop at the budget, which is not silence: its
    /// session ends `ok`. A live actor under the same budget is never held: its live session does not end, and its
    /// socket has no read pause.
    #[tokio::test(start_paused = true)]
    async fn hostile_page_stops_at_the_budget() {
        const RATE: u64 = 1_000_000;
        const FRAME: usize = 10_000;
        let (corpus, w) = days(1, 1_000);
        let net = replay(config(corpus.clone(), 1, Vec::new())).await;
        // The live relay on a server of its own: a relay that pushes live events also pushes them on a history
        // subscription that its `EOSE` left open, which the walk counts out of its filter.
        let mut cfg = config(corpus, 1, Vec::new());
        cfg.rate = Rate::live(20.0);
        let live_net = replay(cfg).await;
        let tap = Tap::play(net.addr(0), pad("h", FRAME)).await;
        let meter = Meter::spawn(tap.addr).await;
        let start = Instant::now();
        let bw = budget(RATE);
        let hostile = spawn_budget(meter.addr, false, limits(), Some(bw.clone()), unknown());
        let live = spawn_budget(
            live_net.addr(0),
            true,
            limits(),
            Some(bw.clone()),
            unknown(),
        );
        let live_metrics = live.metrics.clone();
        let live_ends = Arc::new(Mutex::new(Vec::new()));
        let ends = live_ends.clone();
        let drain = tokio::spawn(async move {
            let mut live = live;
            loop {
                if let Report::SessionEnd(e) = live.next().await {
                    ends.lock().unwrap().push(e);
                }
            }
        });
        hostile.actor.history(w, Class::Paged, SessionId(1), None);
        let metrics = vec![hostile.metrics.clone()];
        let tasks = vec![tokio::spawn(drive(hostile, 1))];
        watch(&tasks, &[&meter], &metrics, &[Method::Req], RATE, start).await;
        let (hostile, ends, _) = tasks.into_iter().next().unwrap().await.unwrap();
        assert_eq!(ends[0].status, Status::Ok, "{:?}", ends[0]);
        assert!(
            meter.sent() > 4 * 1_250_000,
            "no page was 4 times its permit"
        );
        assert!(live_ends.lock().unwrap().is_empty(), "a live session ended");
        assert_eq!(live_metrics.read_pause_seconds.get(), 0.0);
        assert_eq!(live_metrics.live_pause_ends.get(), 0);
        assert!(received(&[live_metrics], Method::Live) > 0);
        drain.abort();
        hostile.stop(Stop::Clean).await;
    }

    /// Hostile, a wait for the budget is not silence (docs/spec/flow.md#governor): the relay of
    /// `hostile_page_stops_at_the_budget` starts its page, and 35 takes of the whole budget, 35 s of it, queue at that
    /// instant, so the socket's next read past the first take of the page waits longer than `silent_s` (30 s). The
    /// session ends `ok` after the last of those takes, never by silence.
    #[tokio::test(start_paused = true)]
    async fn budget_wait_is_not_silence_in_a_page() {
        const RATE: u64 = 1_000_000;
        const HELD: usize = 35;
        let (corpus, w) = days(1, 1_000);
        let net = replay(config(corpus, 1, Vec::new())).await;
        let bw = budget(RATE);
        let (play, given) = hold(r#"["EVENT","h"#.to_owned(), 10_000, &bw, HELD);
        let tap = Tap::play(net.addr(0), play).await;
        let run = spawn_budget(tap.addr, false, limits(), Some(bw.clone()), unknown());
        run.actor.history(w, Class::Paged, SessionId(1), None);
        let (run, ends, _) = tokio::time::timeout(LOST, drive(run, 1)).await.unwrap();
        held_through(&given.lock().unwrap(), HELD, &ends[0]);
        run.stop(Stop::Clean).await;
    }

    /// The same in a NIP-77 reconciliation (`Sync::read`): the relay's first `NEG-MSG` is padded to 300,000 B, above
    /// the first take of its `NEG-OPEN` (the budget, 97 KiB at 100 KB/s), and 35 s of takes queue when it starts.
    #[tokio::test(start_paused = true)]
    async fn budget_wait_is_not_silence_in_a_reconciliation() {
        const RATE: u64 = 100_000;
        const HELD: usize = 35;
        let (corpus, w) = days(1, 100);
        let mut cfg = config(corpus, 1, Vec::new());
        cfg.classes = vec![RelayClass::Nip77(Nip77::default())];
        let net = replay(cfg).await;
        let bw = budget(RATE);
        let (play, given) = hold(r#"["NEG-MSG""#.to_owned(), 300_000, &bw, HELD);
        let tap = Tap::play(net.addr(0), play).await;
        let run = spawn_budget(tap.addr, false, limits(), Some(bw.clone()), unknown());
        run.actor.history(w, Class::Nip77, SessionId(1), None);
        let (run, ends, _) = tokio::time::timeout(LOST, drive(run, 1)).await.unwrap();
        held_through(&given.lock().unwrap(), HELD, &ends[0]);
        run.stop(Stop::Clean).await;
    }

    /// Every held take was given, the last more than `silent_s` after the first one queued and before the end of the
    /// session, and the session ended `ok`.
    fn held_through(given: &[Instant], n: usize, end: &SessionEnd) {
        assert_eq!(end.status, Status::Ok, "{end:?}");
        assert_eq!(
            given.len(),
            n,
            "the session ended before the held takes: {end:?}"
        );
        let (first, last) = (given[0], given[n - 1]);
        assert!(last - first > Duration::from_secs(30), "{:?}", last - first);
    }

    /// A `REQ` page, which reserves 1.25 MB (2 × a budget of 625 KB/s, so its first take is the whole budget), goes
    /// out within 1 s of the last take queued before it, while 50 takers of 10 KB take all the time: the queue is
    /// first in, first out. Its time is the replay server's own request time.
    #[tokio::test(start_paused = true)]
    async fn large_take_not_starved() {
        const RATE: u64 = 625_000;
        let (corpus, w) = days(1, 600);
        let net = replay(config(corpus, 1, Vec::new())).await;
        let bw = budget(RATE);
        let grants = Arc::new(Mutex::new(Vec::new()));
        let takers: Vec<JoinHandle<()>> = (0..50)
            .map(|_| {
                let (bw, grants) = (bw.clone(), grants.clone());
                tokio::spawn(async move {
                    loop {
                        let mut take = bw.take(10_000).await;
                        grants.lock().unwrap().push(Instant::now());
                        take.spend(take.bytes());
                    }
                })
            })
            .collect();
        tokio::time::sleep(Duration::from_secs(5)).await;
        let run = spawn_budget(net.addr(0), false, limits(), Some(bw.clone()), unknown());
        run.actor.history(w, Class::Paged, SessionId(1), None);
        let driven = tokio::spawn(drive(run, 1));
        let asked = Instant::now();
        let sent = loop {
            if let Some(at) = net.counters(0).requests.first() {
                break *at;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            assert!(
                asked.elapsed() < Duration::from_secs(60),
                "the page starved"
            );
        };
        // The takers go on after the page: they were there all the time.
        tokio::time::sleep(Duration::from_secs(1)).await;
        let grants = grants.lock().unwrap().clone();
        let before = grants
            .iter()
            .filter(|g| **g <= sent)
            .max()
            .copied()
            .unwrap();
        assert!(grants.iter().any(|g| *g > sent));
        assert!(
            sent - before <= Duration::from_secs(1),
            "the page went out {:?} after the last take before it",
            sent - before
        );
        for t in takers {
            t.abort();
        }
        driven.abort();
    }

    /// Race: 50 rounds (`rounds::rounds`), each a `stop` at a random instant of a history walk under a budget of 100
    /// KB/s, whose page (500 events, about 175 KB) is more than the budget holds: the stop comes during a wait for a
    /// first take or a read past it. Each `join` returns; then, 1 s later on the clock, one take of the whole budget
    /// is given at once: no byte stays taken and no wait stays in the queue.
    #[tokio::test(start_paused = true)]
    async fn stop_leaves_nothing_taken() {
        let (corpus, w) = days(1, 2_000);
        let net = replay(config(corpus, 1, Vec::new())).await;
        let bw = budget(100_000);
        let mut seed = rounds::seed();
        for round in 0..rounds::rounds(50) {
            let mut run = spawn_budget(net.addr(0), false, limits(), Some(bw.clone()), unknown());
            run.actor.history(w, Class::Paged, SessionId(1), None);
            // A draw in [0, 3 s), in steps of 1 ms.
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let at = Duration::from_millis((seed >> 33) % 3_000);
            let until = tokio::time::sleep(at);
            tokio::pin!(until);
            loop {
                tokio::select! {
                    () = &mut until => break,
                    r = run.reports.recv() => {
                        if let Some(Report::Checkpoint { session, .. }) = r {
                            run.actor.check(session, Vec::new());
                        }
                    }
                }
            }
            tokio::time::timeout(LOST, run.stop(Stop::Clean))
                .await
                .unwrap_or_else(|_| panic!("round {round}: join did not return"));
            tokio::time::sleep(Duration::from_secs(1)).await;
            let whole = bw.take(bw.size()).now_or_never();
            assert!(
                whole.is_some(),
                "round {round}: bytes stayed taken after a stop at {at:?}"
            );
        }
    }

    /// Restricted: with `bandwidth = "0"` there is no budget: the request goes out at the instant it is asked, and
    /// the counter still counts every byte the meter wrote.
    #[tokio::test(start_paused = true)]
    async fn no_budget_waits_for_nothing() {
        assert!(Bandwidth::new(0, Arc::new(Paused::new())).is_none());
        let (corpus, w) = days(1, 600);
        let net = replay(config(corpus, 1, Vec::new())).await;
        let meter = Meter::spawn(net.addr(0)).await;
        let run = spawn_budget(meter.addr, false, limits(), None, unknown());
        let asked = Instant::now();
        run.actor.history(w, Class::Paged, SessionId(1), None);
        let metrics = run.metrics.clone();
        let (run, ends, _) = tokio::time::timeout(LOST, drive(run, 1)).await.unwrap();
        assert_eq!(ends[0].status, Status::Ok);
        assert_eq!(net.counters(0).requests.first().copied(), Some(asked));
        assert_eq!(meter.queued(), 0);
        assert_eq!(received(&[metrics], Method::Req), meter.sent());
        run.stop(Stop::Clean).await;
    }

    /// Restricted: a live socket that receives 100 MB (each live `EVENT` frame padded to 100,000 B) while the history
    /// request of the same actor waits for the budget behind 1,000 s of takes is read throughout: its live session
    /// does not end, its socket has no read pause, and no history request reaches the relay.
    #[tokio::test(start_paused = true)]
    async fn live_is_read_while_history_waits() {
        const FRAME: usize = 100_000;
        const LIVE: u64 = 100_000_000;
        let (corpus, w) = days(1, 600);
        let mut cfg = config(corpus, 1, Vec::new());
        cfg.rate = Rate::live(200.0);
        let net = replay(cfg).await;
        let tap = Tap::play(net.addr(0), pad("live", FRAME)).await;
        let bw = budget(1_024);
        // 1,000 takes of 1 KiB at 1 KiB/s, queued before the history request.
        let blockers: Vec<JoinHandle<()>> = (0..1_000)
            .map(|_| {
                let bw = bw.clone();
                tokio::spawn(async move {
                    let mut take = bw.take(1_024).await;
                    take.spend(take.bytes());
                })
            })
            .collect();
        for _ in 0..10 {
            turn().await;
        }
        let mut limits: Limits = limits();
        limits.live_per_s = 1_000;
        let mut run = spawn_budget(tap.addr, true, limits, Some(bw.clone()), unknown());
        run.actor.history(w, Class::Paged, SessionId(1), None);
        let start = Instant::now();
        while received(&[run.metrics.clone()], Method::Live) < LIVE {
            if let Report::SessionEnd(e) = run.next().await {
                panic!("a session ended: {e:?}");
            }
            assert!(
                start.elapsed() < Duration::from_secs(900),
                "live was not read"
            );
        }
        assert_eq!(run.metrics.read_pause_seconds.get(), 0.0);
        let history: Vec<_> = net
            .counters(0)
            .reqs
            .into_iter()
            .filter(|r| r.sub != "live")
            .collect();
        assert!(
            history.is_empty(),
            "a history request went out: {history:?}"
        );
        for b in blockers {
            b.abort();
        }
        run.stop(Stop::Clean).await;
    }

    /// Restricted: a relay that refuses every request with `CLOSED rate-limited:`. The refused page gives back what it
    /// did not read of its first take, the whole budget: all but the KiB of the `CLOSED` frame is back at the end of
    /// the session.
    #[tokio::test(start_paused = true)]
    async fn refused_page_gives_back_its_take() {
        let (corpus, w) = days(1, 600);
        let net = replay(config(
            corpus,
            0,
            vec![Hostile::Refuse(Refusal::RateLimited { per_minute: 0 })],
        ))
        .await;
        let bw = budget(100_000);
        tokio::time::sleep(Duration::from_secs(1)).await;
        let mut run = spawn_budget(net.addr(0), false, limits(), Some(bw.clone()), unknown());
        run.actor.history(w, Class::Paged, SessionId(1), None);
        let (_, end) = run.until_end().await;
        assert_eq!(end.status, Status::Refused);
        let requests = net.counters(0).requests;
        assert_eq!(requests.len(), 1);
        // Less than 1 s since the page took the whole budget: a refill alone cannot have made it whole.
        assert!(requests[0].elapsed() < Duration::from_millis(900));
        // What the page read of its take, the `CLOSED` frame, is less than 1 KiB; the rest is back at once.
        let rest = bw.take(bw.size() - 1_024).now_or_never();
        assert!(rest.is_some(), "the refused page kept its take");
        run.stop(Stop::Clean).await;
    }

    /// Restricted: a history socket that stands without work is read (docs/spec/collect.md#limits, "History sockets") and
    /// holds no byte of the budget meanwhile: 2 s after the end of its session one take of the whole budget is given at
    /// once, and the socket is still open.
    #[tokio::test(start_paused = true)]
    async fn idle_socket_takes_nothing() {
        let (corpus, w) = days(1, 10);
        let net = replay(config(corpus, 1, Vec::new())).await;
        let bw = budget(100_000);
        let run = spawn_budget(net.addr(0), false, limits(), Some(bw.clone()), unknown());
        run.actor.history(w, Class::Paged, SessionId(1), None);
        let (run, ends, _) = tokio::time::timeout(LOST, drive(run, 1)).await.unwrap();
        assert_eq!(ends[0].status, Status::Ok);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(bw.take(bw.size()).now_or_never().is_some());
        assert_eq!(run.table.history_sockets(), 1);
        run.stop(Stop::Clean).await;
    }

    /// Hostile: a relay that answers each `REQ` first with one message above the message limit, here 64 KiB. Its bytes
    /// are read under the budget like any other: the reads stay within 4 KB/s at each instant, also while the socket
    /// reads past the message, and the row names the gap `message_limit`.
    #[tokio::test(start_paused = true)]
    async fn huge_message_reads_under_the_budget() {
        // Less than one read of the socket (8 KiB) a second: an ungated read would pass the bound at once.
        const RATE: u64 = 4_000;
        const HUGE: usize = 100_000;
        let (corpus, w) = days(1, 100);
        let net = replay(config(corpus, 0, vec![Hostile::Huge { bytes: HUGE }])).await;
        let meter = Meter::spawn(net.addr(0)).await;
        let start = Instant::now();
        let bw = budget(RATE);
        let limits = Limits {
            message_max: 64 << 10,
            ..limits()
        };
        let run = spawn_budget(meter.addr, false, limits, Some(bw), unknown());
        run.actor.history(w, Class::Paged, SessionId(1), None);
        let metrics = vec![run.metrics.clone()];
        let tasks = vec![tokio::spawn(drive(run, 1))];
        watch(&tasks, &[&meter], &metrics, &[Method::Req], RATE, start).await;
        let (run, ends, _) = tasks.into_iter().next().unwrap().await.unwrap();
        assert!(
            ends[0].filter.contains(r#""gap":"message_limit""#),
            "{:?}",
            ends[0]
        );
        assert!(
            meter.sent() > u64::try_from(HUGE).unwrap(),
            "the relay did not send the message"
        );
        run.stop(Stop::Clean).await;
    }

    /// On a live socket the bytes of each frame count for the method of its subscription: the recovery `REQ` of the
    /// gap is `req`, the live subscription `live`. The tap's log of the text frames is the oracle: each method counts
    /// at least the text of its frames, less one read of the socket (8 KiB) that can hold the start of the next
    /// frame, and the two together are every byte the meter wrote.
    #[tokio::test(start_paused = true)]
    async fn live_socket_counts_by_subscription() {
        let corpus = fixtures::synthetic(200);
        let net = replay(config(corpus, 1, Vec::new())).await;
        let tap = Tap::spawn(net.addr(0), None).await;
        let meter = Meter::spawn(tap.addr).await;
        let gap_from = crate::common::actor::BASE_MS - 3_600_000;
        let mut run = crate::common::actor::spawn_at(Some(meter.addr), Some(gap_from));
        let end = loop {
            match run.next().await {
                Report::SessionEnd(e) if e.method == Method::Req => break e,
                Report::SessionEnd(e) => panic!("{e:?}"),
                _ => {}
            }
        };
        assert!(end.found > 0, "{end:?}");
        let sent = meter.sent();
        assert_eq!(meter.queued(), 0);
        let metrics = run.metrics.clone();
        run.stop(Stop::Clean).await;
        let (live, req) = (
            metrics.received(Method::Live).get(),
            metrics.received(Method::Req).get(),
        );
        let text = |gap: bool| -> u64 {
            tap.log()
                .iter()
                .filter(|f| !f.out && f.head().1.starts_with("gap") == gap)
                .map(|f| u64::try_from(f.len).unwrap())
                .sum()
        };
        assert!(req + 8_192 >= text(true), "req {req} < {}", text(true));
        assert!(live + 8_192 >= text(false), "live {live} < {}", text(false));
        assert!(
            live + req >= sent && live + req <= meter.sent(),
            "{live} + {req} vs {sent}"
        );
        assert_eq!(metrics.received(Method::Neg).get(), 0);
    }
}
