//! Property: the actor reports every live session with its true start, end and status, one case per v0.1 row of the
//! table of docs/spec/collect.md#live; the 1% rule of docs/spec/collect.md#verification; a message above the
//! message limit is a named gap (docs/spec/config.md#event-size).
//! Source of truth: the replay server, its own code and not the actor's: the requests and pings it counts, the time
//! of each, the events it pushes; and the rules of the spec, written here by hand.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

// The tests sit in `mod actor` so that their names are `actor::<name>`, the names of the issue.
mod actor {
    use std::collections::HashSet;
    use std::time::Duration;

    use bigbrotr_core::session::Status;
    use bigbrotr_core::{Event, EventId, Method, RelayId, Window};
    use bigbrotr_net::actor::{Report, SessionEnd};
    use bigbrotr_replay::{Filter, Hostile, fixtures};

    use crate::common::actor::{LIMITS, config, replay, spawn, unix_s};

    fn live_filter() -> Filter {
        Filter {
            limit: Some(0),
            ..Filter::default()
        }
    }

    fn copies(reports: &[Report]) -> Vec<(EventId, Method, u64)> {
        reports
            .iter()
            .filter_map(|r| match r {
                Report::Copy(a) => Some((a.event().id, a.method(), a.session().0)),
                _ => None,
            })
            .collect()
    }

    /// Row "`EOSE` arrives": the live session starts at the reception of `EOSE`, which on the paused clock is the
    /// instant the relay got the `REQ`. Row "a `NOTICE` of the refused class": v0.1 has no host pause, so the session
    /// stays open and is read. Row "clean stop": the session ends `ok` at the stop.
    #[tokio::test(start_paused = true)]
    #[cfg_attr(not(feature = "test-dial"), ignore = "needs the feature test-dial")]
    async fn session_starts_at_eose() {
        let corpus = fixtures::synthetic(8);
        let net = replay(config(corpus[..3].to_vec(), 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);

        let open = run.open().await;
        let counters = net.counters(0);
        assert_eq!(counters.reqs.len(), 1);
        assert_eq!(counters.reqs[0].sub, "live");
        assert_eq!(counters.reqs[0].filters, [live_filter()]);
        assert_eq!(counters.eoses, 1);
        assert_eq!(open.method, Method::Live);
        assert_eq!(open.relay, RelayId(7));
        assert_eq!(open.filter, r#"{"limit":0,"start":"eose"}"#);
        // At the reception of `EOSE`, so not before the relay read the `REQ`.
        assert!(open.started_ms >= run.clock.unix_ms_at(counters.requests[0]));

        // `limit:0`: none of the stored events; the pushed ones, each once, as live copies of the session.
        for e in &corpus[3..6] {
            net.publish(0, e.clone());
        }
        net.notice(0, "rate limit: slow down");
        for e in &corpus[6..] {
            net.publish(0, e.clone());
        }
        let mut got = Vec::new();
        for _ in 3..8 {
            match run.next().await {
                Report::Copy(a) => {
                    assert!(a.recv_ms() >= open.started_ms);
                    got.push((a.event().id, a.method(), a.session().0));
                }
                other => panic!("the NOTICE ended nothing: {other:?}"),
            }
        }
        let pushed: Vec<_> = corpus[3..]
            .iter()
            .map(|e| (e.id, Method::Live, open.session.0))
            .collect();
        assert_eq!(got, pushed);

        let stopped_at = run.clock.unix_ms_at(tokio::time::Instant::now());
        let rest = run.stop().await;
        let [Report::SessionEnd(end)] = rest.as_slice() else {
            panic!("want one session end: {rest:?}");
        };
        assert_eq!(end.session, open.session);
        assert_eq!(end.status, Status::Ok);
        assert_eq!(
            (end.started_ms, end.ended_ms),
            (open.started_ms, stopped_at)
        );
        assert_eq!(end.found, 5);
        // Five events and the NOTICE.
        assert_eq!(end.messages, 6);
        assert!(end.rejected.is_empty());
    }

    /// Row "events arrive before `EOSE`": a relay that ignores `limit:0` (`Huge` answers each `REQ` with one valid
    /// event first). Those copies are `req` copies of their own session; the subscription is replaced with
    /// `since` = now, and the live session starts at the `EOSE` of the replacement.
    #[tokio::test(start_paused = true)]
    #[cfg_attr(not(feature = "test-dial"), ignore = "needs the feature test-dial")]
    async fn events_before_eose_are_req_copies() {
        let net = replay(config(Vec::new(), 0, vec![Hostile::Huge { bytes: 2_000 }])).await;
        let mut run = spawn(Some((&net, 0)), None);

        let early = run.open().await;
        assert_eq!(early.method, Method::Req);
        assert_eq!(early.filter, r#"{"limit":0}"#);
        let (before, end) = run.until_end().await;
        let got = copies(&before);
        assert_eq!(got.len(), 2, "{before:?}");
        assert!(
            got.iter()
                .all(|(_, m, s)| *m == Method::Req && *s == early.session.0)
        );
        assert_eq!(end.session, early.session);
        assert_eq!(end.status, Status::Interrupted);
        assert_eq!(end.found, 2);
        // A `req` session at v0.1 runs no spot check: it covers nothing.
        assert_eq!(end.window, Window { t_from: 0, t_to: 0 });

        let live = run.open().await;
        let counters = net.counters(0);
        assert_eq!(counters.reqs.len(), 2);
        assert!(counters.reqs.iter().all(|r| r.sub == "live"));
        assert_eq!(counters.reqs[0].filters, [live_filter()]);
        // `since` = now: the time of the first `EOSE`, between the two requests that the relay read.
        let now_s = counters.reqs[1].filters[0].since.unwrap();
        assert!(unix_s(run.clock.unix_ms_at(counters.requests[0])) <= now_s);
        assert!(now_s <= unix_s(run.clock.unix_ms_at(counters.requests[1])));
        let replaced = Filter {
            since: Some(now_s),
            ..live_filter()
        };
        assert_eq!(counters.reqs[1].filters, [replaced]);
        assert_eq!(live.method, Method::Live);
        assert_eq!(
            live.filter,
            format!(r#"{{"since":{now_s},"limit":0,"start":"since"}}"#)
        );
        assert_eq!(live.started_ms, end.ended_ms);
        assert!(live.started_ms >= run.clock.unix_ms_at(counters.requests[1]));
    }

    /// A live session that the relay ends with `CLOSED` and `text`.
    async fn closed(
        text: &str,
    ) -> (
        SessionEnd,
        bigbrotr_replay::Handle,
        crate::common::actor::Run,
    ) {
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);
        let open = run.open().await;
        net.closed(0, text);
        let end = run.end().await;
        assert_eq!(end.session, open.session);
        assert_eq!(end.method, Method::Live);
        assert_eq!(end.started_ms, open.started_ms);
        assert_eq!(
            end.ended_ms,
            run.clock.unix_ms_at(tokio::time::Instant::now())
        );
        (end, net, run)
    }

    /// Rows "`CLOSED` with `auth-required:` or `restricted:`", "`CLOSED` with `rate-limited:`", "other `CLOSED`,
    /// socket closed": the status of each, and what follows. A relay that refuses reads (no AUTH before v0.5) and
    /// any other `CLOSED` cost the socket: a new connection on the failure ladder. `rate-limited:` keeps the socket
    /// and subscribes again after the larger of 60 s and the relay's value (±20%), with the recovery `REQ`.
    #[tokio::test(start_paused = true)]
    #[cfg_attr(not(feature = "test-dial"), ignore = "needs the feature test-dial")]
    async fn closed_prefix_sets_status() {
        for (text, status) in [
            ("auth-required: sign in", Status::RefusedAuth),
            ("restricted: members only", Status::RefusedAuth),
            ("error: shutting down", Status::Interrupted),
            ("", Status::Interrupted),
        ] {
            let (end, net, mut run) = closed(text).await;
            assert_eq!(end.status, status, "{text}");
            // The next connection asks the gap and opens a new live session: two upgrades.
            let gap = run.open().await;
            let again = run.open().await;
            assert_eq!(
                (gap.method, again.method),
                (Method::Req, Method::Live),
                "{text}"
            );
            assert_eq!(net.counters(0).upgrades.len(), 2, "{text}");
        }

        let (end, net, mut run) = closed("rate-limited: slow down").await;
        assert_eq!(end.status, Status::Refused);
        let gap = run.open().await;
        let live = run.open().await;
        let c = net.counters(0);
        assert_eq!(c.upgrades.len(), 1, "the socket stays");
        let subs: Vec<&str> = c.reqs.iter().map(|r| r.sub.as_str()).collect();
        assert_eq!(subs, ["live", "live", "gap"]);
        let waited = c.requests[1] - c.requests[0];
        assert!(
            (Duration::from_secs(48)..=Duration::from_secs(72)).contains(&waited),
            "{waited:?}"
        );
        assert_eq!(gap.method, Method::Req);
        assert_eq!(live.method, Method::Live);

        // Row "socket closed": the relay goes away.
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);
        let open = run.open().await;
        net.kill(0).await;
        let end = run.end().await;
        assert_eq!(end.session, open.session);
        assert_eq!(end.status, Status::Interrupted);
        assert_eq!(
            end.ended_ms,
            run.clock.unix_ms_at(tokio::time::Instant::now())
        );
    }

    /// `n` copies in a live session, the ones at the 1-based positions of `bad` invalid: alternately a broken
    /// signature and an id that is not the hash of the event.
    fn events(n: usize, bad: &[usize]) -> (Vec<Event>, HashSet<EventId>) {
        let mut out = fixtures::synthetic(n);
        let mut ids = HashSet::new();
        for (k, at) in bad.iter().enumerate() {
            let e = &mut out[at - 1];
            if k % 2 == 0 {
                e.sig[0] ^= 1;
            } else {
                e.content.push('!');
            }
            ids.insert(e.id);
        }
        (out, ids)
    }

    /// The 1% rule: a session ends `violation` when bad ids and signatures are more than 1% of its copies and at
    /// least 10. 9 bad of 100 and 10 bad of 1,000 keep the session; 11 bad of 1,000 end it at the first copy where
    /// the rule holds; no
    /// bad copy is admitted; the relay waits the violation wait (15 min ± 20%) before the next connection.
    #[tokio::test(start_paused = true)]
    #[cfg_attr(not(feature = "test-dial"), ignore = "needs the feature test-dial")]
    async fn one_percent_rule() {
        // 9 bad of 100: under 10. 10 bad at the end of 1,000: 1%, not more than 1%, at every copy.
        for (n, bad) in [
            (100, (1..=9).map(|k| k * 11).collect::<Vec<usize>>()),
            (1_000, (991..=1_000).collect()),
        ] {
            let net = replay(config(Vec::new(), 1, Vec::new())).await;
            let mut run = spawn(Some((&net, 0)), None);
            let open = run.open().await;
            let (sent, bad_ids) = events(n, &bad);
            for e in &sent {
                net.publish(0, e.clone());
            }
            let good = n - bad.len();
            let mut got = Vec::new();
            while got.len() < good {
                match run.next().await {
                    Report::Copy(a) => got.push(a.event().id),
                    other => panic!("{} bad of {n} ended nothing: {other:?}", bad.len()),
                }
            }
            assert!(got.iter().all(|id| !bad_ids.contains(id)));
            let rest = run.stop().await;
            let [Report::SessionEnd(end)] = rest.as_slice() else {
                panic!("{rest:?}");
            };
            assert_eq!((end.session, end.status), (open.session, Status::Ok));
            assert_eq!(end.found, u64::try_from(good).unwrap());
            let invalid =
                end.rejected.get("bad_sig").unwrap() + end.rejected.get("bad_id").unwrap();
            assert_eq!(usize::try_from(invalid).unwrap(), bad.len());
        }

        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);
        let open = run.open().await;
        let bad: Vec<usize> = (1..=11).map(|k| k * 90).collect();
        let (sent, bad_ids) = events(1_000, &bad);
        for e in &sent {
            net.publish(0, e.clone());
        }
        // The first copy at which bad > 1% of the copies received and bad ≥ 10.
        let stop = (1..=1_000)
            .find(|&k| {
                let b = bad.iter().filter(|&&p| p <= k).count();
                b >= 10 && b * 100 > k
            })
            .unwrap();
        let bad_seen = bad.iter().filter(|&&p| p <= stop).count();
        let (before, end) = run.until_end().await;
        let got = copies(&before);
        assert_eq!(got.len(), stop - bad_seen);
        assert!(got.iter().all(|(id, _, _)| !bad_ids.contains(id)));
        assert_eq!((end.session, end.status), (open.session, Status::Violation));
        assert_eq!(u64::try_from(stop).unwrap(), end.messages);
        let rejected: u32 = end.rejected.values().sum();
        assert_eq!(usize::try_from(rejected).unwrap(), bad_seen);

        let gap = run.open().await;
        assert_eq!(gap.method, Method::Req);
        let ups = net.counters(0).upgrades;
        assert_eq!(ups.len(), 2);
        let waited = ups[1] - ups[0];
        assert!(
            (Duration::from_secs(720)..=Duration::from_secs(1_080)).contains(&waited),
            "{waited:?}"
        );
    }

    /// A message of `max_event_size` + 1 KiB + 1 byte closes the request with a message-limit gap in the session,
    /// counts no `too_large`, and the actor connects again. At the limit itself the message is read, and its event,
    /// above `max_event_size`, is a `too_large` copy.
    #[tokio::test(start_paused = true)]
    #[cfg_attr(not(feature = "test-dial"), ignore = "needs the feature test-dial")]
    async fn message_over_limit_is_a_gap() {
        let limit = LIMITS.message();
        let net = replay(config(
            Vec::new(),
            0,
            vec![Hostile::Huge { bytes: limit + 1 }],
        ))
        .await;
        let mut run = spawn(Some((&net, 0)), None);
        let open = run.open().await;
        assert_eq!(open.method, Method::Live);
        let end = run.end().await;
        assert_eq!(end.session, open.session);
        assert_eq!(end.status, Status::Interrupted);
        assert_eq!(end.filter, r#"{"limit":0,"gap":"message_limit"}"#);
        // The request ended before its live session started: the row covers nothing.
        assert_eq!(end.started_ms, end.ended_ms);
        assert!(end.rejected.is_empty(), "{:?}", end.rejected);
        let again = run.open().await;
        assert_eq!(again.method, Method::Live);
        assert_eq!(net.counters(0).upgrades.len(), 2);

        let net = replay(config(Vec::new(), 0, vec![Hostile::Huge { bytes: limit }])).await;
        let mut run = spawn(Some((&net, 0)), None);
        let early = run.open().await;
        assert_eq!(early.method, Method::Req);
        let (before, end) = run.until_end().await;
        assert!(copies(&before).is_empty());
        assert_eq!(end.session, early.session);
        assert_eq!(end.rejected.get("too_large:1"), Some(&2));
        assert!(!end.filter.contains("gap"));
    }
}
