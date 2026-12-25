//! Property: the three classes of docs/spec/collect.md#backoff. A relay that keeps failing is tried again on the
//! failure ladder: 2 s doubling up to 15 min in the first hour of the run, then 1 h up to 24 h, then 6 h. A refusal
//! pauses the whole host, by the relay's own value when it gives one, and never moves the ladder. A violation waits
//! 15 min, doubling up to 24 h. Each wait is within ±20%. On a paused tokio clock, with no sleep: the clock moves
//! while the actor waits. Sources of truth: the time of each connection attempt (one lookup of the relay's name
//! each), the upgrade and request times that the replay relays count, and the tables of that section, by hand.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

mod retry {
    use std::time::Duration;

    use futures_util::{SinkExt, StreamExt};
    use tokio::net::TcpListener;
    use tokio::time::Instant;
    use tokio_tungstenite::tungstenite::Message;

    use bigbrotr_core::refusal::{Pause, RateWord, Refusal};
    use bigbrotr_core::session::Status;
    use bigbrotr_core::{Class, Method, RelayId, SessionId, Window};
    use bigbrotr_net::actor::{Report, Stop};
    use bigbrotr_net::addr::{Kind, REQUESTS_PER_MINUTE};
    use bigbrotr_net::dial::{self, Guard};
    use bigbrotr_net::refused::{Answer, classify, own_wait_s};
    use bigbrotr_replay::fixtures::{self, SYNTHETIC_BASE};
    use bigbrotr_replay::{Header, Hostile, Refusal as Mode};

    use crate::common::At;
    use crate::common::actor::{
        BASE_MS, Run, config, limits, replay, spawn, spawn_at, turn, unix_s,
    };

    const HOUR: Duration = Duration::from_secs(3_600);

    /// The socket of a scripted relay.
    type Ws = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

    /// A scripted relay: the next connection to `listener`, upgraded.
    async fn accept(listener: &TcpListener) -> Ws {
        let (tcp, _) = listener.accept().await.unwrap();
        tcp.set_nodelay(true).unwrap();
        tokio_tungstenite::accept_async(tcp).await.unwrap()
    }

    /// The next text frame that the scripted relay reads; each ping on the way gets its pong.
    async fn read(relay: &mut Ws) -> String {
        loop {
            if let Some(Ok(Message::Text(t))) = relay.next().await {
                break t.to_string();
            }
        }
    }

    /// `frames` sent `n` times in one flush, as a relay that floods.
    async fn flood(relay: &mut Ws, frames: &[&str], n: usize) {
        for _ in 0..n {
            for frame in frames {
                relay.feed(Message::text(*frame)).await.unwrap();
            }
        }
        relay.flush().await.unwrap();
    }

    const LIVE_REQ: &str = r#"["REQ","live",{"limit":0}]"#;
    /// Frames of a flood: enough that a refusal for each would show, few enough for the reports queue of a test.
    const FLOOD: usize = 200;

    /// The reports up to the first that `last` accepts, with the paused clock held (`Run::held`), so that the
    /// frames of a flood all come in one instant.
    async fn held_until(run: &mut Run, last: impl Fn(&Report) -> bool) -> Vec<Report> {
        let mut seen = Vec::new();
        loop {
            let r = run.held().await;
            let done = last(&r);
            seen.push(r);
            if done {
                return seen;
            }
        }
    }

    fn refusals(reports: &[Report]) -> usize {
        reports
            .iter()
            .filter(|r| matches!(r, Report::Refused { .. }))
            .count()
    }

    /// The actor gives the failure ladder both of its inputs: the number of the failure (2 s, then 4 s) and the time
    /// since the first failure of the run (1 h from the first hour on, 6 h from 24 h on), each wait within ±20%.
    /// `failure_ladder_table` of crates/core/tests/retry.rs checks every row of the table. Source of truth: the
    /// time of each lookup, one per attempt, and those four rows of docs/spec/collect.md#backoff, by hand.
    #[tokio::test(start_paused = true)]
    async fn ladder() {
        let mut run = spawn(None, None);
        let mut at: Vec<Instant> = Vec::new();
        // Past 24 h and a 6 h wait.
        while at.len() < 2 || at[at.len() - 2] - at[0] < 24 * HOUR {
            at.push(run.lookups.recv().await.unwrap());
        }
        // Each wait, with the time from the first failure to the failure it follows.
        let waits: Vec<(Duration, Duration)> = at
            .windows(2)
            .map(|pair| (pair[0] - at[0], pair[1] - pair[0]))
            .collect();
        let first_from = |since: Duration| waits.iter().find(|(s, _)| *s >= since).unwrap().1;
        for (row, waited, want_s) in [
            ("failure 1", waits[0].1, 2),
            ("failure 2", waits[1].1, 4),
            ("from 1 h", first_from(HOUR), 3_600),
            ("from 24 h", first_from(24 * HOUR), 6 * 3_600),
        ] {
            assert!(within(waited, want_s), "{row}: waited {waited:?}");
        }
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
        assert_eq!(open.table.pace_of(&open.url), REQUESTS_PER_MINUTE / 2);

        let mut late = open.beside(net.addr(1), RelayId(8));
        let w = Window {
            t_from: SYNTHETIC_BASE,
            t_to: SYNTHETIC_BASE + 10,
        };
        open.actor.history(w, Class::Paged, SessionId(101), None);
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
            (
                Hostile::Refuse(Mode::Notice(bigbrotr_replay::RATE_NOTICE)),
                true,
            ),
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
        let failed = dial::dial(
            &run.url,
            &Guard::default(),
            &At(net.addr(0).ip()),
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
            (
                "rate limit: slow down",
                false,
                Some(Refusal::Notice(RateWord::Rate)),
            ),
            (
                "RATE exceeded",
                false,
                Some(Refusal::Notice(RateWord::Rate)),
            ),
            (
                "over the Limit",
                false,
                Some(Refusal::Notice(RateWord::Limit)),
            ),
            ("please slow", false, Some(Refusal::Notice(RateWord::Slow))),
            // The words are words of the text, wherever they stand: start values (the soak measures them).
            (
                "event generated",
                false,
                Some(Refusal::Notice(RateWord::Rate)),
            ),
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
            ("Tue, 31 Nov 2026 00:02:00 GMT", None),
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
            end.messages, 3,
            "the EOSE, the NOTICE and the CLOSED, read on the session"
        );
        assert_eq!(run.table.paused(&run.url), None);
        // The next connection: the gap and the live session; no refusal came between.
        assert_eq!(run.open().await.method, Method::Req);
    }

    /// A violating relay gets the violation wait: a relay that sends only wrong signatures ends each live session
    /// `violation` by the 1% rule, and the next connection waits 15 min, then 30 min, then 1 h, ±20%, counted from
    /// the end of the session: the actor counts each violation of the run. `violation_ladder_table` of
    /// crates/core/tests/retry.rs checks every row of the table, up to 24 h. Source of truth: the upgrade times of
    /// the replay relay and the first three rows of the violation table of docs/spec/collect.md#backoff, by hand.
    #[tokio::test(start_paused = true)]
    async fn violation_ladder() {
        const MIN: u64 = 60;
        let net = replay(config(Vec::new(), 0, vec![Hostile::BadSigs { per_s: 1 }])).await;
        let mut run = spawn(Some((&net, 0)), None);
        for (n, want) in [15, 30, 60].into_iter().enumerate() {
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
        let mut relay = accept(&listener).await;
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
        let mut relay = accept(&listener).await;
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
        assert_eq!(first.table.pace_of(&first.url), REQUESTS_PER_MINUTE / 2);
        let t = Instant::now();
        assert!(first.stop(Stop::Clean).await.is_empty());
        assert!(second.stop(Stop::Clean).await.is_empty());
        assert_eq!(Instant::now(), t, "the stop waits for no pause");
        assert_eq!(
            net.counters(0).upgrades.len() + net.counters(1).upgrades.len(),
            2
        );
    }

    /// The rate `NOTICE`s of a flood. Two relays of one host answer their requests with nothing but rate `NOTICE`s, in
    /// the same instant. The first `NOTICE` refuses every request that waits on its socket, the live `REQ` and the
    /// recovery `REQ` together; the rest refuse nothing. So each actor gives one report, and the host gets one pause of
    /// the first wait and one halving of the rate. The flood goes on at the pause end and then the relays answer: no
    /// refusal, no new pause. A stop in a flood gives no refusal. Source of truth: the frames sent, and the start
    /// values of docs/spec/collect.md#backoff, by hand.
    #[tokio::test(start_paused = true)]
    async fn notice_flood() {
        const NOTICE: &str = r#"["NOTICE","rate limit: slow down"]"#;
        let l0 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let l1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut first = spawn_at(Some(l0.local_addr().unwrap()), Some(BASE_MS - 3_600_000));
        let mut second = first.beside(l1.local_addr().unwrap(), RelayId(9));
        let mut relays = [accept(&l0).await, accept(&l1).await];
        assert_eq!(read(&mut relays[0]).await, LIVE_REQ);
        assert!(read(&mut relays[0]).await.starts_with(r#"["REQ","gap","#));
        assert_eq!(read(&mut relays[1]).await, LIVE_REQ);
        for relay in &mut relays {
            flood(relay, &[NOTICE], FLOOD).await;
        }
        let is_refused = |r: &Report| matches!(r, Report::Refused { .. });
        let before = [
            held_until(&mut first, is_refused).await,
            held_until(&mut second, is_refused).await,
        ];
        for (n, reports) in before.iter().enumerate() {
            assert!(
                matches!(
                    reports.last(),
                    Some(Report::Refused {
                        refusal: Refusal::Notice(RateWord::Rate),
                        retry_after_s: None,
                        ..
                    })
                ),
                "relay {n}: {reports:?}"
            );
            assert_eq!(refusals(reports), 1, "relay {n}");
        }
        let pause = first.table.paused(&first.url).unwrap();
        assert_eq!(pause.wait_s, 60);
        assert_eq!(first.table.pace_of(&first.url), REQUESTS_PER_MINUTE / 2);

        // At the pause end, the flood goes on; then each relay ends the stored answer of the live `REQ`.
        let now = first.clock.unix_ms_at(Instant::now());
        tokio::time::advance(Duration::from_millis(
            u64::try_from(pause.until_ms - now).unwrap(),
        ))
        .await;
        for relay in &mut relays {
            flood(relay, &[NOTICE], FLOOD).await;
            relay
                .send(Message::text(r#"["EOSE","live"]"#))
                .await
                .unwrap();
        }
        let live = |r: &Report| matches!(r, Report::SessionOpen(o) if o.method == Method::Live);
        for run in [&mut first, &mut second] {
            let after = held_until(run, live).await;
            assert_eq!(refusals(&after), 0, "{after:?}");
        }
        assert_eq!(first.table.paused(&first.url), None);
        assert_eq!(first.table.pace_of(&first.url), REQUESTS_PER_MINUTE / 2);

        // A stop while a flood comes in.
        for relay in &mut relays {
            flood(relay, &[NOTICE], FLOOD).await;
        }
        for run in [first, second] {
            let rest = run.stop(Stop::Clean).await;
            assert_eq!(refusals(&rest), 0, "{rest:?}");
        }
    }

    /// A `CLOSED rate-limited:` of the recovery `REQ` with the relay's 24 h, repeated without end, and a stray
    /// `EOSE` of the closed recovery between them. The first `CLOSED` ends the recovery `refused` and pauses the
    /// host for 24 h. The rest answer no request: they refuse nothing, and the stray `EOSE`s reset no run of
    /// refusals. Source of truth: the frames sent, by hand.
    #[tokio::test(start_paused = true)]
    async fn closed_flood() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut run = spawn_at(
            Some(listener.local_addr().unwrap()),
            Some(BASE_MS - 3_600_000),
        );
        let mut relay = accept(&listener).await;
        assert_eq!(read(&mut relay).await, LIVE_REQ);
        assert!(read(&mut relay).await.starts_with(r#"["REQ","gap","#));
        relay
            .send(Message::text(r#"["EOSE","live"]"#))
            .await
            .unwrap();
        let live = |r: &Report| matches!(r, Report::SessionOpen(o) if o.method == Method::Live);
        held_until(&mut run, live).await;
        let closed = r#"["CLOSED","gap","rate-limited: slow down","86400000"]"#;
        flood(&mut relay, &[closed, r#"["EOSE","gap"]"#], FLOOD).await;
        // One live event after the flood: its copy comes after every frame of the flood.
        let event = &fixtures::synthetic(1)[0];
        let frame = format!(
            r#"["EVENT","live",{}]"#,
            String::from_utf8(event.to_json()).unwrap()
        );
        relay.send(Message::text(frame)).await.unwrap();
        let reports = held_until(&mut run, |r| matches!(r, Report::Copy { .. })).await;
        assert_eq!(refusals(&reports), 1, "{reports:?}");
        assert!(reports.iter().any(|r| matches!(
            r,
            Report::Refused {
                refusal: Refusal::ClosedRateLimited,
                retry_after_s: Some(86_400),
                ..
            }
        )));
        let ends: Vec<Status> = reports
            .iter()
            .filter_map(|r| match r {
                Report::SessionEnd(e) => Some(e.status),
                _ => None,
            })
            .collect();
        assert_eq!(ends, [Status::Refused], "the recovery");
        let pause = run.table.paused(&run.url).unwrap();
        assert_eq!(pause.wait_s, 86_400, "no stray EOSE reset the run");
        let rest = run.stop(Stop::Clean).await;
        assert_eq!(refusals(&rest), 0);
    }

    const RATE_NOTICE: &str = r#"["NOTICE","rate limit"]"#;
    const CLOSED_LIVE: &str = r#"["CLOSED","live","rate-limited: slow"]"#;
    const GAP_REQ: &str = r#"["REQ","gap","#;

    fn is_closed_refusal(r: &Report) -> bool {
        matches!(
            r,
            Report::Refused {
                refusal: Refusal::ClosedRateLimited,
                ..
            }
        )
    }

    /// A run of refusals ends only after a quiet time (docs/spec/collect.md#backoff). A relay serves each live `REQ`
    /// with its `EOSE` and then closes it with `rate-limited:`: the pauses are 60 s, 120 s, 240 s, … up to 6 h, though
    /// a request succeeded before each refusal. No live `REQ` comes in a pause. After the last pause the relay serves
    /// for the 6 h of that pause less 1 ms and refuses: the run goes on. Then it serves for the whole 6 h, and its
    /// next refusal pauses 60 s: a new run. Source of truth: the frames of a scripted relay and their times, and the
    /// start values of that section, by hand.
    #[tokio::test(start_paused = true)]
    async fn refusal_run_needs_quiet() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut run = spawn_at(Some(listener.local_addr().unwrap()), None);
        let mut relay = accept(&listener).await;
        // The live `REQ` that comes next, answered.
        async fn serve(relay: &mut Ws) {
            while read(relay).await != LIVE_REQ {}
            relay
                .send(Message::text(r#"["EOSE","live"]"#))
                .await
                .unwrap();
        }
        // The refusal of the live subscription, now: the pause that it gives.
        async fn refuse(relay: &mut Ws, run: &mut Run) -> Pause {
            relay.send(Message::text(CLOSED_LIVE)).await.unwrap();
            held_until(run, is_closed_refusal).await;
            run.table.paused(&run.url).unwrap()
        }

        let mut pause = Pause {
            until_ms: BASE_MS,
            wait_s: 0,
        };
        for want in [
            60, 120, 240, 480, 960, 1_920, 3_840, 7_680, 15_360, 21_600, 21_600,
        ] {
            serve(&mut relay).await;
            assert!(run.clock.unix_ms_at(Instant::now()) >= pause.until_ms);
            pause = refuse(&mut relay, &mut run).await;
            assert_eq!(pause.wait_s, want);
        }
        for (short_ms, want) in [(1, 21_600), (0, 60)] {
            serve(&mut relay).await;
            let quiet_ms = pause.until_ms + i64::from(pause.wait_s) * 1_000 - short_ms;
            let left = quiet_ms - run.clock.unix_ms_at(Instant::now());
            let left = Duration::from_millis(u64::try_from(left).unwrap());
            // The relay reads on, so that each ping gets its pong; the recovery `REQ` gets no answer.
            let end = Instant::now() + left;
            while tokio::time::timeout_at(end, read(&mut relay)).await.is_ok() {}
            pause = refuse(&mut relay, &mut run).await;
            assert_eq!(pause.wait_s, want, "{short_ms} ms short of the quiet time");
        }
    }

    /// Moves the paused clock to the end of `pause`, to the millisecond.
    async fn to_the_end(run: &Run, pause: Pause) {
        let now = run.clock.unix_ms_at(Instant::now());
        tokio::time::advance(Duration::from_millis(
            u64::try_from(pause.until_ms - now).unwrap(),
        ))
        .await;
    }

    /// A rate `NOTICE` refuses a request once; its `CLOSED rate-limited:` still counts (docs/spec/collect.md#backoff,
    /// rules 4 and 5). The live `REQ` and the recovery `REQ` wait; one `NOTICE` refuses both, then the `CLOSED` of
    /// each counts again during the pause: 3 refusals for 2 requests, one pause of the first wait, the rate halved
    /// once. Then a stop while the socket waits for the pause end with no subscription: the actor ends at once, with
    /// no refusal and no new session. Source of truth: the frames sent, and the start values of that section, by
    /// hand.
    #[tokio::test(start_paused = true)]
    async fn notice_then_closed() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut run = spawn_at(
            Some(listener.local_addr().unwrap()),
            Some(BASE_MS - 3_600_000),
        );
        let mut relay = accept(&listener).await;
        assert_eq!(read(&mut relay).await, LIVE_REQ);
        assert!(read(&mut relay).await.starts_with(GAP_REQ));
        let gap = run.open().await;
        assert_eq!(gap.method, Method::Req);
        let closed_gap = r#"["CLOSED","gap","rate-limited: slow"]"#;
        flood(&mut relay, &[RATE_NOTICE, CLOSED_LIVE, closed_gap], 1).await;
        let mut reports = held_until(
            &mut run,
            |r| matches!(r, Report::SessionEnd(e) if e.session == gap.session),
        )
        .await;
        reports.push(run.held().await);
        let refusals: Vec<Refusal> = reports
            .iter()
            .filter_map(|r| match r {
                Report::Refused {
                    refusal,
                    retry_after_s: None,
                    ..
                } => Some(*refusal),
                _ => None,
            })
            .collect();
        assert_eq!(
            refusals,
            [
                Refusal::Notice(RateWord::Rate),
                Refusal::ClosedRateLimited,
                Refusal::ClosedRateLimited
            ],
            "{reports:?}"
        );
        let pause = run.table.paused(&run.url).unwrap();
        assert_eq!(pause.wait_s, 60);
        assert_eq!(run.table.pace_of(&run.url), REQUESTS_PER_MINUTE / 2);

        let t = Instant::now();
        let rest = run.stop(Stop::Clean).await;
        assert_eq!(Instant::now(), t, "the stop waits for no pause");
        assert!(
            !rest
                .iter()
                .any(|r| matches!(r, Report::Refused { .. } | Report::SessionOpen(_))),
            "{rest:?}"
        );
    }

    /// The live `REQ` that goes out after a pause is a new request: a rate `NOTICE` refuses it, although a `NOTICE`
    /// refused the one before it. The first `NOTICE` pauses the host; the `CLOSED rate-limited:` of the live `REQ`
    /// comes in the instant the pause ends, so it begins the next pause, doubled, and the actor subscribes again only
    /// at its end. Source of truth: the frames sent, the frames the scripted relay reads and their times, and the
    /// start values of docs/spec/collect.md#backoff, by hand.
    #[tokio::test(start_paused = true)]
    async fn notice_refuses_the_next_live_req() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut run = spawn_at(Some(listener.local_addr().unwrap()), None);
        let mut relay = accept(&listener).await;
        assert_eq!(read(&mut relay).await, LIVE_REQ);
        relay.send(Message::text(RATE_NOTICE)).await.unwrap();
        let first = held_until(&mut run, |r| matches!(r, Report::Refused { .. })).await;
        assert_eq!(refusals(&first), 1);
        let pause = run.table.paused(&run.url).unwrap();
        assert_eq!(pause.wait_s, 60);

        to_the_end(&run, pause).await;
        relay.send(Message::text(CLOSED_LIVE)).await.unwrap();
        let closed = held_until(&mut run, is_closed_refusal).await;
        assert_eq!(refusals(&closed), 1, "{closed:?}");
        let next = run.table.paused(&run.url).unwrap();
        assert_eq!(next.wait_s, 120);
        assert_eq!(run.table.pace_of(&run.url), REQUESTS_PER_MINUTE / 4);

        assert_eq!(read(&mut relay).await, LIVE_REQ);
        assert!(run.clock.unix_ms_at(Instant::now()) >= next.until_ms);
        flood(
            &mut relay,
            &[RATE_NOTICE, RATE_NOTICE, r#"["EOSE","live"]"#],
            1,
        )
        .await;
        let live = |r: &Report| matches!(r, Report::SessionOpen(o) if o.method == Method::Live);
        let after = held_until(&mut run, live).await;
        assert_eq!(refusals(&after), 1, "{after:?}");
    }

    /// The recovery `REQ` that goes out after a pause is a new request: a rate `NOTICE` refuses it, although a
    /// `NOTICE` refused the one before it. The live `REQ` has its `EOSE` first, so only the recovery `REQ` waits.
    /// Source of truth: the frames sent and the frames the scripted relay reads, by hand.
    #[tokio::test(start_paused = true)]
    async fn notice_refuses_the_next_recovery() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut run = spawn_at(
            Some(listener.local_addr().unwrap()),
            Some(BASE_MS - 3_600_000),
        );
        let mut relay = accept(&listener).await;
        assert_eq!(read(&mut relay).await, LIVE_REQ);
        assert!(read(&mut relay).await.starts_with(GAP_REQ));
        flood(&mut relay, &[RATE_NOTICE, CLOSED_LIVE], 1).await;
        let first = held_until(&mut run, is_closed_refusal).await;
        assert_eq!(refusals(&first), 2, "{first:?}");
        let pause = run.table.paused(&run.url).unwrap();

        assert_eq!(read(&mut relay).await, LIVE_REQ);
        // The first recovery got no answer: it closes, and the next one has its own subscription id.
        assert_eq!(read(&mut relay).await, r#"["CLOSE","gap"]"#);
        assert!(read(&mut relay).await.starts_with(r#"["REQ","gap-1","#));
        assert!(run.clock.unix_ms_at(Instant::now()) >= pause.until_ms);
        let req = |r: &Report| matches!(r, Report::SessionOpen(o) if o.method == Method::Req);
        let Some(Report::SessionOpen(gap)) = held_until(&mut run, req).await.pop() else {
            unreachable!()
        };
        flood(
            &mut relay,
            &[r#"["EOSE","live"]"#, RATE_NOTICE, r#"["EOSE","gap-1"]"#],
            1,
        )
        .await;
        let after = held_until(
            &mut run,
            |r| matches!(r, Report::SessionEnd(e) if e.session == gap.session),
        )
        .await;
        assert!(
            after
                .iter()
                .any(|r| matches!(r, Report::SessionOpen(o) if o.method == Method::Live)),
            "the live REQ had its EOSE before the NOTICE: {after:?}"
        );
        assert_eq!(refusals(&after), 1, "{after:?}");
    }

    /// No live `REQ` goes out during a pause of the host (docs/spec/collect.md#backoff, rule 2). A pause that begins
    /// while the socket opens: the live `REQ` goes out at its end. A pause that begins while the relay sends events
    /// before its `EOSE`: the subscription stays open, and at the `EOSE` the live session starts with no new request,
    /// in the pause or after it. Source of truth: the frames the scripted relay reads, and their times.
    #[tokio::test(start_paused = true)]
    async fn paused_live_asks_nothing() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut run = spawn_at(Some(listener.local_addr().unwrap()), None);
        let (tcp, _) = listener.accept().await.unwrap();
        tcp.set_nodelay(true).unwrap();
        // Another relay of the host is refused while this socket opens.
        let pause = run.table.refused(&run.url, Refusal::Http(429), None, 0);
        let mut relay = tokio_tungstenite::accept_async(tcp).await.unwrap();
        assert_eq!(read(&mut relay).await, LIVE_REQ);
        assert!(run.clock.unix_ms_at(Instant::now()) >= pause.until_ms);

        let event = &fixtures::synthetic(1)[0];
        let frame = format!(
            r#"["EVENT","live",{}]"#,
            String::from_utf8(event.to_json()).unwrap()
        );
        relay.send(Message::text(frame)).await.unwrap();
        let early = match run.held().await {
            Report::SessionOpen(o) => o,
            other => panic!("want the early req session, got {other:?}"),
        };
        assert_eq!(early.method, Method::Req);
        // Another relay of the host is refused again before the `EOSE`: the second pause of the run.
        let again = run.table.refused(&run.url, Refusal::Http(429), None, 0);
        assert_eq!(again.wait_s, 120);
        relay
            .send(Message::text(r#"["EOSE","live"]"#))
            .await
            .unwrap();
        let reports = held_until(
            &mut run,
            |r| matches!(r, Report::SessionOpen(o) if o.method == Method::Live),
        )
        .await;
        let end = reports.iter().find_map(|r| match r {
            Report::SessionEnd(end) => Some(end),
            _ => None,
        });
        let end = end.expect("the end of the early session");
        assert_eq!(
            (end.session, end.status),
            (early.session, Status::Interrupted)
        );
        // The pause, and as long again.
        let quiet = Duration::from_secs(2 * u64::from(again.wait_s));
        let asked = tokio::time::timeout(quiet, read(&mut relay)).await;
        assert!(asked.is_err(), "{asked:?}");
    }

    /// A rate `NOTICE` that refuses a history request leaves the subscription of the request open on the relay: the
    /// walk ends `refused` and sends its `CLOSE`. Source of truth: the `CLOSE`s that the replay relay counts.
    #[tokio::test(start_paused = true)]
    async fn history_notice_closes() {
        let net = replay(config(
            fixtures::synthetic(10),
            0,
            vec![Hostile::Refuse(Mode::Notice(bigbrotr_replay::RATE_NOTICE))],
        ))
        .await;
        let mut run = spawn(Some((&net, 0)), None);
        // The live `REQ` gets its `NOTICE` first; the walk starts after that pause.
        assert!(matches!(refusal(&mut run).await, Report::Refused { .. }));
        let pause = run.table.paused(&run.url).unwrap();
        let now = run.clock.unix_ms_at(Instant::now());
        tokio::time::advance(Duration::from_millis(
            u64::try_from(pause.until_ms - now).unwrap(),
        ))
        .await;
        let w = Window {
            t_from: SYNTHETIC_BASE,
            t_to: SYNTHETIC_BASE + 10,
        };
        run.actor.history(w, Class::Paged, SessionId(101), None);
        let end = loop {
            if let Report::SessionEnd(e) = run.next().await
                && e.session == SessionId(101)
            {
                break e;
            }
        };
        assert_eq!(end.status, Status::Refused);
        assert_eq!(
            net.counters(0).requests.len(),
            2,
            "the live REQ and one page"
        );
        // The `CLOSE` left before the row of the walk; the relay reads it in a few turns of the runtime.
        for _ in 0..1_000 {
            if net.counters(0).closes > 0 {
                break;
            }
            turn().await;
        }
        assert_eq!(net.counters(0).closes, 1);
    }
}
