//! Property: keepalive and recovery of a live subscription (docs/spec/collect.md#live). A socket whose relay misses
//! two pongs closes, and its session covers only the time a frame proved the relay there; a live subscription that
//! comes back asks its gap with one `REQ` from the end of the previous live session − 120 s to the request time.
//! Source of truth: the replay server's counts of pings, upgrades and requests, with the time of each; for an order
//! of messages that the replay server cannot send, the frames of a relay scripted in the test, in the NIP-01 form
//! written here by hand.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

mod live {
    use std::time::Duration;

    use bigbrotr_core::session::Status;
    use bigbrotr_core::{Method, Window};
    use bigbrotr_net::actor::Report;
    use bigbrotr_replay::{Filter, Hostile, fixtures};
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::Instant;
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::Message;

    use crate::common::actor::{BASE_MS, config, replay, spawn, spawn_at, unix_s};

    /// The next text frame that the scripted relay reads; a ping gets its pong from the WebSocket layer.
    async fn read(relay: &mut WebSocketStream<TcpStream>) -> String {
        loop {
            match relay.next().await.unwrap().unwrap() {
                Message::Text(t) => return t.as_str().to_owned(),
                Message::Ping(_) => {}
                other => panic!("want a text frame, got {other:?}"),
            }
        }
    }

    async fn write(relay: &mut WebSocketStream<TcpStream>, text: &str) {
        relay.send(Message::text(text)).await.unwrap();
    }

    /// Pings go out every 60 s; a relay that answers none loses the socket at the third ping time (two missed
    /// pongs), the session ends `interrupted` at its last frame, and the actor connects again. A relay that answers
    /// keeps its session.
    #[tokio::test(start_paused = true)]
    async fn keepalive() {
        let net = replay(config(Vec::new(), 0, vec![Hostile::NoPong])).await;
        let mut run = spawn(Some((&net, 0)), None);
        let open = run.open().await;
        let opened = Instant::now();
        let end = run.end().await;
        // Pings at 60 s and 120 s got no pong: the socket closes at the third ping time.
        assert_eq!(Instant::now() - opened, Duration::from_secs(180));
        // On the paused clock the relay may read the second ping only after the close (the clock moves while a
        // socket read waits): the count of the relay proves the pings go out, the time proves two were missed.
        assert!(net.counters(0).pings >= 1);
        assert_eq!(end.session, open.session);
        assert_eq!(end.status, Status::Interrupted);
        // No frame after `EOSE`: the session covers nothing.
        assert_eq!(end.ended_ms, open.started_ms);
        let gap = run.open().await;
        assert_eq!(gap.method, Method::Req);
        assert_eq!(net.counters(0).upgrades.len(), 2);

        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);
        run.open().await;
        // Ten ping times: 60 s to 600 s.
        let quiet = tokio::time::timeout(Duration::from_secs(630), run.reports.recv()).await;
        assert!(quiet.is_err(), "no report in 10 min: {quiet:?}");
        assert_eq!(net.counters(0).pings, 10);
        assert_eq!(net.counters(0).upgrades.len(), 1);
    }

    /// After a live session ends (the relay restarts), the next live subscription comes with one recovery `REQ`:
    /// `since` = the end of the session − 120 s, `until` = the time of the request. Its copies are `req` copies of
    /// their own session, which covers nothing at v0.1 (no spot check). After a restart of collect the gap starts
    /// at the `gap_from_ms` it gets (W).
    #[tokio::test(start_paused = true)]
    async fn recovery_from_gap() {
        // Events of the gap: `created_at` in the minute before the session ends (`BASE_MS`).
        let corpus = fixtures::synthetic(4);
        let net = replay(config(corpus.clone(), 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);
        run.open().await;
        net.kill(0).await;
        let end = run.end().await;
        assert_eq!(end.method, Method::Live);
        net.restart(0).await.unwrap();

        let gap = run.open().await;
        assert_eq!(gap.method, Method::Req);
        let mut got = Vec::new();
        let gap_end = loop {
            match run.next().await {
                Report::Copy { copy: a, .. } if a.session() == gap.session => {
                    assert_eq!(a.method(), Method::Req);
                    got.push(a.event().id);
                }
                Report::SessionEnd(e) if e.session == gap.session => break e,
                Report::SessionOpen(o) => assert_eq!(o.method, Method::Live),
                other => panic!("{other:?}"),
            }
        };
        // The relay read both requests of the new connection before it answered them.
        let c = net.counters(0);
        let subs: Vec<&str> = c.reqs.iter().map(|r| r.sub.as_str()).collect();
        assert_eq!(subs, ["live", "live", "gap"]);
        let since = unix_s(end.ended_ms) - 120;
        let until = c.reqs[2].filters[0].until.unwrap();
        let want = Filter {
            since: Some(since),
            until: Some(until),
            ..Filter::default()
        };
        assert_eq!(c.reqs[2].filters, [want]);
        // `until` is the time of the request: the session row says so, and it lies between the end of the session
        // and the time the relay read the request.
        assert_eq!(until, unix_s(gap.started_ms));
        assert!(unix_s(end.ended_ms) <= until);
        assert!(until <= unix_s(run.clock.unix_ms_at(c.requests[2])));
        assert_eq!(
            gap.filter,
            format!(r#"{{"since":{since},"until":{until}}}"#)
        );
        got.sort_unstable();
        let mut want: Vec<_> = corpus.iter().map(|e| e.id).collect();
        want.sort_unstable();
        assert_eq!(got, want);
        assert_eq!(gap_end.status, Status::Interrupted);
        assert_eq!(
            gap_end.window,
            Window {
                t_from: until + 1,
                t_to: until + 1
            }
        );

        // After a restart of collect: the first subscription asks from W − 120 s.
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let w = BASE_MS - 3_600_000;
        let mut run = spawn(Some((&net, 0)), Some(w));
        let gap = run.open().await;
        assert_eq!(gap.method, Method::Req);
        let (_, gap_end) = run.until_end().await;
        assert_eq!(gap_end.session, gap.session);
        let c = net.counters(0);
        assert_eq!(c.reqs[1].sub, "gap");
        assert_eq!(c.reqs[1].filters[0].since, Some(unix_s(w) - 120));
        assert_eq!(c.reqs[1].filters[0].until, Some(unix_s(BASE_MS)));
    }

    /// A live session that the relay refuses while the recovery `REQ` is still open leaves a gap of its own: after
    /// the pause the actor asks it, from the end of that session − 120 s, though the older recovery got its `EOSE`
    /// in between (docs/spec/collect.md#live, row `rate-limited:`). The replay server answers each `REQ` whole, under
    /// one lock, so it cannot put a `CLOSED` between the two answers: a relay scripted here sends this order, and
    /// the clock is held while the actor reads each frame. Then the relay goes silent: the socket ends at its last
    /// frame, which can come before the new recovery started, and that session ends at its start, never before it.
    #[tokio::test(start_paused = true)]
    async fn refused_live_during_recovery() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let w = BASE_MS - 3_600_000;
        let mut run = spawn_at(Some(listener.local_addr().unwrap()), Some(w));
        let (tcp, _) = listener.accept().await.unwrap();
        // Each frame leaves at once, with no wait for the ack of the one before (Nagle), as the replay server does.
        tcp.set_nodelay(true).unwrap();
        let mut relay = tokio_tungstenite::accept_async(tcp).await.unwrap();

        // The live `REQ`, and the recovery from W − 120 s to the request time.
        assert_eq!(read(&mut relay).await, r#"["REQ","live",{"limit":0}]"#);
        let asked = read(&mut relay).await;
        let Report::SessionOpen(first) = run.held().await else {
            panic!("want the recovery session");
        };
        assert_eq!(first.method, Method::Req);
        let until = unix_s(first.started_ms);
        let since = unix_s(w) - 120;
        assert_eq!(
            asked,
            format!(r#"["REQ","gap",{{"since":{since},"until":{until}}}]"#)
        );

        write(&mut relay, r#"["EOSE","live"]"#).await;
        let Report::SessionOpen(live) = run.held().await else {
            panic!("want the live session");
        };
        assert_eq!(live.method, Method::Live);
        tokio::time::advance(Duration::from_secs(10)).await;
        write(&mut relay, r#"["CLOSED","live","rate-limited: slow down"]"#).await;
        let Report::SessionEnd(refused) = run.held().await else {
            panic!("want the end of the live session");
        };
        assert_eq!(
            (refused.session, refused.status),
            (live.session, Status::Refused)
        );
        let t3 = unix_s(refused.ended_ms);
        assert!(
            t3 > until,
            "the live session ended after the recovery request"
        );
        write(&mut relay, r#"["EOSE","gap"]"#).await;
        let Report::SessionEnd(first_end) = run.held().await else {
            panic!("want the end of the recovery session");
        };
        assert_eq!(first_end.session, first.session);
        assert_eq!(read(&mut relay).await, r#"["CLOSE","gap"]"#);

        // After the pause: the live `REQ` and the recovery of the refused session.
        assert_eq!(read(&mut relay).await, r#"["REQ","live",{"limit":0}]"#);
        let asked = tokio::time::timeout(Duration::from_secs(30), read(&mut relay))
            .await
            .expect("no recovery REQ for the refused live session");
        let Report::SessionOpen(second) = run.held().await else {
            panic!("want the second recovery session");
        };
        assert_eq!(second.method, Method::Req);
        let until = unix_s(second.started_ms);
        assert!(t3 <= until);
        assert_eq!(
            asked,
            format!(r#"["REQ","gap",{{"since":{},"until":{until}}}]"#, t3 - 120)
        );

        // The relay reads nothing more, so it sends no pong: two missed pongs end the socket at its last frame.
        let second_end = run.end().await;
        assert_eq!(second_end.session, second.session);
        assert_eq!(second_end.status, Status::Interrupted);
        assert_eq!(second_end.ended_ms, second.started_ms);
    }
}
