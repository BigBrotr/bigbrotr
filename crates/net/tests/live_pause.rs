//! Property: a live socket is read only while its token bucket and a live permit allow it and collect does not hold
//! it, and no live session covers a time in which the actor did not read (docs/spec/collect.md#live): more than 10 s
//! unread in 60 s ends the session at the instant reading first stopped, the next starts after 60 s of reading with
//! the recovery of the gap, the third pass of the limit within the hour closes the subscription for an hour, and a
//! session open 24 h ends `ok` and gives way to a new subscription on the same socket.
//! Source of truth: the replay server's counts of requests, closes and skipped events, with the time of each request;
//! the times at which the test itself stalls, holds and frees the reads on the paused clock; the generated corpus;
//! the kernel's queue of the actor's socket in `/proc/net/tcp`; and the rule of the token bucket, written here as
//! arithmetic on its start values, or on a tenth of them (`tenth_bucket`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

// The tests sit in `mod live` so that their names are `live::<name>`, as the spec cites them.
mod live {
    use std::collections::BTreeSet;
    use std::net::SocketAddr;
    use std::time::Duration;

    use bigbrotr_core::permit::PoolKind;
    use bigbrotr_core::refusal::Refusal;
    use bigbrotr_core::session::Status;
    use bigbrotr_core::{Class, EventId, Method, SessionId, Window};
    use bigbrotr_net::actor::{Limits, LiveSub, Report, SessionEnd, SessionOpen, Stop};
    use bigbrotr_net::addr::Clock;
    use bigbrotr_net::live::Bucket;
    use bigbrotr_replay::{Filter, Hostile, Rate, fixtures};
    use tokio::time::Instant;

    use crate::common::actor::{BASE_MS, Run, config, limits, replay, spawn_limits, turn, unix_s};

    const SECOND: Duration = Duration::from_secs(1);
    /// `SO_RCVBUF` of a relay socket; the kernel doubles it for its own records (docs/spec/flow.md#path, step 1).
    const RECEIVE_BUFFER: usize = 128 * 1024;

    /// What a test keeps of a report: a copy without its permit, which goes back to the pool at once.
    #[derive(Debug)]
    enum Seen {
        Copy {
            id: EventId,
            method: Method,
            session: SessionId,
            recv_ms: i64,
        },
        Open(SessionOpen),
        End(Box<SessionEnd>),
        Other,
    }

    fn seen(r: Report) -> Seen {
        match r {
            Report::Copy { copy, .. } => Seen::Copy {
                id: copy.event().id,
                method: copy.method(),
                session: copy.session(),
                recv_ms: copy.recv_ms(),
            },
            Report::SessionOpen(o) => Seen::Open(o),
            Report::SessionEnd(e) => Seen::End(Box::new(e)),
            _ => Seen::Other,
        }
    }

    /// The reports until `until` on the paused clock.
    async fn drain(run: &mut Run, until: Instant, into: &mut Vec<Seen>) {
        while let Ok(Some(r)) = tokio::time::timeout_at(until, run.reports.recv()).await {
            into.push(seen(r));
        }
    }

    /// The reports up to the first that `last` takes, that one included.
    async fn drain_to(run: &mut Run, into: &mut Vec<Seen>, last: impl Fn(&Seen) -> bool) {
        loop {
            let s = seen(run.next().await);
            let done = last(&s);
            into.push(s);
            if done {
                return;
            }
        }
    }

    fn ends(seen: &[Seen], method: Method) -> Vec<&SessionEnd> {
        seen.iter()
            .filter_map(|s| match s {
                Seen::End(e) if e.method == method => Some(&**e),
                _ => None,
            })
            .collect()
    }

    fn opens(seen: &[Seen], method: Method) -> Vec<&SessionOpen> {
        seen.iter()
            .filter_map(|s| match s {
                Seen::Open(o) if o.method == method => Some(o),
                _ => None,
            })
            .collect()
    }

    /// The live rows of `seen`: those of the sessions that started, and those of the sessions that ended while they
    /// waited for their start. Each of the latter covers nothing and counts the copies that carry its id
    /// (docs/spec/collect.md#live, rule 2).
    fn live_rows(seen: &[Seen]) -> (Vec<&SessionEnd>, Vec<&SessionEnd>) {
        let (started, waited): (Vec<_>, Vec<_>) = ends(seen, Method::Live)
            .into_iter()
            .partition(|e| e.filter.contains(r#""start":"#));
        for e in &waited {
            assert_eq!(e.started_ms, e.ended_ms);
            let copies = copies_of(seen, e.session).len();
            assert!(copies > 0);
            assert_eq!(e.found, u64::try_from(copies).unwrap());
        }
        (started, waited)
    }

    /// The copies of `session`: their ids, and the receive time of each.
    fn copies_of(seen: &[Seen], of: SessionId) -> Vec<(EventId, Method, i64)> {
        seen.iter()
            .filter_map(|s| match s {
                Seen::Copy {
                    id,
                    method,
                    session,
                    recv_ms,
                } if *session == of => Some((*id, *method, *recv_ms)),
                _ => None,
            })
            .collect()
    }

    fn ms(d: Duration) -> i64 {
        i64::try_from(d.as_millis()).unwrap()
    }

    /// The two queues of the actor's sockets to `relay`, from `/proc/net/tcp`: the bytes that the actor received and did
    /// not read, and those that the relay sent and the kernel of the actor did not acknowledge. `None` when the actor
    /// has no socket there.
    fn queues(relay: SocketAddr) -> Option<(usize, usize)> {
        let SocketAddr::V4(v4) = relay else {
            panic!("an IPv4 relay")
        };
        let relay = format!(
            "{:08X}:{:04X}",
            u32::from_ne_bytes(v4.ip().octets()),
            v4.port()
        );
        let table = std::fs::read_to_string("/proc/net/tcp").unwrap();
        let rows: Vec<Vec<&str>> = table
            .lines()
            .map(|l| l.split_whitespace().collect())
            .collect();
        let size = |hex: &str| usize::from_str_radix(hex, 16).unwrap();
        let unread: Vec<usize> = rows
            .iter()
            .filter(|f| f.get(2) == Some(&relay.as_str()))
            .map(|f| size(f[4].split_once(':').unwrap().1))
            .collect();
        // The listener has the address of the relay too; its queues hold connections, and it sends nothing.
        let unsent = rows
            .iter()
            .filter(|f| f.get(1) == Some(&relay.as_str()))
            .map(|f| size(f[4].split_once(':').unwrap().0))
            .sum();
        (!unread.is_empty()).then(|| (unread.iter().sum(), unsent))
    }

    /// The bytes received and not read on the actor's sockets to `relay`; `None` when it has no socket there.
    fn actor_rx(relay: SocketAddr) -> Option<usize> {
        queues(relay).map(|(unread, _)| unread)
    }

    /// Gives the runtime turns with the clock held until `done`. The limit for a hang is on the clock of the system:
    /// the held clock ends no wait.
    async fn turns_until(what: &str, done: impl Fn() -> bool) {
        let hang = std::time::Instant::now() + Duration::from_secs(180);
        while !done() {
            assert!(std::time::Instant::now() < hang, "not reached: {what}");
            turn().await;
        }
    }

    /// A tenth of the start values of the bucket, for a relay at a tenth of the rate that meets those: every time of
    /// the pause rules stays (`limits_start_values` holds the start values, `bucket_and_renewal` runs a relay on them).
    fn tenth_bucket() -> Limits {
        Limits {
            live_per_s: 50,
            burst: 500,
            ..limits()
        }
    }

    /// A bucket that never brakes: in these tests the permit or the hold alone stops the reads.
    fn no_bucket() -> Limits {
        Limits {
            live_per_s: 1_000_000,
            burst: 1_000_000,
            ..limits()
        }
    }

    /// A relay that keeps 2,048 unread events per connection and drops the rest; the chain stalls
    /// 60 s, so no live permit is free. Reading stops at once: the kernel queue of the actor's socket stays within its
    /// receive buffer and the relay drops what it cannot queue. The live session ends at the stall start; the copies
    /// read after the stall are `live` copies that no session covers; 60 s after the stall the next session starts and
    /// the recovery asks the gap from the stall start − 120 s, and every event of the relay in that window, so every
    /// one it dropped, arrives as `req`.
    #[tokio::test(start_paused = true)]
    async fn pause_ends_session() {
        // `created_at` in [SYNTHETIC_BASE, + 150 s): inside the recovery window of a stall a few seconds after
        // `BASE_MS` (`SYNTHETIC_BASE` + 60 s), which asks from 120 s before the stall.
        let corpus = fixtures::synthetic(150);
        let mut cfg = config(
            corpus.clone(),
            0,
            vec![Hostile::DropWhenUnread { buffer: 2_048 }],
        );
        cfg.rate = Rate::live(500.0);
        let net = replay(cfg).await;
        let mut run = spawn_limits(Some(net.addr(0)), None, no_bucket());
        let live = run.open().await;
        assert_eq!(live.method, Method::Live);
        let mut seen = Vec::new();
        drain(&mut run, Instant::now() + 5 * SECOND, &mut seen).await;

        let free = run.pool.size(PoolKind::Live) - run.pool.in_use(PoolKind::Live);
        let stall = run.pool.try_take(PoolKind::Live, free).unwrap();
        let stall_ms = run.clock.unix_ms();
        drain(&mut run, Instant::now() + 60 * SECOND, &mut seen).await;
        let rx = actor_rx(net.addr(0)).expect("the live socket stays");
        assert!(
            rx > 0 && rx <= 2 * RECEIVE_BUFFER,
            "the actor's socket holds {rx} unread bytes"
        );
        assert!(net.counters(0).skipped > 0, "the relay dropped nothing");
        let release_ms = run.clock.unix_ms();
        drop(stall);
        // Every event that the relay sent is read with the clock held. The full receive buffer can drop a segment, which
        // the kernel sends again by a timer of the wall clock, up to seconds later: a paused clock that runs on would
        // pass the restart and the recovery in that time.
        let c = net.counters(0);
        let pushed = net.pushed().iter().filter(|p| p.at > c.requests[0]).count();
        let sent = pushed - usize::try_from(c.skipped).unwrap();
        let mut read = seen
            .iter()
            .filter(|s| matches!(s, Seen::Copy { .. }))
            .count();
        // A limit for a hang, on the clock of the system: the held clock ends no wait.
        let hang = std::time::Instant::now() + Duration::from_secs(180);
        while read < sent {
            assert!(
                std::time::Instant::now() < hang,
                "{read} of {sent} events read after the release"
            );
            turn().await;
            while let Ok(r) = run.reports.try_recv() {
                seen.push(self::seen(r));
                read += usize::from(matches!(seen.last(), Some(Seen::Copy { .. })));
            }
        }
        drain_to(
            &mut run,
            &mut seen,
            |s| matches!(s, Seen::End(e) if e.method == Method::Req),
        )
        .await;

        let ended = ends(&seen, Method::Live);
        let [ended] = ended.as_slice() else {
            panic!("want one live end: {ended:?}");
        };
        assert_eq!(
            (ended.session, ended.status),
            (live.session, Status::Interrupted)
        );
        // The first frame after the stall found no permit: frames come every 2 ms.
        assert!(
            (stall_ms..=stall_ms + 2).contains(&ended.ended_ms),
            "ended {} ms after the stall",
            ended.ended_ms - stall_ms
        );
        let next = opens(&seen, Method::Live);
        let [next] = next.as_slice() else {
            panic!("want one restart: {next:?}");
        };
        assert_eq!(next.filter, r#"{"limit":0,"start":"resume"}"#);
        assert!(
            (release_ms + 60_000..=release_ms + 61_000).contains(&next.started_ms),
            "restart {} ms after the release",
            next.started_ms - release_ms
        );
        // The copies read between the end and the restart are `live` copies with the id of the next session.
        let between = copies_of(&seen, next.session);
        assert!(
            between
                .iter()
                .any(|&(_, m, t)| m == Method::Live && t > ended.ended_ms && t < next.started_ms)
        );

        let c = net.counters(0);
        let subs: Vec<&str> = c.reqs.iter().map(|r| r.sub.as_str()).collect();
        assert_eq!(subs, ["live", "gap"]);
        let since = unix_s(ended.ended_ms) - 120;
        let until = unix_s(next.started_ms) + 900;
        let want = Filter {
            since: Some(since),
            until: Some(until),
            limit: Some(500),
            ..Filter::default()
        };
        assert_eq!(c.reqs[1].filters, [want]);
        let gap = opens(&seen, Method::Req);
        let [gap] = gap.as_slice() else {
            panic!("want one recovery: {gap:?}");
        };
        let got: BTreeSet<EventId> = copies_of(&seen, gap.session)
            .into_iter()
            .map(|(id, m, _)| {
                assert_eq!(m, Method::Req);
                id
            })
            .collect();
        let held: BTreeSet<EventId> = corpus
            .iter()
            .filter(|e| (since..=until).contains(&e.created_at))
            .map(|e| e.id)
            .collect();
        assert_eq!(held.len(), corpus.len());
        assert_eq!(got, held);
    }

    /// A relay at 60 events a second for an hour, above the bucket of 50: the bucket keeps the reads stopped more
    /// than 10 s in 60 s once its burst is spent, so the pause limit passes every 10 s; it ends the one live session,
    /// and the third pass sends `CLOSE`. The socket stays; an hour later the relay gets one new live subscription and
    /// one recovery for the whole span, from the end of that session − 120 s.
    #[tokio::test(start_paused = true)]
    async fn no_thrash_above_bucket() {
        let corpus = fixtures::synthetic(100);
        let mut cfg = config(corpus, 1, Vec::new());
        cfg.rate = Rate::live(60.0);
        let net = replay(cfg).await;
        let mut run = spawn_limits(Some(net.addr(0)), None, tenth_bucket());
        let live = run.open().await;
        let mut seen = Vec::new();
        // Up to the `EOSE` of the recovery: the relay has read both requests then.
        drain_to(
            &mut run,
            &mut seen,
            |s| matches!(s, Seen::End(e) if e.method == Method::Req),
        )
        .await;

        let (ended, waited) = live_rows(&seen);
        assert_eq!(waited.len(), 1, "the session that the `CLOSE` ended");
        assert!(
            (1..=3).contains(&ended.len()),
            "{} live sessions ended",
            ended.len()
        );
        let first = ended[0];
        assert_eq!(
            (first.session, first.status),
            (live.session, Status::Interrupted)
        );
        // The burst of 500 lasts 50 s at 10 events a second above the bucket; then 10 s unread pass the limit.
        let burst_end = live.started_ms + 50_000;
        assert!(
            (burst_end - 500..=burst_end + 500).contains(&first.ended_ms),
            "the session ended {} ms after its start",
            first.ended_ms - live.started_ms
        );
        let last_live = seen
            .iter()
            .filter_map(|s| match s {
                Seen::Copy {
                    method: Method::Live,
                    recv_ms,
                    ..
                } => Some(*recv_ms),
                _ => None,
            })
            .max()
            .unwrap();
        let c = net.counters(0);
        assert_eq!(c.closes, 1);
        assert_eq!(c.upgrades.len(), 1);
        let subs: Vec<&str> = c.reqs.iter().map(|r| r.sub.as_str()).collect();
        assert_eq!(subs, ["live", "live-1", "gap"]);
        // No live subscription for an hour after the last live copy: the third pass, 30 s after the end.
        let asked_ms = run.clock.unix_ms_at(c.requests[1]);
        assert!(asked_ms - last_live >= 3_600_000);
        assert!(asked_ms - first.ended_ms <= 3_600_000 + 31_000);
        let want = Filter {
            since: Some(unix_s(first.ended_ms) - 120),
            until: Some(unix_s(asked_ms) + 900),
            limit: Some(500),
            ..Filter::default()
        };
        assert_eq!(c.reqs[2].filters, [want]);
        assert_eq!(
            run.metrics.live_pause_ends.get(),
            u64::try_from(ended.len()).unwrap()
        );
    }

    /// The bucket on a table: a burst of 5,000 passes, then 500 a second; the credit never passes the burst. Then on a
    /// relay at 1,000 events a second: the actor reads all for 10 s (5,000 of burst, 500 a second), then 500 a second.
    /// Then a session open 24 h ends `ok` at that instant, and the next one starts on the same socket with its
    /// recovery from that instant − 120 s.
    #[tokio::test(start_paused = true)]
    async fn bucket_and_renewal() {
        let ms = Duration::from_millis;
        let cases: [Case; 3] = [
            (
                500,
                5_000,
                &[
                    (0, 5_000),
                    (1, 0),
                    (2, 1),
                    (1_000, 499),
                    (2_000, 500),
                    (100_000, 5_000),
                ],
            ),
            (100, 1, &[(0, 1), (9, 0), (10, 1), (35, 1)]),
            // A rate of 0 counts as 1 a second, a burst of 0 as one event.
            (0, 0, &[(0, 1), (999, 0), (1_000, 1), (5_000, 1)]),
        ];
        for (rate, burst, steps) in cases {
            let mut b = Bucket::new(rate, burst, Duration::ZERO);
            for &(at, want) in steps {
                let mut passed = 0;
                while b.wait(ms(at)).is_none() {
                    b.take(ms(at));
                    passed += 1;
                }
                assert_eq!(passed, want, "rate {rate}, burst {burst}, at {at} ms");
                // The wait names the instant at which one more passes, and not one millisecond before.
                let next = b.wait(ms(at)).unwrap();
                assert!(next > ms(at));
                assert!(b.clone().wait(next).is_none());
                assert!(b.clone().wait(next - ms(1)).is_some());
            }
        }

        let mut cfg = config(fixtures::synthetic(100), 1, Vec::new());
        cfg.rate = Rate::live(1_000.0);
        let net = replay(cfg).await;
        let spawned_ms = BASE_MS;
        let mut run = spawn_limits(Some(net.addr(0)), None, limits());
        let mut seen = Vec::new();
        drain(&mut run, Instant::now() + 20 * SECOND + ms(500), &mut seen).await;
        let read_by = |t: i64| {
            seen.iter()
                .filter(|s| matches!(s, Seen::Copy { method: Method::Live, recv_ms, .. } if *recv_ms <= spawned_ms + t))
                .count()
        };
        // The relay pushes one event a millisecond; the bucket holds them all for 10 s.
        let (at_10, at_20) = (read_by(10_000), read_by(20_000));
        assert!((9_990..=10_001).contains(&at_10), "{at_10} by 10 s");
        assert!(
            (4_990..=5_001).contains(&(at_20 - at_10)),
            "{} from 10 s to 20 s",
            at_20 - at_10
        );
        run.stop(Stop::Clean).await;
        // Its pushes end with it.
        drop(net);

        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let mut run = spawn_limits(Some(net.addr(0)), None, limits());
        let first = run.open().await;
        let end = run.end().await;
        assert_eq!(
            (end.session, end.status, end.ended_ms),
            (first.session, Status::Ok, first.started_ms + 24 * 3_600_000)
        );
        let mut seen = Vec::new();
        drain_to(
            &mut run,
            &mut seen,
            |s| matches!(s, Seen::End(e) if e.method == Method::Req),
        )
        .await;
        let next = opens(&seen, Method::Live);
        let [next] = next.as_slice() else {
            panic!("want the next live session: {next:?}");
        };
        assert!(next.started_ms >= end.ended_ms);
        assert_eq!(next.filter, r#"{"limit":0,"start":"eose"}"#);
        let c = net.counters(0);
        assert_eq!(c.upgrades.len(), 1, "the same socket");
        assert_eq!(c.closes, 1);
        let subs: Vec<&str> = c.reqs.iter().map(|r| r.sub.as_str()).collect();
        assert_eq!(subs, ["live", "live-1", "gap"]);
        assert_eq!(c.reqs[2].filters[0].since, Some(unix_s(end.ended_ms) - 120));
    }

    /// The plan note of #588: a live session is cut at t0 and the recovery gets no `EOSE`; the pause limit then ends
    /// the next live session at t2; the recovery after the 60 s restart asks from t0 − 120 s, not t2 − 120 s.
    #[tokio::test(start_paused = true)]
    async fn restart_asks_the_oldest_gap() {
        let mut cfg = config(fixtures::synthetic(20), 0, vec![Hostile::NoEose]);
        cfg.rate = Rate::live(1.0);
        let net = replay(cfg).await;
        let mut run = spawn_limits(Some(net.addr(0)), None, no_bucket());
        let mut seen = Vec::new();
        // Events before 30 s are a `req` session of their own; the live session starts at the first one after.
        drain_to(
            &mut run,
            &mut seen,
            |s| matches!(s, Seen::Open(o) if o.method == Method::Live),
        )
        .await;
        let first = opens(&seen, Method::Live)[0].session;
        net.kill(0).await;
        drain_to(
            &mut run,
            &mut seen,
            |s| matches!(s, Seen::End(e) if e.method == Method::Live),
        )
        .await;
        let cut = ends(&seen, Method::Live)[0].clone();
        assert_eq!(cut.session, first);
        net.restart(0).await.unwrap();
        let mut seen = Vec::new();
        // The gap asked on the new socket, then its live session at its first event after 30 s.
        drain_to(
            &mut run,
            &mut seen,
            |s| matches!(s, Seen::Open(o) if o.method == Method::Live),
        )
        .await;
        drain(&mut run, Instant::now() + 5 * SECOND, &mut seen).await;
        let held_ms = run.clock.unix_ms();
        run.actor.hold_reads(true);
        drain(&mut run, Instant::now() + 11 * SECOND, &mut seen).await;
        run.actor.hold_reads(false);
        drain_to(
            &mut run,
            &mut seen,
            |s| matches!(s, Seen::Open(o) if o.method == Method::Live && o.filter.contains("resume")),
        )
        .await;
        drain(&mut run, Instant::now() + SECOND, &mut seen).await;
        let second = ends(&seen, Method::Live);
        let [second] = second.as_slice() else {
            panic!("want one end: {second:?}");
        };
        assert_eq!(
            (second.status, second.ended_ms),
            (Status::Interrupted, held_ms)
        );
        let c = net.counters(0);
        let gaps: Vec<_> = c.reqs.iter().filter(|r| r.sub.starts_with("gap")).collect();
        let [asked, again] = gaps.as_slice() else {
            panic!("want two recoveries: {gaps:?}");
        };
        // The second recovery of the socket has its own subscription id (#1555).
        assert_eq!((asked.sub.as_str(), again.sub.as_str()), ("gap", "gap-1"));
        let from = Some(unix_s(cut.ended_ms) - 120);
        assert_eq!(asked.filters[0].since, from);
        assert_eq!(again.filters[0].since, from);
        run.stop(Stop::Clean).await;
    }

    /// The races of a brake. A permit freed at the instant the unread time reaches exactly 10 s keeps the session
    /// (10 s is not more than the limit); one freed a moment later ends it at the stall. A stop while the reads are
    /// held ends the session `ok` at the hold, not at the stop. A pause of the host while the reads are held: the
    /// session ends at the hold; the restart opens 60 s after the release, inside the pause, since the subscription
    /// stays open and is read; its recovery is a new request and waits for the end of the pause
    /// (docs/spec/collect.md#backoff, rule 2); the hold outlasts the keepalive, and the socket stays.
    #[tokio::test(start_paused = true)]
    async fn brake_races() {
        let corpus = fixtures::synthetic(3);
        for (wait, ends_at_stall) in [(PAUSE, false), (PAUSE + Duration::from_millis(2), true)] {
            let net = replay(config(Vec::new(), 1, Vec::new())).await;
            let mut run = spawn_limits(Some(net.addr(0)), None, no_bucket());
            let live = run.open().await;
            let free = run.pool.size(PoolKind::Live) - run.pool.in_use(PoolKind::Live);
            let stall = run.pool.try_take(PoolKind::Live, free).unwrap();
            let stall_ms = run.clock.unix_ms();
            net.publish(0, corpus[0].clone());
            // The actor reads the frame and waits for its permit, with the clock held.
            for _ in 0..1_000 {
                turn().await;
            }
            assert_eq!(run.clock.unix_ms(), stall_ms);
            tokio::time::sleep(wait).await;
            drop(stall);
            let mut got = Vec::new();
            drain_to(&mut run, &mut got, |s| matches!(s, Seen::Copy { .. })).await;
            let rest = run.stop(Stop::Clean).await;
            got.extend(rest.into_iter().map(seen));
            let (ended, waited) = live_rows(&got);
            let [ended] = ended.as_slice() else {
                panic!("want one live end: {ended:?}");
            };
            assert_eq!(waited.len(), usize::from(ends_at_stall));
            assert_eq!(ended.session, live.session);
            if ends_at_stall {
                assert_eq!(
                    (ended.status, ended.ended_ms),
                    (Status::Interrupted, stall_ms)
                );
            } else {
                assert_eq!(ended.status, Status::Ok);
                assert_eq!(ended.ended_ms, stall_ms + ms(wait));
            }
        }

        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let mut run = spawn_limits(Some(net.addr(0)), None, no_bucket());
        let live = run.open().await;
        let held_ms = run.clock.unix_ms();
        run.actor.hold_reads(true);
        tokio::time::sleep(5 * SECOND).await;
        let rest: Vec<Seen> = run.stop(Stop::Clean).await.into_iter().map(seen).collect();
        let ended = ends(&rest, Method::Live);
        assert_eq!(ended.len(), 1);
        assert_eq!(
            (ended[0].session, ended[0].status, ended[0].ended_ms),
            (live.session, Status::Ok, held_ms)
        );

        let net = replay(config(corpus, 1, Vec::new())).await;
        let mut run = spawn_limits(Some(net.addr(0)), None, no_bucket());
        run.open().await;
        let held_ms = run.clock.unix_ms();
        run.actor.hold_reads(true);
        let end = run.end().await;
        assert_eq!((end.status, end.ended_ms), (Status::Interrupted, held_ms));
        let pause = run
            .table
            .refused(&run.url, Refusal::Http(429), Some(300), 0);
        // Past three ping times: a pong that the actor did not read is not missing, and the socket stays.
        let released = Instant::now() + 200 * SECOND;
        tokio::time::sleep_until(released).await;
        let released_ms = run.clock.unix_ms();
        run.actor.hold_reads(false);
        let restart = run.open().await;
        assert_eq!(restart.method, Method::Live);
        assert_eq!(restart.started_ms, released_ms + 60_000);
        assert!(restart.started_ms < pause.until_ms);
        let gap = run.open().await;
        assert_eq!(gap.method, Method::Req);
        assert_eq!(gap.started_ms, pause.until_ms);
        // Its `EOSE`: the relay has read the request.
        let mut got = Vec::new();
        drain_to(
            &mut run,
            &mut got,
            |s| matches!(s, Seen::End(e) if e.session == gap.session),
        )
        .await;
        let c = net.counters(0);
        assert_eq!(c.requests.len(), 2);
        assert_eq!(run.clock.unix_ms_at(c.requests[1]), pause.until_ms);
        assert_eq!(c.upgrades.len(), 1);
        run.stop(Stop::Clean).await;
    }

    /// Waits on this side close nothing: holds of 9 s with a moment of reading between them pass the limit again and
    /// again; the first pass ends the session at the first hold, the later ones are no fault of the relay, so no
    /// `CLOSE` comes, and 60 s after the last hold the next session starts on the same subscription.
    #[tokio::test(start_paused = true)]
    async fn own_waits_close_nothing() {
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let mut run = spawn_limits(Some(net.addr(0)), None, limits());
        let live = run.open().await;
        let held_ms = run.clock.unix_ms();
        for _ in 0..10 {
            run.actor.hold_reads(true);
            tokio::time::sleep(9 * SECOND).await;
            run.actor.hold_reads(false);
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let released_ms = run.clock.unix_ms() - 1;
        let mut seen = Vec::new();
        drain_to(
            &mut run,
            &mut seen,
            |s| matches!(s, Seen::Open(o) if o.method == Method::Live),
        )
        .await;
        let ended = ends(&seen, Method::Live);
        let [ended] = ended.as_slice() else {
            panic!("want one live end: {ended:?}");
        };
        assert_eq!(
            (ended.session, ended.status, ended.ended_ms),
            (live.session, Status::Interrupted, held_ms)
        );
        let restart = opens(&seen, Method::Live)[0];
        assert_eq!(restart.started_ms, released_ms + 60_000);
        let c = net.counters(0);
        assert_eq!((c.closes, c.upgrades.len()), (0, 1));
        run.stop(Stop::Clean).await;
    }

    /// #2127: waits on collect's side pass the limit 3 times within the hour, each one with a session to end: a live
    /// permit that is not free, the channel to collect full, a hold of collect (the cold quota). The relay stays under
    /// its token bucket. Each pass ends the session `interrupted` at the instant its wait began, and each 60 s restart
    /// opens the next session on the same subscription: no `CLOSE`, so no no-thrash hour.
    #[tokio::test(start_paused = true)]
    async fn own_waits_end_sessions_and_close_nothing() {
        let corpus = fixtures::synthetic(101);
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let mut run = spawn_limits(Some(net.addr(0)), None, limits());
        let live = run.open().await;
        let mut all = Vec::new();
        let mut session = live.session;
        let mut first_wait = None;
        for wait in ["permit", "channel", "hold"] {
            let wait_ms = run.clock.unix_ms();
            first_wait.get_or_insert(wait_ms);
            match wait {
                "permit" => {
                    let free = run.pool.size(PoolKind::Live) - run.pool.in_use(PoolKind::Live);
                    let stall = run.pool.try_take(PoolKind::Live, free).unwrap();
                    net.publish(0, corpus[0].clone());
                    // The actor reads the frame and waits for its permit, with the clock held.
                    for _ in 0..1_000 {
                        turn().await;
                    }
                    assert_eq!(run.clock.unix_ms(), wait_ms);
                    tokio::time::sleep(11 * SECOND).await;
                    drop(stall);
                }
                "channel" => {
                    // 100 copies at once into a channel of 64 that the test does not read for 11 s.
                    for event in &corpus[1..] {
                        net.publish(0, event.clone());
                    }
                    tokio::time::sleep(11 * SECOND).await;
                }
                _ => {
                    run.actor.hold_reads(true);
                    tokio::time::sleep(11 * SECOND).await;
                    run.actor.hold_reads(false);
                }
            }
            let released_ms = run.clock.unix_ms();
            let mut got = Vec::new();
            drain_to(
                &mut run,
                &mut got,
                |s| matches!(s, Seen::Open(o) if o.method == Method::Live),
            )
            .await;
            let ended = ends(&got, Method::Live);
            let [ended] = ended.as_slice() else {
                panic!("{wait}: want one live end: {ended:?}");
            };
            assert_eq!(
                (ended.session, ended.status, ended.ended_ms),
                (session, Status::Interrupted, wait_ms),
                "{wait}"
            );
            let restart = opens(&got, Method::Live)[0];
            assert_eq!(restart.filter, r#"{"limit":0,"start":"resume"}"#, "{wait}");
            assert_eq!(restart.started_ms, released_ms + 60_000, "{wait}");
            session = restart.session;
            // The recovery of the gap, up to its `EOSE`.
            drain_to(
                &mut run,
                &mut got,
                |s| matches!(s, Seen::End(e) if e.method == Method::Req),
            )
            .await;
            all.extend(got);
        }
        let last_wait = ends(&all, Method::Live)[2].ended_ms;
        assert!(last_wait - first_wait.unwrap() < 3_600_000);
        assert_eq!(run.metrics.live_pause_ends.get(), 3);
        // No `CLOSE` of the live subscription (the recoveries close theirs at their `EOSE`), one socket.
        let c = net.counters(0);
        assert_eq!((c.live_closes.len(), c.upgrades.len()), (0, 1));
        let subs: Vec<&str> = c.reqs.iter().map(|r| r.sub.as_str()).collect();
        assert_eq!(subs, ["live", "gap", "gap-1", "gap-2"]);
        // The last session reads on.
        let rest: Vec<Seen> = run.stop(Stop::Clean).await.into_iter().map(seen).collect();
        let last = ends(&rest, Method::Live);
        assert_eq!(
            last.iter()
                .map(|e| (e.session, e.status))
                .collect::<Vec<_>>(),
            [(session, Status::Ok)]
        );
    }

    /// A row of the bucket table: rate, burst, and the instants of the test in ms with the events that pass at each
    /// before the first wait.
    type Case = (u32, u32, &'static [(u64, u32)]);

    /// The live pause limit (start value).
    const PAUSE: Duration = Duration::from_secs(10);

    /// `Handle::live`: `Close` sends `CLOSE` and ends the live session `interrupted` at that instant; the socket stays
    /// with its pings and no request goes out; `Open` subscribes again with the recovery from that instant − 120 s.
    #[tokio::test(start_paused = true)]
    async fn governor_closes_and_opens() {
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let mut run = spawn_limits(Some(net.addr(0)), None, limits());
        let live = run.open().await;
        tokio::time::sleep(5 * SECOND).await;
        let closed_ms = run.clock.unix_ms();
        run.actor.live(LiveSub::Close);
        let end = run.end().await;
        assert_eq!(
            (end.session, end.status, end.ended_ms),
            (live.session, Status::Interrupted, closed_ms)
        );
        let quiet = tokio::time::timeout(Duration::from_secs(600), run.reports.recv()).await;
        assert!(quiet.is_err(), "no report while closed: {quiet:?}");
        let c = net.counters(0);
        assert_eq!((c.closes, c.reqs.len(), c.upgrades.len()), (1, 1, 1));
        assert!(c.pings >= 9, "{} pings", c.pings);
        run.actor.live(LiveSub::Open);
        let gap = run.open().await;
        assert_eq!(gap.method, Method::Req);
        let next = run.open().await;
        assert_eq!(next.method, Method::Live);
        let c = net.counters(0);
        let subs: Vec<&str> = c.reqs.iter().map(|r| r.sub.as_str()).collect();
        assert_eq!(subs, ["live", "live-1", "gap"]);
        assert_eq!(c.reqs[2].filters[0].since, Some(unix_s(closed_ms) - 120));
        assert_eq!(c.upgrades.len(), 1);
        run.stop(Stop::Clean).await;
    }

    /// A full channel to collect stops the reads for every report of the live part, not only for a copy (must-fix 2
    /// of the review of #1339): the recovery gives exactly as many reports as the channel holds (its open row, the
    /// open row of the live session, 62 copies), so the end row of the recovery at its `EOSE` waits for room. The test
    /// reads nothing for 15 s: the live session then ends `interrupted` at the instant that end row began to wait, and
    /// no live time after it is covered. The race at the limit: room after exactly 10 s keeps the session, which a
    /// clean stop then ends `ok`; room 2 ms later ends it at the wait. Source of truth: the capacity of the channel of
    /// the harness (64), the corpus, and the paused clock that the test holds.
    #[tokio::test(start_paused = true)]
    async fn full_channel_at_a_recovery_end() {
        for (wait, ends_at_stall) in [
            (15 * SECOND, true),
            (PAUSE, false),
            (PAUSE + Duration::from_millis(2), true),
        ] {
            let corpus = fixtures::synthetic_at(62, fixtures::SYNTHETIC_BASE - 10);
            let net = replay(config(corpus, 1, Vec::new())).await;
            let mut run = spawn_limits(Some(net.addr(0)), Some(BASE_MS), no_bucket());
            // The clock is held: the actor sends both requests, reads every answer, and stops at the full channel.
            for _ in 0..2_000 {
                turn().await;
            }
            assert_eq!(run.reports.len(), 64, "the channel is full");
            let c = net.counters(0);
            let subs: Vec<&str> = c.reqs.iter().map(|r| r.sub.as_str()).collect();
            assert_eq!(subs, ["live", "gap"]);
            let stall_ms = run.clock.unix_ms();
            tokio::time::sleep(wait).await;
            let mut seen = Vec::new();
            drain_to(
                &mut run,
                &mut seen,
                |s| matches!(s, Seen::End(e) if e.method == Method::Req),
            )
            .await;
            let gap = ends(&seen, Method::Req);
            assert_eq!((gap[0].found, gap[0].ended_ms), (62, stall_ms));
            let live = opens(&seen, Method::Live);
            let [live] = live.as_slice() else {
                panic!("want one live session: {live:?}");
            };
            let live = live.session;
            let stop_ms = run.clock.unix_ms();
            if ends_at_stall {
                drain_to(
                    &mut run,
                    &mut seen,
                    |s| matches!(s, Seen::End(e) if e.method == Method::Live),
                )
                .await;
            }
            let rest = run.stop(Stop::Clean).await;
            seen.extend(rest.into_iter().map(self::seen));
            let ended = ends(&seen, Method::Live);
            let want = if ends_at_stall {
                (Status::Interrupted, stall_ms)
            } else {
                (Status::Ok, stop_ms)
            };
            assert_eq!(
                (ended[0].session, ended[0].status, ended[0].ended_ms),
                (live, want.0, want.1),
                "room after {wait:?}"
            );
        }
    }

    /// `CLOSE` while a live `REQ` waits for its slot (review of #1339, point (b)): the governor closes, the test takes
    /// every slot of the minute, the governor opens (the live `REQ` and its recovery wait for room) and closes again
    /// before room comes. The waiting requests go with the `CLOSE`: when the minute has passed no `REQ` went out and no
    /// row opened; the next `Open` asks both. Source of truth: the requests that the replay relay counts.
    #[tokio::test(start_paused = true)]
    async fn close_drops_a_waiting_request() {
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let mut run = spawn_limits(Some(net.addr(0)), None, limits());
        run.open().await;
        run.actor.live(LiveSub::Close);
        let closed = run.end().await;
        while run.table.try_request(&run.url).is_ok() {}
        run.actor.live(LiveSub::Open);
        for _ in 0..1_000 {
            turn().await;
        }
        run.actor.live(LiveSub::Close);
        let quiet = tokio::time::timeout(Duration::from_secs(300), run.reports.recv()).await;
        assert!(quiet.is_err(), "no report while closed: {quiet:?}");
        let c = net.counters(0);
        assert_eq!(
            (c.reqs.len(), c.closes),
            (1, 1),
            "a REQ went out after the CLOSE"
        );
        run.actor.live(LiveSub::Open);
        let gap = run.open().await;
        assert_eq!(gap.method, Method::Req);
        let next = run.open().await;
        assert_eq!(next.method, Method::Live);
        let c = net.counters(0);
        let subs: Vec<&str> = c.reqs.iter().map(|r| r.sub.as_str()).collect();
        assert_eq!(subs, ["live", "live-1", "gap"]);
        assert_eq!(
            c.reqs[2].filters[0].since,
            Some(unix_s(closed.ended_ms) - 120)
        );
        run.stop(Stop::Clean).await;
    }

    /// The reports that come with the clock held, up to the first that `last` takes, that one included.
    async fn held_to(run: &mut Run, into: &mut Vec<Seen>, last: impl Fn(&Seen) -> bool) {
        loop {
            let s = seen(run.held().await);
            let done = last(&s);
            into.push(s);
            if done {
                return;
            }
        }
    }

    /// `events` published to the live subscription and read by the actor with the clock held: they fill the channel
    /// of the harness, and each had room.
    async fn fill(net: &bigbrotr_replay::Handle, run: &Run, events: &[bigbrotr_core::Event]) {
        assert_eq!(events.len(), run.reports.max_capacity());
        for e in events {
            net.publish(0, e.clone());
        }
        for _ in 0..2_000 {
            turn().await;
        }
        assert_eq!(run.reports.len(), events.len(), "the channel is full");
    }

    /// The open row of the 60 s restart meets a full channel while its recovery waits for a slot (review of #1339 at
    /// 18a5662): a hold of 11 s ends the first session; 64 copies of the restart wait fill the channel; the test
    /// takes the host's slots of the minute 0.5 s before the restart and gives the channel room `wait` after it.
    /// Reading stops only while the row waits: an event published at the instant of the room is read at that
    /// instant, and the unread time counted is the hold and the wait. A wait up to the pause limit keeps the restart
    /// session, which a clean stop ends `ok`; room in the same wake as the limit (10 s + 1 ms unread) ends it at its
    /// start, where the row began to wait, before the next event is read: that copy has the id of the session after. Source of truth: the capacity of the channel of the harness, the request
    /// ceiling of the host that the test fills, and the paused clock that the test holds.
    #[tokio::test(start_paused = true)]
    async fn restart_row_at_a_full_channel() {
        const HOLD: Duration = Duration::from_secs(11);
        let corpus = fixtures::synthetic(65);
        for (wait, stays) in [
            (Duration::from_millis(500), true),
            (PAUSE, true),
            (PAUSE + Duration::from_millis(1), false),
        ] {
            let net = replay(config(Vec::new(), 1, Vec::new())).await;
            let mut run = spawn_limits(Some(net.addr(0)), None, no_bucket());
            let first = run.open().await;
            run.actor.hold_reads(true);
            let mut seen = Vec::new();
            drain(&mut run, Instant::now() + HOLD, &mut seen).await;
            run.actor.hold_reads(false);
            let released = Instant::now();
            assert_eq!(ends(&seen, Method::Live)[0].session, first.session);
            fill(&net, &run, &corpus[..64]).await;
            tokio::time::sleep_until(released + Duration::from_millis(59_500)).await;
            while run.table.try_request(&run.url).is_ok() {}
            tokio::time::sleep_until(released + 60 * SECOND + wait).await;
            let room_ms = run.clock.unix_ms();
            held_to(
                &mut run,
                &mut seen,
                |s| matches!(s, Seen::Open(o) if o.method == Method::Live),
            )
            .await;
            let restart = opens(&seen, Method::Live)[0].clone();
            assert_eq!(restart.started_ms, run.clock.unix_ms_at(released) + 60_000);
            // Reading resumed when the row had room: the next event is read with the clock held.
            net.publish(0, corpus[64].clone());
            let mut after = Vec::new();
            held_to(&mut run, &mut after, |s| matches!(s, Seen::Copy { .. })).await;
            let Some(Seen::Copy {
                id,
                session,
                recv_ms,
                ..
            }) = after.last()
            else {
                unreachable!()
            };
            assert_eq!(
                (*id, *recv_ms, *session == restart.session),
                (corpus[64].id, room_ms, stays),
                "room after {wait:?}"
            );
            // A session that the wait ended has its end row before the copy read after it.
            assert_eq!(ends(&after, Method::Live).len(), usize::from(!stays));
            drain(&mut run, Instant::now() + 20 * SECOND, &mut after).await;
            let rest = run.metrics.clone();
            after.extend(run.stop(Stop::Clean).await.into_iter().map(self::seen));
            let (ended, waited) = live_rows(&after);
            let [ended] = ended.as_slice() else {
                panic!("want one end after the restart: {ended:?}");
            };
            assert_eq!(waited.len(), usize::from(!stays), "room after {wait:?}");
            let (status, ends) = if stays {
                (Status::Ok, 1)
            } else {
                (Status::Interrupted, 2)
            };
            assert_eq!(
                (ended.session, ended.status),
                (restart.session, status),
                "room after {wait:?}"
            );
            if !stays {
                assert_eq!(ended.ended_ms, restart.started_ms);
            }
            assert_eq!(rest.live_pause_ends.get(), ends, "room after {wait:?}");
            let unread = (HOLD + wait).as_secs_f64();
            assert!(
                (rest.read_pause_seconds.get() - unread).abs() < 1e-9,
                "{} s unread, want {unread}",
                rest.read_pause_seconds.get()
            );
        }
    }

    /// `Handle::live(Close)` while the channel is full, as when the governor closes because the chain is behind
    /// (review of #1339 at 18a5662): the end row of the live session waits for room, and the reads stop only for
    /// that wait. The session ends at the close; 30 s after the row had room the unread time counted is the wait
    /// alone, none when room came at once. Source of truth: the capacity of the channel of the harness and the
    /// paused clock that the test holds.
    #[tokio::test(start_paused = true)]
    async fn close_row_at_a_full_channel() {
        let corpus = fixtures::synthetic(64);
        for wait in [Duration::ZERO, 3 * SECOND] {
            let net = replay(config(Vec::new(), 1, Vec::new())).await;
            let mut run = spawn_limits(Some(net.addr(0)), None, no_bucket());
            let live = run.open().await;
            tokio::time::sleep(5 * SECOND).await;
            fill(&net, &run, &corpus).await;
            let closed_ms = run.clock.unix_ms();
            run.actor.live(LiveSub::Close);
            for _ in 0..1_000 {
                turn().await;
            }
            tokio::time::sleep(wait).await;
            let mut seen = Vec::new();
            held_to(&mut run, &mut seen, |s| matches!(s, Seen::End(_))).await;
            let ended = ends(&seen, Method::Live)[0];
            assert_eq!(
                (ended.session, ended.status, ended.ended_ms),
                (live.session, Status::Interrupted, closed_ms)
            );
            assert_eq!(copies_of(&seen, live.session).len(), 64);
            tokio::time::sleep(30 * SECOND).await;
            let unread = run.metrics.read_pause_seconds.get();
            assert!(
                (unread - wait.as_secs_f64()).abs() < 1e-9,
                "{unread} s unread after a wait of {wait:?}"
            );
            assert_eq!(net.counters(0).closes, 1);
            run.stop(Stop::Clean).await;
        }
    }

    /// The hostile rate: a relay at 500 events a second, ten times the bucket, that drops what its reader does not
    /// take, and a reader that stops taking reports for 60 s. The live session ends at the end of its burst, where
    /// the bucket first held the reads: the burst of 500 lasts 500 / (500 − 50) s; no time after it is covered.
    /// The full channel is a wait on this side: it passes the limit once. When the reader takes again, the passes of
    /// the bucket in the restart wait close the subscription within 40 s: one `CLOSE`, one socket, and the kernel
    /// queue of the actor's socket stays within its receive buffer. Source of truth: the bucket rule as arithmetic on a
    /// tenth of its start values, the replay relay's counts and `/proc/net/tcp`.
    #[tokio::test(start_paused = true)]
    async fn hostile_rate_slow_reader() {
        let mut cfg = config(
            fixtures::synthetic(100),
            0,
            vec![Hostile::DropWhenUnread { buffer: 1_638 }],
        );
        cfg.rate = Rate::live(500.0);
        let net = replay(cfg).await;
        let mut run = spawn_limits(Some(net.addr(0)), None, tenth_bucket());
        let live = run.open().await;
        let mut seen = Vec::new();
        drain(&mut run, Instant::now() + 2 * SECOND, &mut seen).await;
        // The slow reader: nothing is taken for 60 s.
        tokio::time::sleep(60 * SECOND).await;
        let rx = actor_rx(net.addr(0)).expect("the live socket stays");
        assert!(
            rx <= 2 * RECEIVE_BUFFER,
            "the actor's socket holds {rx} unread bytes"
        );
        // The reader takes again: the bucket alone holds the reads, and its passes in the restart wait count. The full
        // receive buffer can drop a segment, which the kernel sends again by a timer of the wall clock: a paused clock
        // that runs on would spend the 40 s with nothing to read. So it goes on only while the actor has bytes to read
        // or the relay has none on their way.
        let released = Instant::now();
        for second in 1..=40 {
            drain(&mut run, released + second * SECOND, &mut seen).await;
            turns_until("the bytes that the relay sent", || {
                queues(net.addr(0)).is_none_or(|(unread, unsent)| unread > 0 || unsent == 0)
            })
            .await;
        }

        let (ended, waited) = live_rows(&seen);
        let [ended] = ended.as_slice() else {
            panic!("want one live end: {ended:?}");
        };
        assert_eq!(waited.len(), 1, "the session that the `CLOSE` ended");
        assert_eq!(
            (ended.session, ended.status),
            (live.session, Status::Interrupted)
        );
        let burst_ms = 500 * 1_000 / (500 - 50);
        assert!(
            (live.started_ms + burst_ms - 10..=live.started_ms + burst_ms + 10)
                .contains(&ended.ended_ms),
            "the session ended {} ms after its start",
            ended.ended_ms - live.started_ms
        );
        // The session ends when the actor writes the `CLOSE`; the relay reads it some turns later.
        turns_until("the `CLOSE` at the relay", || net.counters(0).closes > 0).await;
        let c = net.counters(0);
        assert_eq!((c.closes, c.upgrades.len()), (1, 1));
        assert!(c.skipped > 0, "the relay dropped nothing");
        run.stop(Stop::Clean).await;
    }

    /// The history requests of a relay so far: the subscriptions of the history queue are `h1`, `h2`, ...
    fn history_reqs(net: &bigbrotr_replay::Handle) -> usize {
        net.counters(0)
            .reqs
            .iter()
            .filter(|r| r.sub.starts_with('h'))
            .count()
    }

    /// The reports up to the end of history session `session`, each spot check answered with no id to test.
    async fn walked(run: &mut Run, into: &mut Vec<Seen>, session: SessionId) {
        loop {
            let r = run.next().await;
            if let Report::Checkpoint { session, .. } = &r {
                run.actor.check(*session, Vec::new());
            }
            let s = seen(r);
            let done = matches!(&s, Seen::End(e) if e.session == session);
            into.push(s);
            if done {
                return;
            }
        }
    }

    /// A hold of the history of a relay (`Handle::hold_history`, its cold quota in the lane of history) stops nothing
    /// of its live socket (docs/spec/flow.md#path, step 6): while it holds, the history queue sends no new request, and
    /// the live copies come on; the requests resume when it ends. Each race: a window queued in the same instant as the
    /// hold begins; the release in the same instant as a new window; a hold that begins while a request waits for its
    /// slot under the host ceiling (the wait drops, and the request goes out after the hold, not when the slot frees).
    /// The relay pushes live events the whole time. Source of truth: the requests that the replay relay counts, at the
    /// instants the test holds and frees.
    #[tokio::test(start_paused = true)]
    async fn hold_stops_history() {
        let flood = Hostile::Flood {
            months: 1,
            per_s: 20,
        };
        let net = replay(config(Vec::new(), 0, vec![flood])).await;
        let mut run = spawn_limits(Some(net.addr(0)), None, limits());
        run.open().await;
        let month = Window {
            t_from: fixtures::SYNTHETIC_BASE - 30 * 86_400,
            t_to: fixtures::SYNTHETIC_BASE,
        };
        let mut seen = Vec::new();

        run.actor.history(month, Class::Paged, SessionId(101), None);
        run.actor.hold_history(true);
        drain(&mut run, Instant::now() + 30 * SECOND, &mut seen).await;
        assert_eq!(history_reqs(&net), 0, "a history request in the hold");
        assert!(ends(&seen, Method::Req).is_empty());
        let live = |s: &&Seen| matches!(s, Seen::Copy { method, .. } if *method == Method::Live);
        assert!(
            seen.iter().filter(live).count() > 100,
            "the live socket is read"
        );

        run.actor.hold_history(false);
        run.actor.history(month, Class::Paged, SessionId(102), None);
        walked(&mut run, &mut seen, SessionId(102)).await;
        let history = ends(&seen, Method::Req);
        let sessions: Vec<SessionId> = history.iter().map(|e| e.session).collect();
        assert_eq!(sessions, [SessionId(101), SessionId(102)]);
        assert!(history.iter().all(|e| e.found > 0), "{history:?}");
        let before = history_reqs(&net);
        assert!(before >= 2);

        // Every slot of the minute taken: the next window waits for its slot, and the hold begins meanwhile.
        while run.table.try_request(&run.url).is_ok() {}
        run.actor.history(month, Class::Paged, SessionId(103), None);
        for _ in 0..1_000 {
            turn().await;
        }
        run.actor.hold_history(true);
        drain(&mut run, Instant::now() + 70 * SECOND, &mut seen).await;
        assert_eq!(history_reqs(&net), before, "a history request in the hold");
        assert!(
            run.table.try_request(&run.url).is_ok(),
            "the ceiling has room"
        );
        run.actor.hold_history(false);
        walked(&mut run, &mut seen, SessionId(103)).await;
        assert!(history_reqs(&net) > before);
        // The relay pushes on: the reports are read while the actor ends, so its last ones never wait for room.
        run.actor.stop(Stop::Clean);
        while run.reports.recv().await.is_some() {}
    }
}
