//! Property: keepalive and recovery of a live subscription (docs/spec/collect.md#live). A socket whose relay misses
//! two pongs closes, and its session covers only the time a frame proved the relay there; a live subscription that
//! comes back asks its gap with one `REQ` from the end of the previous live session − 120 s to the request time.
//! Source of truth: the replay server's counts of pings, upgrades and requests, with the time of each.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

mod live {
    use std::time::Duration;

    use bigbrotr_core::session::Status;
    use bigbrotr_core::{Method, Window};
    use bigbrotr_net::actor::Report;
    use bigbrotr_replay::{Filter, Hostile, fixtures};
    use tokio::time::Instant;

    use crate::common::actor::{BASE_MS, config, replay, spawn, unix_s};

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
                Report::Copy(a) if a.session() == gap.session => {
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
}
