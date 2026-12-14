//! Property: the three classes of docs/spec/collect.md#backoff. A relay that keeps failing is tried again on the
//! failure ladder: 2 s doubling up to 15 min in the first hour of the run, then 1 h up to 24 h, then 6 h. A refusal
//! pauses the whole host, by the relay's own value when it gives one, and never moves the ladder. A violation waits
//! 15 min, doubling up to 24 h. Each wait is within ±20%. On a paused tokio clock, with no sleep: the clock moves
//! while the actor waits. Sources of truth: the time of each connection attempt (one lookup of the relay's name
//! each), the upgrade and request times that the replay relays count, and the tables of that section, by hand.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

mod retry {
    use std::net::IpAddr;
    use std::time::Duration;

    use futures_util::{SinkExt, StreamExt};
    use tokio::net::TcpListener;
    use tokio::time::Instant;
    use tokio_tungstenite::tungstenite::Message;

    use bigbrotr_core::refusal::Refusal;
    use bigbrotr_core::session::Status;
    use bigbrotr_core::{Class, Method, RelayId, SessionId, Window};
    use bigbrotr_net::actor::{Report, Stop};
    use bigbrotr_net::addr::{Kind, REQUESTS_PER_MINUTE};
    use bigbrotr_net::dial::{self, Dns, Guard, Resolve};
    use bigbrotr_net::refused::{Answer, classify, own_wait_s};
    use bigbrotr_replay::fixtures::{self, SYNTHETIC_BASE};
    use bigbrotr_replay::{Header, Hostile, Refusal as Mode};

    use crate::common::actor::{Run, config, limits, replay, spawn, spawn_at, unix_s};

    const HOUR: Duration = Duration::from_secs(3_600);

    /// The wait after the failure at `since` from the first failure of the run, which is failure number `n`.
    fn base(n: u32, since: Duration) -> Duration {
        if since < HOUR {
            Duration::from_secs((2u64 << (n - 1).min(20)).min(900))
        } else if since < 24 * HOUR {
            HOUR
        } else {
            6 * HOUR
        }
    }

    #[tokio::test(start_paused = true)]
    async fn ladder() {
        let mut run = spawn(None, None);
        let mut at: Vec<Instant> = Vec::new();
        // Past 24 h and two 6 h waits.
        while at.last().is_none_or(|t| *t - at[0] < 37 * HOUR) {
            at.push(run.lookups.recv().await.unwrap());
        }
        let mut seen = [false; 3];
        for (k, pair) in at.windows(2).enumerate() {
            let n = u32::try_from(k + 1).unwrap();
            let since = pair[0] - at[0];
            let want = base(n, since);
            let waited = pair[1] - pair[0];
            assert!(
                want * 4 / 5 <= waited && waited <= want * 6 / 5,
                "failure {n} at {since:?}: waited {waited:?}, want {want:?} ± 20%"
            );
            seen[usize::from(since >= HOUR) + usize::from(since >= 24 * HOUR)] = true;
        }
        assert_eq!(seen, [true; 3]);
        assert!(
            run.reports.try_recv().is_err(),
            "no session without a socket"
        );
    }

    /// A successful request (an `EOSE`) ends the run of failures: after three failed attempts the relay serves again,
    /// and when it goes away again the first wait is 2 s ± 20%, not the fourth step of the old run.
    #[tokio::test(start_paused = true)]
    async fn success_resets_ladder() {
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);
        run.lookups.recv().await.unwrap();
        run.open().await;
        net.kill(0).await;
        run.end().await;
        let mut at = Vec::new();
        for _ in 0..3 {
            at.push(run.lookups.recv().await.unwrap());
        }
        // Waits of 2 s, 4 s, then 8 s: the run grows while the relay is away.
        let third = at[2] - at[1];
        assert!(Duration::from_millis(6_400) <= third && third <= Duration::from_millis(9_600));
        net.restart(0).await.unwrap();
        // The next attempt connects: the recovery and the live session open.
        run.lookups.recv().await.unwrap();
        let (gap, live) = (run.open().await, run.open().await);
        assert_eq!((gap.method, live.method), (Method::Req, Method::Live));
        net.kill(0).await;
        // The live session ends (the recovery got its `EOSE` before).
        run.end().await;
        let gone = Instant::now();
        let next = run.lookups.recv().await.unwrap() - gone;
        assert!(
            Duration::from_millis(1_600) <= next && next <= Duration::from_millis(2_400),
            "{next:?}"
        );
    }

    /// Whether `waited` is `want_s` seconds ± 20%.
    fn within(waited: Duration, want_s: u64) -> bool {
        let want = Duration::from_secs(want_s);
        want * 4 / 5 <= waited && waited <= want * 6 / 5
    }

    fn upgrade(status: u16, retry_after_s: Option<u32>, headers: Vec<(Header, String)>) -> Hostile {
        Hostile::Refuse(Mode::Upgrade {
            status,
            retry_after_s,
            headers,
        })
    }

    /// The next report that is not a session row.
    async fn refusal(run: &mut Run) -> Report {
        loop {
            match run.next().await {
                Report::SessionOpen(_) | Report::SessionEnd(_) => {}
                other => return other,
            }
        }
    }

    /// A replay relay answers the upgrade with HTTP 429 and `Retry-After: 120`: for 120 s nothing new goes to its
    /// host, with budget left. The refused actor makes no new connection; a walk on the open live socket of another
    /// relay of the host ends `refused` with no request; the actor of a third relay of the host, started in the
    /// pause, connects only at its end. The next attempt comes at 120 s to 144 s: the relay's own value, obeyed, and
    /// the +20% spread. Source of truth: the upgrade and request times that the replay relays count.
    #[tokio::test(start_paused = true)]
    async fn retry_after_honoured() {
        let net = replay(config(
            fixtures::synthetic(10),
            2,
            vec![upgrade(429, Some(120), Vec::new())],
        ))
        .await;
        let mut open = spawn(Some((&net, 0)), None);
        assert_eq!(open.open().await.method, Method::Live);
        let mut refused = open.beside(net.addr(2), RelayId(9));
        let r = refusal(&mut refused).await;
        assert!(
            matches!(
                r,
                Report::Refused {
                    relay: RelayId(9),
                    refusal: Refusal::Http(429),
                    retry_after_s: Some(120)
                }
            ),
            "{r:?}"
        );
        let t0 = net.counters(2).upgrades[0];
        let pause = open.table.paused(&open.url).expect("the host is paused");
        // Budget left: 2 connections of the 60 of the hour, and half of the 18 requests a minute.
        assert_eq!(open.table.ceiling(&open.url), REQUESTS_PER_MINUTE / 2);

        let mut late = open.beside(net.addr(1), RelayId(8));
        let w = Window {
            t_from: SYNTHETIC_BASE,
            t_to: SYNTHETIC_BASE + 10,
        };
        open.actor.history(w, Class::Paged, SessionId(101));
        let end = loop {
            if let Report::SessionEnd(e) = open.next().await
                && e.session == SessionId(101)
            {
                break e;
            }
        };
        assert_eq!(end.status, Status::Refused);
        assert_eq!(net.counters(0).requests.len(), 1, "only the live REQ");
        // The relay answers again after the pause, so the two actors that wait for it both connect.
        net.set_hostile(2, None).unwrap();
        assert_eq!(refused.open().await.method, Method::Live);
        assert_eq!(late.open().await.method, Method::Live);
        let again = net.counters(2).upgrades[1] - t0;
        assert!(
            Duration::from_secs(120) <= again && again <= Duration::from_secs(144),
            "{again:?}"
        );
        let first_late = net.counters(1).upgrades[0];
        assert!(open.clock.unix_ms_at(first_late) >= pause.until_ms);
        assert!(net.counters(0).requests.len() == 1 && net.counters(2).upgrades.len() == 2);
    }

    /// Each refused answer of mode `Refuse` (HTTP 429, 403, 403 with `cf-mitigated`, 503 with `Retry-After`,
    /// `CLOSED rate-limited:`, a rate `NOTICE`) leaves the failure ladder as it was: after three failures (waits of
    /// 2 s and 4 s) and refusals, the next failure waits 16 s, the fourth step; a refusal counted as a failure would
    /// make it 32 s, one that reset the run 2 s. HTTP 503 without `Retry-After` is a failure: reason `http 503`, no
    /// refusal, and the ladder goes on with 16 s and 32 s. Source of truth: the lookup times, one per attempt.
    #[tokio::test(start_paused = true)]
    async fn refused_never_changes_health() {
        let cf = vec![(Header::CfMitigated, "challenge".to_owned())];
        for (mode, on_socket) in [
            (upgrade(429, None, Vec::new()), false),
            (upgrade(403, None, Vec::new()), false),
            (upgrade(403, None, cf), false),
            (upgrade(503, Some(30), Vec::new()), false),
            (Hostile::Refuse(Mode::RateLimited { per_minute: 0 }), true),
            (Hostile::Refuse(Mode::Notice), true),
        ] {
            let net = replay(config(Vec::new(), 0, vec![mode.clone()])).await;
            let mut run = spawn(Some((&net, 0)), None);
            let ip = run.address.lock().unwrap().take();
            for _ in 0..3 {
                run.lookups.recv().await.unwrap();
            }
            *run.address.lock().unwrap() = ip;
            let r = refusal(&mut run).await;
            assert!(matches!(r, Report::Refused { .. }), "{mode:?}: {r:?}");
            let refused_at = run.lookups.recv().await.unwrap();
            *run.address.lock().unwrap() = None;
            let (from, to) = if on_socket {
                // The socket stays after the refusal; it ends when the relay goes away: failure 4.
                net.kill(0).await;
                (Instant::now(), run.lookups.recv().await.unwrap())
            } else {
                // The next attempt waits for the pause and fails: failure 4.
                let failed = run.lookups.recv().await.unwrap();
                assert!(failed - refused_at >= Duration::from_secs(48), "{mode:?}");
                (failed, run.lookups.recv().await.unwrap())
            };
            assert!(within(to - from, 16), "{mode:?}: {:?}", to - from);
        }

        let net = replay(config(Vec::new(), 0, vec![upgrade(503, None, Vec::new())])).await;
        let mut run = spawn(Some((&net, 0)), None);
        let ip = run.address.lock().unwrap().take();
        for _ in 0..3 {
            run.lookups.recv().await.unwrap();
        }
        *run.address.lock().unwrap() = ip;
        let mut at = Vec::new();
        for _ in 0..3 {
            at.push(run.lookups.recv().await.unwrap());
        }
        assert!(
            within(at[1] - at[0], 16) && within(at[2] - at[1], 32),
            "{at:?}"
        );
        assert!(run.reports.try_recv().is_err(), "no refusal, no session");
        // The reason the actor gets for that dial.
        struct To(IpAddr);
        impl Resolve for To {
            async fn lookup(&self, _host: &str) -> Result<Vec<IpAddr>, Dns> {
                Ok(vec![self.0])
            }
        }
        let failed = dial::dial(
            &run.url,
            &Guard::default(),
            &To(net.addr(0).ip()),
            &run.table,
            Kind::Other,
            limits().message_max,
        )
        .await
        .unwrap_err();
        assert_eq!(failed.to_string(), "http 503");
        let answer = Answer::Upgrade {
            status: 503,
            retry_after: failed.kept.retry_after.as_deref(),
        };
        assert_eq!(classify(&answer), None);
    }

    /// The refused class and the relay's own wait, by case: the words of a `NOTICE` alone decide, in any case,
    /// inside a longer word too, and only when nothing else answered the request; texts made to look like a
    /// refusal are not one; the own value is `Retry-After` (seconds, or an IMF-fixdate) or the NIP-01 milliseconds
    /// of `rate-limited:`, rounded up. Source of truth: docs/spec/collect.md#backoff, NIP-01 and RFC 9110 §10.2.3,
    /// written here by hand.
    #[test]
    fn notice_words() {
        let notice = |text, answered| Answer::Notice { text, answered };
        for (text, answered, class) in [
            ("rate limit: slow down", false, Some(Refusal::Notice)),
            ("RATE exceeded", false, Some(Refusal::Notice)),
            ("over the Limit", false, Some(Refusal::Notice)),
            ("please slow", false, Some(Refusal::Notice)),
            // The words are words of the text, wherever they stand: start values (the soak measures them).
            ("event generated", false, Some(Refusal::Notice)),
            ("error: bad filter", false, None),
            ("auth-required: sign in", false, None),
            ("", false, None),
            ("r a t e", false, None),
            // Beside another answer of the request.
            ("rate limit: slow down", true, None),
            ("slow", true, None),
        ] {
            assert_eq!(
                classify(&notice(text, answered)),
                class,
                "{text:?} {answered}"
            );
            assert_eq!(own_wait_s(&notice(text, answered), 0), None);
        }

        let closed = |message, params| Answer::Closed { message, params };
        for (message, class) in [
            ("rate-limited: slow down", Some(Refusal::ClosedRateLimited)),
            ("rate-limited:", Some(Refusal::ClosedRateLimited)),
            ("error: rate-limited: slow down", None),
            (" rate-limited: x", None),
            ("Rate-Limited: x", None),
            ("rate-limited x", None),
            ("restricted: rate limit", None),
        ] {
            assert_eq!(classify(&closed(message, None)), class, "{message:?}");
        }
        for (params, own) in [
            (Some("2500"), Some(3)),
            (Some("1000"), Some(1)),
            (Some("1"), Some(1)),
            (Some("86400000"), Some(86_400)),
            (Some("99999999999999999999999"), Some(u32::MAX)),
            (Some("0"), None),
            (Some("0100"), None),
            (Some("-5"), None),
            (Some("2.5"), None),
            (Some(""), None),
            (None, None),
        ] {
            assert_eq!(
                own_wait_s(&closed("rate-limited: x", params), 0),
                own,
                "{params:?}"
            );
            // Only a refusal carries an own value.
            assert_eq!(own_wait_s(&closed("error: x", params), 0), None);
        }

        let up = |status, retry_after| Answer::Upgrade {
            status,
            retry_after,
        };
        for (status, retry_after, class) in [
            (429, None, Some(Refusal::Http(429))),
            (403, None, Some(Refusal::Http(403))),
            (503, Some("30"), Some(Refusal::Http(503))),
            (503, None, None),
            (502, Some("30"), None),
            (301, Some("30"), None),
        ] {
            assert_eq!(classify(&up(status, retry_after)), class, "{status}");
        }
        // 2026-12-01T00:00:00Z.
        let now = 1_796_083_200_000;
        for (value, own) in [
            ("120", Some(120)),
            (" 120 ", Some(120)),
            ("Tue, 01 Dec 2026 00:02:00 GMT", Some(120)),
            ("Mon, 30 Nov 2026 23:59:00 GMT", Some(0)),
            ("Tue, 29 Feb 2028 00:00:00 GMT", Some(455 * 86_400)),
            ("Tuesday, 01-Dec-26 00:02:00 GMT", None),
            ("Tue Dec  1 00:02:00 2026", None),
            ("Tue, 01 Dec 2026 24:00:00 GMT", None),
            ("Tue, 01 Dez 2026 00:02:00 GMT", None),
            ("120.5", None),
            ("-1", None),
            ("", None),
        ] {
            assert_eq!(own_wait_s(&up(429, Some(value)), now), own, "{value:?}");
        }
    }

    /// The live `NOTICE` and `CLOSED` of a relay whose subscription has its answer: a rate `NOTICE` there answers no
    /// request, so it is counted and the subscription stays, with no pause; a `CLOSED` whose prefix only looks like
    /// `rate-limited:` is a failure. Source of truth: the reports and the table of the actor.
    #[tokio::test(start_paused = true)]
    async fn notice_beside_an_answer() {
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);
        let live = run.open().await;
        net.notice(0, "rate limit: slow down");
        net.closed(0, "Rate-Limited: slow down");
        let end = run.end().await;
        assert_eq!(
            (end.session, end.status),
            (live.session, Status::Interrupted)
        );
        assert_eq!(
            end.messages, 2,
            "the NOTICE and the CLOSED, read on the session"
        );
        assert_eq!(run.table.paused(&run.url), None);
        // The next connection: the gap and the live session; no refusal came between.
        assert_eq!(run.open().await.method, Method::Req);
    }

    /// A violating relay gets the violation wait: a relay that sends only wrong signatures ends each live session
    /// `violation` by the 1% rule, and the next connection waits 15 min, doubling up to 24 h, ±20%, counted from
    /// the end of the session. Source of truth: the upgrade times of the replay relay and the violation table of
    /// docs/spec/collect.md#backoff, by hand.
    #[tokio::test(start_paused = true)]
    async fn violation_ladder() {
        const MIN: u64 = 60;
        let net = replay(config(Vec::new(), 0, vec![Hostile::BadSigs { per_s: 1 }])).await;
        let mut run = spawn(Some((&net, 0)), None);
        for (n, want) in [15, 30, 60, 120, 240, 480, 960, 1_440, 1_440]
            .into_iter()
            .enumerate()
        {
            let end = loop {
                if let Report::SessionEnd(e) = run.next().await
                    && e.status == Status::Violation
                {
                    break e;
                }
            };
            let next = loop {
                if let Some(t) = net.counters(0).upgrades.get(n + 1) {
                    break *t;
                }
                run.lookups.recv().await.unwrap();
            };
            let waited = u64::try_from(run.clock.unix_ms_at(next) - end.ended_ms).unwrap();
            assert!(
                within(Duration::from_millis(waited), want * MIN),
                "violation {}: {waited} ms",
                n + 1
            );
        }
    }

    /// Refusals at the edges. A `CLOSED rate-limited:` with the NIP-01 milliseconds, and the socket dropped in the
    /// same instant: the live session ends `refused`, the drop moves the ladder, and still no connection goes to the
    /// host before the pause, the relay's 90 s; then the actor subscribes again and asks the gap of the refused
    /// session. Source of truth: the frames a scripted relay reads, and the times of its accepts.
    #[tokio::test(start_paused = true)]
    async fn refusal_then_drop() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut run = spawn_at(Some(listener.local_addr().unwrap()), None);
        let accept = async || {
            let (tcp, _) = listener.accept().await.unwrap();
            tcp.set_nodelay(true).unwrap();
            tokio_tungstenite::accept_async(tcp).await.unwrap()
        };
        let mut relay = accept().await;
        let read = async |relay: &mut tokio_tungstenite::WebSocketStream<_>| loop {
            if let Some(Ok(Message::Text(t))) = relay.next().await {
                break t.to_string();
            }
        };
        assert_eq!(read(&mut relay).await, r#"["REQ","live",{"limit":0}]"#);
        relay
            .send(Message::text(r#"["EOSE","live"]"#))
            .await
            .unwrap();
        let live = run.open().await;
        relay
            .send(Message::text(
                r#"["CLOSED","live","rate-limited: wait","90000"]"#,
            ))
            .await
            .unwrap();
        drop(relay);
        let end = run.end().await;
        assert_eq!((end.session, end.status), (live.session, Status::Refused));
        let r = run.next().await;
        assert!(
            matches!(
                r,
                Report::Refused {
                    refusal: Refusal::ClosedRateLimited,
                    retry_after_s: Some(90),
                    ..
                }
            ),
            "{r:?}"
        );
        let pause = run.table.paused(&run.url).unwrap();
        assert!(pause.until_ms - end.ended_ms >= 90_000);
        let mut relay = accept().await;
        assert!(run.clock.unix_ms_at(Instant::now()) >= pause.until_ms);
        assert_eq!(read(&mut relay).await, r#"["REQ","live",{"limit":0}]"#);
        let gap = read(&mut relay).await;
        let since = unix_s(end.ended_ms) - 120;
        assert!(
            gap.starts_with(&format!(r#"["REQ","gap",{{"since":{since},"#)),
            "{gap}"
        );
    }

    /// A stop during a refusal pause ends the actor at once, with no new connection; two relays of one host refused
    /// in the same instant make one pause of the first wait and one halving of the rate. Source of truth: the
    /// upgrades the replay relays count, and the start values of docs/spec/collect.md#backoff.
    #[tokio::test(start_paused = true)]
    async fn refused_together_then_stop() {
        let net = replay(config(
            Vec::new(),
            0,
            vec![
                upgrade(429, None, Vec::new()),
                upgrade(429, None, Vec::new()),
            ],
        ))
        .await;
        let mut first = spawn(Some((&net, 0)), None);
        let mut second = first.beside(net.addr(1), RelayId(9));
        for run in [&mut first, &mut second] {
            assert!(matches!(refusal(run).await, Report::Refused { .. }));
        }
        let pause = first.table.paused(&first.url).unwrap();
        assert_eq!(pause.wait_s, 60);
        assert_eq!(first.table.ceiling(&first.url), REQUESTS_PER_MINUTE / 2);
        let t = Instant::now();
        assert!(first.stop(Stop::Clean).await.is_empty());
        assert!(second.stop(Stop::Clean).await.is_empty());
        assert_eq!(Instant::now(), t, "the stop waits for no pause");
        assert_eq!(
            net.counters(0).upgrades.len() + net.counters(1).upgrades.len(),
            2
        );
    }
}
