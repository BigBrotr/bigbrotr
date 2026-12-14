//! Property: the actor reports every live session with its true start, end and status, one case per v0.1 row of the
//! table of docs/spec/collect.md#live; the 1% rule of docs/spec/collect.md#verification; a message above the
//! message limit is a named gap (docs/spec/config.md#event-size); each copy holds the byte permit of its message
//! (docs/spec/flow.md#permits); the history queue asks one request at a time (docs/spec/collect.md#req-walk, rule 5),
//! and a body fetch asks at most 500 ids per filter, each under the host ceiling (docs/spec/collect.md#limits).
//! Source of truth: the replay server, its own code and not the actor's: the requests and pings it counts, the time
//! of each, the events it pushes; and the rules of the spec, written here by hand.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

// The tests sit in `mod actor` so that their names are `actor::<name>`, the names of the issue.
mod actor {
    use std::collections::HashSet;
    use std::time::Duration;

    use tokio::time::Instant;

    use bigbrotr_core::permit::PoolKind;
    use bigbrotr_core::session::Status;
    use bigbrotr_core::{
        Access, Class, Event, EventId, Kind, Method, PubKey, RelayId, SessionId, Window,
    };
    use bigbrotr_net::actor::{Limits, Report, SessionEnd, Stop};
    use bigbrotr_net::addr::REQUESTS_PER_MINUTE;
    use bigbrotr_replay::{Filter, Hostile, fixtures};

    use crate::common::actor::{config, limits, replay, spawn, spawn_limits, spawn_wss, unix_s};
    use crate::common::tls::{self, Front};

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
                Report::Copy { copy: a, .. } => Some((a.event().id, a.method(), a.session().0)),
                _ => None,
            })
            .collect()
    }

    /// Row "`EOSE` arrives": the live session starts at the reception of `EOSE`, which on the paused clock is the
    /// instant the relay got the `REQ`. Row "a `NOTICE` of the refused class": v0.1 has no host pause, so the session
    /// stays open and is read. `stop`: the session ends `interrupted` at the stop, the last instant read.
    #[tokio::test(start_paused = true)]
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
                Report::Copy { copy: a, .. } => {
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
        let rest = run.stop(Stop::Clean).await;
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
                    Report::Copy { copy: a, .. } => got.push(a.event().id),
                    other => panic!("{} bad of {n} ended nothing: {other:?}", bad.len()),
                }
            }
            assert!(got.iter().all(|id| !bad_ids.contains(id)));
            let rest = run.stop(Stop::Clean).await;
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

    /// A message of `max_event_size` + 1 KiB + 1 byte is a message-limit gap of its session, counts no `too_large`,
    /// and costs no new connection. `Huge` sends one before the answer to each `REQ`, so it is an early event: the
    /// early `req` session holds the gap, and the live session starts at the `EOSE` of the subscription with `since`,
    /// on the same socket. The early session counts each dropped message once and each of its bytes, beside its two
    /// `EOSE`s (docs/spec/collect.md#sessions: the cost of the session). At the limit itself the message is read, and
    /// its event, above `max_event_size`, is a `too_large` copy.
    #[tokio::test(start_paused = true)]
    async fn message_over_limit_is_a_gap() {
        let limit = limits().message_max;
        let net = replay(config(
            Vec::new(),
            0,
            vec![Hostile::Huge { bytes: limit + 1 }],
        ))
        .await;
        let mut run = spawn(Some((&net, 0)), None);
        let early = run.open().await;
        assert_eq!(early.method, Method::Req);
        let end = run.end().await;
        assert_eq!(end.session, early.session);
        assert_eq!(end.status, Status::Interrupted);
        assert_eq!(end.filter, r#"{"limit":0,"gap":"message_limit"}"#);
        assert!(end.rejected.is_empty(), "{:?}", end.rejected);
        let eose = br#"["EOSE","live"]"#.len();
        assert_eq!(
            (end.found, end.messages, end.bytes),
            (0, 4, u64::try_from(2 * (limit + 1) + 2 * eose).unwrap())
        );
        let live = run.open().await;
        assert_eq!(live.method, Method::Live);
        assert!(
            live.filter.ends_with(r#","limit":0,"start":"since"}"#),
            "{}",
            live.filter
        );
        let counters = net.counters(0);
        assert_eq!(counters.upgrades.len(), 1);
        assert_eq!(counters.reqs.len(), 2);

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

    /// An event of 612,000 B of content, above the message limit of the start values: the size that
    /// wss://relay.ditto.pub sent live (#1230). Its id and signature are never read.
    fn huge_event(created_at: u64) -> Event {
        Event {
            id: EventId([0xee; 32]),
            pubkey: PubKey([1; 32]),
            created_at,
            kind: Kind(1059),
            tags: Vec::new(),
            content: "x".repeat(612_000),
            sig: [0; 64],
        }
    }

    /// Property: a live message above the message limit ends the live session with the message-limit gap, at the
    /// message, and costs no new connection: the next live session starts at the same instant on the same
    /// subscription, with no new `REQ`, and gets the events after the message. On `ws` and on `wss`, where the frames
    /// are read above TLS. Source of truth: the replay relay, which counts each upgrade and each `REQ`, and the events
    /// it pushes, in order; the TLS front of the tests, a TLS stack apart from the dial's.
    #[tokio::test(start_paused = true)]
    async fn live_message_over_limit_keeps_the_socket() {
        for wss in [false, true] {
            keeps_the_socket(wss).await;
        }
    }

    async fn keeps_the_socket(wss: bool) {
        let corpus = fixtures::synthetic(4);
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let front = if wss {
            Some(Front::spawn(tls::LEAF, net.addr(0)).await.unwrap())
        } else {
            None
        };
        let mut run = match &front {
            Some(front) => spawn_wss(front.addr),
            None => spawn(Some((&net, 0)), None),
        };
        assert_eq!(run.url.as_str().starts_with("wss://"), wss);
        let first = run.open().await;
        assert_eq!(first.filter, r#"{"limit":0,"start":"eose"}"#);
        net.publish(0, corpus[0].clone());
        net.publish(0, corpus[1].clone());
        net.publish(0, huge_event(fixtures::SYNTHETIC_BASE));
        net.publish(0, corpus[2].clone());
        net.publish(0, corpus[3].clone());

        let (before, end) = run.until_end().await;
        let live = |events: &[Event], session: SessionId| -> Vec<(EventId, Method, u64)> {
            events
                .iter()
                .map(|e| (e.id, Method::Live, session.0))
                .collect()
        };
        assert_eq!(copies(&before), live(&corpus[..2], first.session));
        assert_eq!(
            (end.session, end.status),
            (first.session, Status::Interrupted)
        );
        assert_eq!(
            end.filter,
            r#"{"limit":0,"start":"eose","gap":"message_limit"}"#
        );
        assert_eq!(end.found, 2);
        let pushed = net.pushed();
        assert!(end.ended_ms >= run.clock.unix_ms_at(pushed[2].at));

        let next = run.open().await;
        assert_eq!(next.method, Method::Live);
        assert_eq!(next.filter, r#"{"limit":0,"start":"resume"}"#);
        assert_eq!(next.started_ms, end.ended_ms);
        let mut after = Vec::new();
        for _ in 2..4 {
            after.push(run.next().await);
        }
        assert_eq!(copies(&after), live(&corpus[2..], next.session));

        let counters = net.counters(0);
        assert_eq!(counters.upgrades.len(), 1);
        assert_eq!(counters.reqs.len(), 1);
        assert_eq!(run.metrics.connections_opened.get(), 1);
        let rest = run.stop(Stop::Clean).await;
        let [Report::SessionEnd(last)] = rest.as_slice() else {
            panic!("want one session end: {rest:?}");
        };
        assert_eq!((last.session, last.status), (next.session, Status::Ok));
        assert!(!last.filter.contains("gap"));
    }

    /// Property: a message above the limit in the answer to the recovery `REQ` is a gap of the recovery session,
    /// which reads on to its `EOSE`; the live session holds no gap, and the socket stays. Source of truth: the
    /// stored events of the replay relay, in the window of the recovery, and its upgrade count.
    #[tokio::test(start_paused = true)]
    async fn recovery_message_over_limit_is_a_gap() {
        let mut corpus = fixtures::synthetic(3);
        corpus.push(huge_event(fixtures::SYNTHETIC_BASE + 1));
        let net = replay(config(corpus.clone(), 1, Vec::new())).await;
        let mut run = spawn(
            Some((&net, 0)),
            Some(crate::common::actor::BASE_MS - 3_600_000),
        );
        let gap = run.open().await;
        assert_eq!(gap.method, Method::Req);
        let mut reports = Vec::new();
        let end = loop {
            match run.next().await {
                Report::SessionEnd(e) => break e,
                other => reports.push(other),
            }
        };
        assert_eq!(end.session, gap.session);
        assert!(
            end.filter.ends_with(r#","gap":"message_limit"}"#),
            "{}",
            end.filter
        );
        let mut got: Vec<EventId> = copies(&reports).iter().map(|c| c.0).collect();
        got.sort_unstable();
        let mut want: Vec<EventId> = corpus[..3].iter().map(|e| e.id).collect();
        want.sort_unstable();
        assert_eq!(got, want);
        let opens: Vec<_> = reports
            .iter()
            .filter_map(|r| match r {
                Report::SessionOpen(o) => Some(o),
                _ => None,
            })
            .collect();
        assert_eq!(opens.len(), 1);
        assert_eq!(opens[0].filter, r#"{"limit":0,"start":"eose"}"#);
        assert_eq!(net.counters(0).upgrades.len(), 1);
    }

    /// Property: a message above the limit in the answer to a history `REQ` ends the walk with the message-limit gap,
    /// and the walk claims no window. Source of truth: the stored event of the replay relay, in the window asked.
    #[tokio::test(start_paused = true)]
    async fn history_message_over_limit_is_a_gap() {
        let at = fixtures::SYNTHETIC_BASE;
        let net = replay(config(vec![huge_event(at)], 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);
        assert_eq!(run.open().await.method, Method::Live);
        let w = Window {
            t_from: at,
            t_to: at + 1,
        };
        run.actor.history(w, Class::Paged, SessionId(101));
        let open = run.open().await;
        assert_eq!(open.session, SessionId(101));
        let end = run.end().await;
        assert_eq!(
            (end.session, end.status),
            (open.session, Status::Interrupted)
        );
        assert!(
            end.filter.ends_with(r#","gap":"message_limit"}"#),
            "{}",
            end.filter
        );
        assert_eq!(end.window.t_from, end.window.t_to);
    }

    /// How a live session ends, one case per status of the issue.
    #[derive(Clone, Copy, Debug)]
    enum Ending {
        SocketClosed,
        AuthRequired,
        BadSignatures,
        Stop,
    }

    /// Each way a live session ends gives one `SessionEnd`: method `live`, `[started, ended)` from its open row to the
    /// instant it ended, and the status of docs/spec/collect.md#live.
    #[tokio::test(start_paused = true)]
    async fn live_end_has_status() {
        for (ending, status) in [
            (Ending::SocketClosed, Status::Interrupted),
            (Ending::AuthRequired, Status::RefusedAuth),
            (Ending::BadSignatures, Status::Violation),
            (Ending::Stop, Status::Interrupted),
        ] {
            let net = replay(config(Vec::new(), 1, Vec::new())).await;
            let mut run = spawn(Some((&net, 0)), None);
            let open = run.open().await;
            assert_eq!(open.method, Method::Live, "{ending:?}");
            let clock = run.clock.clone();
            let now = || clock.unix_ms_at(tokio::time::Instant::now());
            let (rest, ended_ms) = match ending {
                Ending::SocketClosed => {
                    net.kill(0).await;
                    (vec![Report::SessionEnd(run.end().await)], now())
                }
                Ending::AuthRequired => {
                    net.closed(0, "auth-required: sign in");
                    (vec![Report::SessionEnd(run.end().await)], now())
                }
                Ending::BadSignatures => {
                    // 10 bad of 10: at least 10, and above 1%.
                    for mut e in fixtures::synthetic(10) {
                        e.sig[0] ^= 1;
                        net.publish(0, e);
                    }
                    (vec![Report::SessionEnd(run.end().await)], now())
                }
                Ending::Stop => {
                    let at = now();
                    (run.stop(Stop::Removed).await, at)
                }
            };
            let [Report::SessionEnd(end)] = rest.as_slice() else {
                panic!("{ending:?}: want one session end: {rest:?}");
            };
            assert_eq!(end.session, open.session, "{ending:?}");
            assert_eq!(
                (end.method, end.access),
                (Method::Live, Access::Anon),
                "{ending:?}"
            );
            assert_eq!(end.status, status, "{ending:?}");
            assert_eq!(
                (end.started_ms, end.ended_ms),
                (open.started_ms, ended_ms),
                "{ending:?}"
            );
            // A live session covers no second of `created_at`, and has no NIP-77 count.
            assert_eq!(end.window, Window { t_from: 0, t_to: 0 }, "{ending:?}");
            assert_eq!((end.missing, end.remote_ids, end.pages), (0, 0, 0));
            assert!(end.unserved.is_empty());
        }
    }

    /// Each `Copy` holds a live permit of exactly the bytes of the message it came in: the replay relay writes
    /// `["EVENT","live",<event>]` with the event in its NIP-01 form. While the copies are held the live pool holds
    /// their bytes and nothing else; after the copies drop and the actor stops, every pool is at 0.
    #[tokio::test(start_paused = true)]
    async fn copy_holds_its_permit() {
        let corpus = fixtures::synthetic(5);
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);
        run.open().await;
        for e in &corpus {
            net.publish(0, e.clone());
        }
        let mut held = Vec::new();
        for e in &corpus {
            let Report::Copy { copy, permit } = run.next().await else {
                panic!("want a copy");
            };
            assert_eq!(copy.event().id, e.id);
            let message = [&br#"["EVENT","live","#[..], &e.to_json(), b"]"].concat();
            assert_eq!(permit.kind(), PoolKind::Live);
            assert_eq!(permit.bytes(), u64::try_from(message.len()).unwrap());
            held.push((copy, permit));
        }
        let bytes: u64 = held.iter().map(|(_, p)| p.bytes()).sum();
        assert_eq!(run.pool.in_use(PoolKind::Live), bytes);
        drop(held);
        assert_eq!(run.pool.in_use(PoolKind::Live), 0);
        let pool = run.pool.clone();
        drop(run.stop(Stop::Clean).await);
        for kind in [PoolKind::Live, PoolKind::History, PoolKind::Message] {
            assert_eq!(pool.in_use(kind), 0, "{kind:?}");
        }
    }

    /// Three windows and one fetch given at once reach the relay one after the other. The relay writes 1 byte a
    /// second, so the n bytes of the `EOSE` of a request take n − 1 s to leave; each next history `REQ` reaches the
    /// relay only after that, and each subscription is closed: the relay never has two history subscriptions of the
    /// actor at once. The relay holds nothing: each walk is one empty page and a spot check with nothing to test, so
    /// it covers its whole window.
    #[tokio::test(start_paused = true)]
    async fn history_queue_one_at_a_time() {
        let net = replay(config(
            Vec::new(),
            0,
            vec![Hostile::Slow { bytes_per_s: 1 }],
        ))
        .await;
        let mut run = spawn(Some((&net, 0)), None);
        assert_eq!(run.open().await.method, Method::Live);

        let windows = [(1_000, 2_000), (3_000, 4_000), (5_000, 6_000)]
            .map(|(t_from, t_to)| Window { t_from, t_to });
        let fetched = EventId([7; 32]);
        run.actor.history(windows[0], Class::Paged, SessionId(101));
        run.actor.fetch(vec![fetched], SessionId(101));
        run.actor.history(windows[1], Class::Paged, SessionId(102));
        run.actor.history(windows[2], Class::Nip77, SessionId(103));

        for (w, id) in windows.iter().zip([101, 102, 103]) {
            let open = run.open().await;
            assert_eq!((open.session, open.method), (SessionId(id), Method::Req));
            let Report::Checkpoint {
                session, stretch, ..
            } = run.next().await
            else {
                panic!("want the checkpoint of the empty page");
            };
            assert_eq!((session, stretch), (open.session, *w));
            run.actor.check(session, Vec::new());
            let end = run.end().await;
            assert_eq!(end.session, open.session);
            assert_eq!((end.status, end.window), (Status::Ok, *w));
            assert_eq!(
                end.filter,
                format!(r#"{{"since":{},"until":{}}}"#, w.t_from, w.t_to - 1)
            );
            assert_eq!((end.pages, end.messages, end.found), (1, 1, 0));
        }

        let c = net.counters(0);
        let history: Vec<usize> = (0..c.reqs.len())
            .filter(|&i| c.reqs[i].sub != "live")
            .collect();
        let asked: Vec<Filter> = history
            .iter()
            .map(|&i| c.reqs[i].filters[0].clone())
            .collect();
        let range = |w: Window| Filter {
            since: Some(w.t_from),
            until: Some(w.t_to - 1),
            limit: Some(500),
            ..Filter::default()
        };
        let by_id = Filter {
            ids: Some(vec![fetched]),
            ..Filter::default()
        };
        assert_eq!(
            asked,
            [
                range(windows[0]),
                by_id,
                range(windows[1]),
                range(windows[2])
            ]
        );
        let subs: HashSet<&str> = history.iter().map(|&i| c.reqs[i].sub.as_str()).collect();
        assert_eq!(subs.len(), 4, "each request has its own subscription id");
        for pair in history.windows(2) {
            // The n bytes of `["EOSE","<sub>"]` in one frame leave over n − 1 seconds.
            let bytes = format!(r#"["EOSE","{}"]"#, c.reqs[pair[0]].sub).len();
            let eose = Duration::from_secs(u64::try_from(bytes).unwrap() - 1);
            let (before, next) = (c.requests[pair[0]], c.requests[pair[1]]);
            assert!(next - before >= eose, "{:?}", next - before);
        }
        // The `CLOSE` of the last subscription follows its `EOSE`: a few turns of the runtime.
        for _ in 0..1_000 {
            if net.counters(0).closes == 4 {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(net.counters(0).closes, 4);
    }

    /// NIP-01 keeps a subscription open after its `EOSE`: a relay sends a new matching event to it until it reads the
    /// `CLOSE`. The relay writes 1 byte a second, and the test publishes an event of window A while the `EOSE` of A
    /// is still on its way. The actor then asks window B, and the event of A arrives during B. It is no copy of B
    /// (nor of A, which has ended): B has its own subscription id, so the frame is counted and dropped.
    #[tokio::test(start_paused = true)]
    async fn history_late_event_is_no_copy_of_the_next() {
        let net = replay(config(
            Vec::new(),
            0,
            vec![Hostile::Slow { bytes_per_s: 1 }],
        ))
        .await;
        // At 1 byte a second an event takes minutes to leave: the requests wait for it, not for their silence limit.
        let patient = Limits {
            silent_s: 3_600,
            ..limits()
        };
        let mut run = spawn_limits(Some(net.addr(0)), None, patient);
        assert_eq!(run.open().await.method, Method::Live);

        let late = fixtures::synthetic(1).remove(0);
        let a = Window {
            t_from: late.created_at,
            t_to: late.created_at + 1,
        };
        let b = Window {
            t_from: 1_000,
            t_to: 2_000,
        };
        run.actor.history(a, Class::Paged, SessionId(101));
        run.actor.history(b, Class::Paged, SessionId(102));
        // The clock is held while the test yields, so the `EOSE` of A, 13 bytes, is not out yet when the `REQ` of A
        // is counted, and the event is pushed to the open subscription of A.
        for _ in 0..1_000 {
            if net.counters(0).reqs.len() == 2 {
                break;
            }
            tokio::task::yield_now().await;
        }
        let c = net.counters(0);
        assert_eq!(c.reqs.len(), 2);
        assert_eq!(c.eoses, 2);
        net.publish(0, late);

        let mut reports = Vec::new();
        let mut ends = Vec::new();
        while ends.len() < 2 {
            match run.next().await {
                // The actor numbers its own sessions 1, 2, …; the history sessions are 101 and 102.
                Report::SessionEnd(e) if e.session.0 > 100 => ends.push(e),
                Report::Checkpoint { session, .. } => run.actor.check(session, Vec::new()),
                other => reports.push(other),
            }
        }
        assert_eq!(
            ends.iter().map(|e| e.session).collect::<Vec<_>>(),
            [SessionId(101), SessionId(102)]
        );
        assert_eq!((ends[0].found, ends[0].messages), (0, 1));
        // The late event of A and the `EOSE` of B, both read during B: counted, and no copy.
        assert_eq!((ends[1].found, ends[1].messages, ends[1].pages), (0, 2, 1));
        assert!(
            copies(&reports).iter().all(|(_, m, _)| *m == Method::Live),
            "{reports:?}"
        );
        let c = net.counters(0);
        assert_ne!(c.reqs[1].sub, c.reqs[2].sub);
    }

    /// A fetch of 1,200 ids asks three filters, of 500, 500 and 200 ids, in order, and gets every body as a `req`
    /// copy of its session. Each filter is a request under the host ceiling: the test fills the ceiling first, so
    /// no filter goes out before that minute has passed. Source of truth: the `REQ`s that the replay relay counts,
    /// and the time of each.
    #[tokio::test(start_paused = true)]
    async fn fetch_splits_500() {
        let corpus = fixtures::synthetic(1_200);
        let net = replay(config(corpus.clone(), 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);
        assert_eq!(run.open().await.method, Method::Live);

        let full = Instant::now();
        for _ in 0..REQUESTS_PER_MINUTE {
            let _slot = run.table.try_request(&run.url).unwrap();
        }
        assert!(run.table.try_request(&run.url).is_err());
        let ids: Vec<EventId> = corpus.iter().map(|e| e.id).collect();
        run.actor.fetch(ids.clone(), SessionId(101));
        let mut got = HashSet::new();
        while got.len() < ids.len() {
            let Report::Copy { copy, .. } = run.next().await else {
                panic!("want a copy of the fetch");
            };
            assert_eq!(
                (copy.session(), copy.method()),
                (SessionId(101), Method::Req)
            );
            assert!(got.insert(copy.event().id), "a body came twice");
        }
        assert_eq!(got, ids.iter().copied().collect());

        let c = net.counters(0);
        let fetched: Vec<usize> = (0..c.reqs.len())
            .filter(|&i| c.reqs[i].sub != "live")
            .collect();
        let asked: Vec<Vec<EventId>> = fetched
            .iter()
            .map(|&i| c.reqs[i].filters[0].ids.clone().unwrap())
            .collect();
        assert_eq!(
            asked.iter().map(Vec::len).collect::<Vec<_>>(),
            [500, 500, 200]
        );
        assert_eq!(asked.concat(), ids);
        for &i in &fetched {
            assert_eq!(c.reqs[i].filters.len(), 1);
            assert!(
                c.requests[i] >= full + Duration::from_secs(60),
                "a filter went out over the full ceiling"
            );
        }
    }

    /// The start values of docs/spec/collect.md#live, docs/spec/config.md#event-size, docs/spec/flow.md#path and
    /// docs/spec/collect.md#req-walk.
    #[test]
    fn limits_start_values() {
        let l = Limits::start(512 * 1024);
        assert_eq!(l.max_event_size, 512 * 1024);
        assert_eq!((l.live_per_s, l.burst), (500, 5_000));
        assert_eq!(l.message_max, 513 * 1024);
        assert_eq!(l.neg_message_max, 2 * 1024 * 1024);
        assert_eq!((l.silent_s, l.invalid_permille), (30, 10));
    }
}
