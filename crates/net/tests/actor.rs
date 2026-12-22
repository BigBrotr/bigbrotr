//! Property: the actor reports every live session with its true start, end and status, one case per v0.1 row of the
//! table of docs/spec/collect.md#live; the 1% rule and steps 7 and 8 of docs/spec/collect.md#verification with the
//! kind policy and the fingerprints of `Shared`; a message above the
//! message limit is a named gap (docs/spec/config.md#event-size); each copy holds the byte permit of its message
//! (docs/spec/flow.md#permits); the history queue asks one request at a time (docs/spec/collect.md#req-walk, rule 5),
//! and a body fetch asks at most 500 ids per filter, each under the host ceiling (docs/spec/collect.md#limits); every
//! request of the actor, of its live part and of its history part, goes out only with a slot of the host ceiling, and
//! a frame that comes while a request waits for its slot answers nothing (docs/spec/collect.md#req-walk, rule 6).
//! Source of truth: the replay server, its own code and not the actor's: the requests and pings it counts, the time
//! of each, the events it pushes; for an order of frames that the replay server cannot send, the frames of a relay
//! scripted in the test, in the NIP-01 form written here by hand; and the rules of the spec, written here by hand.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

// The tests sit in `mod actor` so that their names are `actor::<name>`, the names of the issue.
mod actor {
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::future::Future;
    use std::net::SocketAddr;
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use futures_util::{SinkExt, StreamExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::Instant;
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::Message;

    use bigbrotr_core::permit::{Pool, PoolKind};
    use bigbrotr_core::policy::Selector;
    use bigbrotr_core::session::Status;
    use bigbrotr_core::url::canonical;
    use bigbrotr_core::verify::{Admitted, Check};
    use bigbrotr_core::{
        Access, Class, Event, EventId, Kind, KindPolicy, Level, Method, PubKey, RelayId, SessionId,
        Window,
    };
    use bigbrotr_net::actor::{Fingerprints, Limits, Report, SessionEnd, Stop};
    use bigbrotr_net::addr::{
        CONNECTIONS_PER_HOST, CONNECTIONS_PER_RELAY, Clock, Kind as Socket, REQUESTS_FLOOR,
        REQUESTS_PER_MINUTE,
    };
    use bigbrotr_replay::{Filter, Hostile, ServedLog, fixtures};

    use crate::common::actor::{
        BASE_MS, Counter, Gate, POOL_BYTES, Run, config, limits, most_in_a_minute, replay, spawn,
        spawn_admitting, spawn_at, spawn_limits, spawn_probe, spawn_with, spawn_wss, turn, unix_s,
    };
    use crate::common::tap::{Play, Tap, Up};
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

    /// Where the live session starts, one case per row of the table of docs/spec/collect.md#live that decides it:
    /// "`EOSE` arrives", and "No `EOSE` within 30 s, but events arrive" against a `NoEose` relay with its hostile
    /// orders of frames at the 30 s limit.
    #[tokio::test(start_paused = true)]
    async fn session_starts_at_eose() {
        eose_arrives().await;
        no_eose_events_first().await;
        no_eose_quiet().await;
        no_eose_at_the_limit().await;
        no_eose_flood().await;
        eose_just_after_the_limit().await;
        event_before_the_since_eose().await;
        stray_eoses().await;
        closed_at_the_limit().await;
        cut_at_the_limit().await;
        stop_at_the_limit().await;
    }

    /// Row "`EOSE` arrives": the live session starts at the reception of `EOSE`, which on the paused clock is the
    /// instant the relay got the `REQ`. Row "a `NOTICE` of the refused class": v0.1 has no host pause, so the session
    /// stays open and is read. A clean stop ends the session `ok` at the stop, the last instant read.
    async fn eose_arrives() {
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

    /// The live `REQ` waits this long for its `EOSE` (docs/spec/collect.md#live, row "No `EOSE` within 30 s").
    const EOSE_WAIT_MS: i64 = 30_000;
    /// Turns of the runtime, with the clock held, in which a loopback frame reaches the other side.
    const TURNS: usize = 1_000;
    const FIRST_EVENT: &str = r#"{"limit":0,"start":"first_event"}"#;
    /// The filter of the `req` session of the events before `EOSE` under `KindPolicy::all(Full)`: a `req` row notes the
    /// ephemeral kinds skipped, as relays do not store them (docs/spec/collect.md#levels).
    const EARLY: &str = r#"{"limit":0,"skipped":[[20000,29999]]}"#;

    /// A report of the actor in the form that both sides of a case write: no permit, the session as its number,
    /// each time in Unix milliseconds.
    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Seen {
        Open {
            session: u64,
            method: Method,
            filter: String,
            at: i64,
        },
        Copy {
            id: EventId,
            method: Method,
            session: u64,
            at: i64,
        },
        End {
            session: u64,
            method: Method,
            status: Status,
            started: i64,
            ended: i64,
            found: u64,
            messages: u64,
        },
    }

    fn seen(r: &Report) -> Seen {
        match r {
            Report::SessionOpen(o) => Seen::Open {
                session: o.session.0,
                method: o.method,
                filter: o.filter.clone(),
                at: o.started_ms,
            },
            Report::Copy { copy, .. } => Seen::Copy {
                id: copy.event().id,
                method: copy.method(),
                session: copy.session().0,
                at: copy.recv_ms(),
            },
            Report::SessionEnd(e) => Seen::End {
                session: e.session.0,
                method: e.method,
                status: e.status,
                started: e.started_ms,
                ended: e.ended_ms,
                found: e.found,
                messages: e.messages,
            },
            other => panic!("a live socket reports no {other:?}"),
        }
    }

    /// The row "No `EOSE` within 30 s, but events arrive", written from the table for a relay that sends no `EOSE`:
    /// an event less than 30 s after the `REQ` is a `req` copy of a session of its own, which opens at the first
    /// such event; the first event from 30 s on opens the live session at its reception, with
    /// `"start":"first_event"`, and ends the `req` session there; every later event is a `live` copy. A clean stop
    /// ends the live session `ok` and a `req` session still open `interrupted`. `pushes`: each event and the instant
    /// the relay sent it; `asked`: the instant the relay read the `REQ`. Sessions are numbered 1, 2, … as they open.
    fn no_eose_rule(pushes: &[(EventId, i64)], asked: i64, stopped: i64) -> Vec<Seen> {
        let mut want = Vec::new();
        let mut opened = 0;
        // The number, the start and the copies of each session.
        let mut early: Option<(u64, i64, u64)> = None;
        let mut live: Option<(u64, i64, u64)> = None;
        for &(id, at) in pushes {
            if live.is_none() && at - asked >= EOSE_WAIT_MS {
                if let Some((session, started, found)) = early.take() {
                    want.push(Seen::End {
                        session,
                        method: Method::Req,
                        status: Status::Interrupted,
                        started,
                        ended: at,
                        found,
                        messages: found,
                    });
                }
                opened += 1;
                want.push(Seen::Open {
                    session: opened,
                    method: Method::Live,
                    filter: FIRST_EVENT.to_owned(),
                    at,
                });
                live = Some((opened, at, 0));
            } else if live.is_none() && early.is_none() {
                opened += 1;
                want.push(Seen::Open {
                    session: opened,
                    method: Method::Req,
                    filter: EARLY.to_owned(),
                    at,
                });
                early = Some((opened, at, 0));
            }
            let (method, current) = match live.as_mut() {
                Some(l) => (Method::Live, l),
                None => (Method::Req, early.as_mut().unwrap()),
            };
            current.2 += 1;
            want.push(Seen::Copy {
                id,
                method,
                session: current.0,
                at,
            });
        }
        for (s, method, status) in [
            (early, Method::Req, Status::Interrupted),
            (live, Method::Live, Status::Ok),
        ] {
            if let Some((session, started, found)) = s {
                want.push(Seen::End {
                    session,
                    method,
                    status,
                    started,
                    ended: stopped,
                    found,
                    messages: found,
                });
            }
        }
        want
    }

    /// Moves the paused clock to `offset` after `from`: the timers of the actor up to there fire on the way.
    async fn advance_to(from: Instant, offset: Duration) {
        let to = from + offset;
        assert!(Instant::now() <= to, "the case is past {offset:?}");
        tokio::time::advance(to - Instant::now()).await;
    }

    /// The instant relay 0 of `net` read its first request, with the clock held while the actor dials and asks.
    async fn first_request(net: &bigbrotr_replay::Handle) -> Instant {
        for _ in 0..TURNS {
            if let Some(&at) = net.counters(0).requests.first() {
                return at;
            }
            turn().await;
        }
        panic!("no REQ while the clock was held");
    }

    /// A `NoEose` relay that holds two events and pushes `batches` of new ones, each at its offset from the instant
    /// it read the live `REQ`; a clean stop at `stop`. Returns what the actor reported, and `no_eose_rule` applied to
    /// the push list of the relay. On every case the relay read one `REQ`, the live one, and sent no `EOSE`.
    async fn no_eose_case(batches: &[(Duration, usize)], stop: Duration) -> (Vec<Seen>, Vec<Seen>) {
        let total: usize = batches.iter().map(|&(_, n)| n).sum();
        let mut corpus = fixtures::synthetic(total + 2).into_iter();
        // `limit:0` asks for none of the stored events.
        let stored: Vec<Event> = corpus.by_ref().take(2).collect();
        let net = replay(config(stored, 0, vec![Hostile::NoEose])).await;
        let mut run = spawn(Some((&net, 0)), None);
        let asked = first_request(&net).await;
        let mut got = Vec::new();
        for &(offset, n) in batches {
            advance_to(asked, offset).await;
            for e in corpus.by_ref().take(n) {
                net.publish(0, e);
            }
            let mut copies = 0;
            while copies < n {
                let r = seen(&run.held().await);
                copies += usize::from(matches!(r, Seen::Copy { .. }));
                got.push(r);
            }
        }
        advance_to(asked, stop).await;
        let clock = run.clock.clone();
        let stopped = clock.unix_ms_at(Instant::now());
        got.extend(run.stop(Stop::Clean).await.iter().map(seen));

        let c = net.counters(0);
        assert_eq!(c.eoses, 0);
        assert_eq!(c.reqs.len(), 1, "the 30 s rule replaces no subscription");
        assert_eq!(c.reqs[0].filters, [live_filter()]);
        let pushes: Vec<(EventId, i64)> = net
            .pushed()
            .iter()
            .map(|p| (p.id, clock.unix_ms_at(p.at)))
            .collect();
        assert_eq!(pushes.len(), total);
        (got, no_eose_rule(&pushes, clock.unix_ms_at(asked), stopped))
    }

    const fn millis(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    /// The Unix milliseconds that the actor of `run` writes for an instant `offset` ms after `asked`.
    fn ms_after(run: &Run, asked: Instant) -> impl Fn(u64) -> i64 + use<> {
        let clock = run.clock.clone();
        move |offset| clock.unix_ms_at(asked + millis(offset))
    }

    /// Events at 10 s and 29.9 s are `req` copies of their own session; the event at 31 s, the first from 30 s on,
    /// ends it and starts the live session at its reception; a clean stop ends that session `ok`.
    async fn no_eose_events_first() {
        let (got, want) = no_eose_case(
            &[
                (millis(10_000), 1),
                (millis(29_900), 1),
                (millis(31_000), 1),
                (millis(40_000), 1),
            ],
            millis(50_000),
        )
        .await;
        assert_eq!(got, want);
        let opens: Vec<(Method, &str)> = want
            .iter()
            .filter_map(|w| match w {
                Seen::Open { method, filter, .. } => Some((*method, filter.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(opens, [(Method::Req, EARLY), (Method::Live, FIRST_EVENT)]);
        let Some(Seen::End {
            method: Method::Live,
            status: Status::Ok,
            started,
            found: 2,
            ..
        }) = want.last()
        else {
            panic!("want the live session ok: {want:?}");
        };
        assert_eq!(*started, BASE_MS + 31_000);
    }

    /// The quiet case: no event in the first 30 s opens no session; the first, 45 s after the `REQ`, starts the live
    /// session at its reception and is a `live` copy of it; no `req` session exists.
    async fn no_eose_quiet() {
        let (got, want) = no_eose_case(&[(millis(45_000), 1)], millis(50_000)).await;
        assert_eq!(got, want);
        let [
            Seen::Open {
                method: Method::Live,
                at,
                ..
            },
            Seen::Copy {
                method: Method::Live,
                ..
            },
            Seen::End {
                status: Status::Ok,
                started,
                ..
            },
        ] = want.as_slice()
        else {
            panic!("want one live session: {want:?}");
        };
        assert_eq!((*at, *started), (BASE_MS + 45_000, BASE_MS + 45_000));
    }

    /// At the limit: an event at exactly 30 s starts the live session (30 s with no `EOSE` have passed), and one at
    /// 29.999 s does not; events only before the limit leave a `req` session that the stop ends, and no live row.
    async fn no_eose_at_the_limit() {
        for (batches, stop) in [
            (vec![(millis(30_000), 1)], millis(40_000)),
            (
                vec![(millis(29_999), 1), (millis(30_000), 1)],
                millis(40_000),
            ),
            (vec![(millis(29_999), 1)], millis(40_000)),
        ] {
            let (got, want) = no_eose_case(&batches, stop).await;
            assert_eq!(got, want, "{batches:?}");
        }
    }

    /// A flood before the limit: 300 events at 5 s and 300 at 29.9 s are all `req` copies of one session; the next
    /// event, at 30 s, starts the live session, and 200 more in the same instant are its copies.
    async fn no_eose_flood() {
        let (got, want) = no_eose_case(
            &[
                (millis(5_000), 300),
                (millis(29_900), 300),
                (millis(30_000), 1),
                (millis(30_000), 200),
            ],
            millis(31_000),
        )
        .await;
        assert_eq!(got, want);
    }

    /// A wait of the scripted relay ends by itself on the paused clock: the frame it waits for is on loopback at
    /// once, so 30 s of the clock without it means that the actor never sent it.
    async fn bounded<T>(what: &str, wait: impl Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(30), wait)
            .await
            .unwrap_or_else(|_| panic!("no {what}"))
    }

    /// The next text frame from the actor.
    async fn read(relay: &mut WebSocketStream<TcpStream>) -> String {
        bounded("text frame from the actor", async {
            loop {
                match relay.next().await.unwrap().unwrap() {
                    Message::Text(t) => return t.as_str().to_owned(),
                    Message::Ping(_) => {}
                    other => panic!("want a text frame, got {other:?}"),
                }
            }
        })
        .await
    }

    async fn write(relay: &mut WebSocketStream<TcpStream>, text: &str) {
        relay.send(Message::text(text)).await.unwrap();
    }

    fn event_msg(e: &Event) -> String {
        format!(
            r#"["EVENT","live",{}]"#,
            String::from_utf8(e.to_json()).unwrap()
        )
    }

    /// A relay scripted here, for orders of frames that the replay server cannot send (it sends `EOSE` only right
    /// after its stored answer): the actor of it, the relay's side of the socket, and the instant the relay read the
    /// live `REQ`. The listener closes, so the actor's next dial fails and reports nothing.
    async fn scripted() -> (Run, WebSocketStream<TcpStream>, Instant) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let run = spawn_at(Some(listener.local_addr().unwrap()), None);
        let (tcp, _) = bounded("dial", listener.accept()).await.unwrap();
        // Each frame leaves at once, as the replay server sends it.
        tcp.set_nodelay(true).unwrap();
        let mut relay = bounded("upgrade", tokio_tungstenite::accept_async(tcp))
            .await
            .unwrap();
        assert_eq!(read(&mut relay).await, r#"["REQ","live",{"limit":0}]"#);
        (run, relay, Instant::now())
    }

    /// An `EOSE` 1 ms after the limit, after an event in the first 30 s and none after: the relay answered, late, so
    /// the row "events arrive before `EOSE`" holds and not the 30 s rule. The `req` session takes the `EOSE` as its
    /// page, the subscription is replaced with `since` = now, and the live session starts at the `EOSE` of the
    /// replacement.
    async fn eose_just_after_the_limit() {
        let (mut run, mut relay, asked) = scripted().await;
        let ms = ms_after(&run, asked);
        let events = fixtures::synthetic(2);
        advance_to(asked, millis(10_000)).await;
        write(&mut relay, &event_msg(&events[0])).await;
        let mut got = vec![seen(&run.held().await), seen(&run.held().await)];
        advance_to(asked, millis(30_001)).await;
        write(&mut relay, r#"["EOSE","live"]"#).await;
        let since = unix_s(ms(30_001));
        assert_eq!(
            read(&mut relay).await,
            format!(r#"["REQ","live",{{"since":{since},"limit":0}}]"#)
        );
        write(&mut relay, r#"["EOSE","live"]"#).await;
        got.push(seen(&run.held().await));
        got.push(seen(&run.held().await));
        advance_to(asked, millis(31_000)).await;
        write(&mut relay, &event_msg(&events[1])).await;
        got.push(seen(&run.held().await));
        advance_to(asked, millis(40_000)).await;
        got.extend(run.stop(Stop::Clean).await.iter().map(seen));
        let started = ms(30_001);
        assert_eq!(
            got,
            [
                Seen::Open {
                    session: 1,
                    method: Method::Req,
                    filter: EARLY.to_owned(),
                    at: ms(10_000),
                },
                Seen::Copy {
                    id: events[0].id,
                    method: Method::Req,
                    session: 1,
                    at: ms(10_000),
                },
                // The event and the two `EOSE`s: each ends a stored answer, a page of this session.
                Seen::End {
                    session: 1,
                    method: Method::Req,
                    status: Status::Interrupted,
                    started: ms(10_000),
                    ended: started,
                    found: 1,
                    messages: 3,
                },
                Seen::Open {
                    session: 2,
                    method: Method::Live,
                    filter: format!(r#"{{"since":{since},"limit":0,"start":"since"}}"#),
                    at: started,
                },
                Seen::Copy {
                    id: events[1].id,
                    method: Method::Live,
                    session: 2,
                    at: ms(31_000),
                },
                Seen::End {
                    session: 2,
                    method: Method::Live,
                    status: Status::Ok,
                    started,
                    ended: ms(40_000),
                    found: 1,
                    messages: 1,
                },
            ]
        );
    }

    /// An event after the late `EOSE` and before the `EOSE` of the `since` subscription that replaces the live one:
    /// the 30 s of the replacement count from its `REQ`, so the event, 0.5 s after it and 30.5 s after the first
    /// `REQ`, is a `req` copy of the session of the early events and starts no live session; the live session starts
    /// at the `EOSE` of the replacement. Without the new wait at that `REQ`, the event would start the live session
    /// (`first_event`) before the relay answered the replacement.
    async fn event_before_the_since_eose() {
        let (mut run, mut relay, asked) = scripted().await;
        let ms = ms_after(&run, asked);
        let events = fixtures::synthetic(3);
        advance_to(asked, millis(10_000)).await;
        write(&mut relay, &event_msg(&events[0])).await;
        let mut got = vec![seen(&run.held().await), seen(&run.held().await)];
        advance_to(asked, millis(30_001)).await;
        write(&mut relay, r#"["EOSE","live"]"#).await;
        let since = unix_s(ms(30_001));
        assert_eq!(
            read(&mut relay).await,
            format!(r#"["REQ","live",{{"since":{since},"limit":0}}]"#)
        );
        advance_to(asked, millis(30_500)).await;
        write(&mut relay, &event_msg(&events[1])).await;
        got.push(seen(&run.held().await));
        advance_to(asked, millis(31_000)).await;
        write(&mut relay, r#"["EOSE","live"]"#).await;
        got.push(seen(&run.held().await));
        got.push(seen(&run.held().await));
        advance_to(asked, millis(32_000)).await;
        write(&mut relay, &event_msg(&events[2])).await;
        got.push(seen(&run.held().await));
        advance_to(asked, millis(40_000)).await;
        got.extend(run.stop(Stop::Clean).await.iter().map(seen));
        let started = ms(31_000);
        assert_eq!(
            got,
            [
                Seen::Open {
                    session: 1,
                    method: Method::Req,
                    filter: EARLY.to_owned(),
                    at: ms(10_000),
                },
                Seen::Copy {
                    id: events[0].id,
                    method: Method::Req,
                    session: 1,
                    at: ms(10_000),
                },
                Seen::Copy {
                    id: events[1].id,
                    method: Method::Req,
                    session: 1,
                    at: ms(30_500),
                },
                // Two events and two `EOSE`s.
                Seen::End {
                    session: 1,
                    method: Method::Req,
                    status: Status::Interrupted,
                    started: ms(10_000),
                    ended: started,
                    found: 2,
                    messages: 4,
                },
                Seen::Open {
                    session: 2,
                    method: Method::Live,
                    filter: format!(r#"{{"since":{since},"limit":0,"start":"since"}}"#),
                    at: started,
                },
                Seen::Copy {
                    id: events[2].id,
                    method: Method::Live,
                    session: 2,
                    at: ms(32_000),
                },
                Seen::End {
                    session: 2,
                    method: Method::Live,
                    status: Status::Ok,
                    started,
                    ended: ms(40_000),
                    found: 1,
                    messages: 1,
                },
            ]
        );
    }

    /// `EOSE`s that do not answer the waiting live `REQ`: one of another subscription and one of `gap` before the
    /// limit start no session; the first event after the limit starts the live session; the late `EOSE` of the live
    /// `REQ`, sent twice, and one more of another subscription change nothing: the session stays the one that the
    /// event started, and the actor asks nothing more of the relay up to its `CLOSE` at the stop.
    async fn stray_eoses() {
        let (mut run, mut relay, asked) = scripted().await;
        let ms = ms_after(&run, asked);
        let events = fixtures::synthetic(2);
        advance_to(asked, millis(5_000)).await;
        write(&mut relay, r#"["EOSE","other"]"#).await;
        write(&mut relay, r#"["EOSE","gap"]"#).await;
        advance_to(asked, millis(31_000)).await;
        write(&mut relay, &event_msg(&events[0])).await;
        let mut got = vec![seen(&run.held().await), seen(&run.held().await)];
        advance_to(asked, millis(31_001)).await;
        for eose in [
            r#"["EOSE","live"]"#,
            r#"["EOSE","live"]"#,
            r#"["EOSE","other"]"#,
        ] {
            write(&mut relay, eose).await;
        }
        advance_to(asked, millis(32_000)).await;
        write(&mut relay, &event_msg(&events[1])).await;
        got.push(seen(&run.held().await));
        advance_to(asked, millis(40_000)).await;
        got.extend(run.stop(Stop::Clean).await.iter().map(seen));
        assert_eq!(
            got,
            [
                Seen::Open {
                    session: 1,
                    method: Method::Live,
                    filter: FIRST_EVENT.to_owned(),
                    at: ms(31_000),
                },
                Seen::Copy {
                    id: events[0].id,
                    method: Method::Live,
                    session: 1,
                    at: ms(31_000),
                },
                Seen::Copy {
                    id: events[1].id,
                    method: Method::Live,
                    session: 1,
                    at: ms(32_000),
                },
                // Two events and the `EOSE` of the live `REQ`; a second `EOSE` of it answers nothing.
                Seen::End {
                    session: 1,
                    method: Method::Live,
                    status: Status::Ok,
                    started: ms(31_000),
                    ended: ms(40_000),
                    found: 2,
                    messages: 3,
                },
            ]
        );
        assert_eq!(read(&mut relay).await, r#"["CLOSE","live"]"#);
    }

    /// The start of a case at the limit: a scripted relay that sent one event at 10 s, a `req` copy of its own
    /// session, with the clock at exactly 30 s after the `REQ`.
    async fn early_then_limit() -> (Run, WebSocketStream<TcpStream>, Instant, Event) {
        let (mut run, mut relay, asked) = scripted().await;
        let mut events = fixtures::synthetic(2);
        advance_to(asked, millis(10_000)).await;
        write(&mut relay, &event_msg(&events[0])).await;
        assert!(matches!(
            seen(&run.held().await),
            Seen::Open {
                method: Method::Req,
                ..
            }
        ));
        assert!(matches!(
            seen(&run.held().await),
            Seen::Copy {
                method: Method::Req,
                ..
            }
        ));
        advance_to(asked, millis(30_000)).await;
        (run, relay, asked, events.remove(1))
    }

    /// The `req` session of the event at 10 s, ended at 30 s.
    fn early_end(at: impl Fn(u64) -> i64, status: Status, messages: u64) -> Seen {
        Seen::End {
            session: 1,
            method: Method::Req,
            status,
            started: at(10_000),
            ended: at(30_000),
            found: 1,
            messages,
        }
    }

    /// Row "Other `CLOSED`" at exactly 30 s, before any event from the limit on: the `req` session ends there
    /// `interrupted`, and the live request gets a row that covers nothing, `[30 s, 30 s)`; the socket ends.
    async fn closed_at_the_limit() {
        let (mut run, mut relay, asked, _) = early_then_limit().await;
        let ms = ms_after(&run, asked);
        write(&mut relay, r#"["CLOSED","live","error: shutting down"]"#).await;
        let got: Vec<Seen> = [run.held().await, run.held().await, run.held().await]
            .iter()
            .map(seen)
            .collect();
        assert_eq!(
            got,
            [
                // The event and the `CLOSED`.
                early_end(&ms, Status::Interrupted, 2),
                Seen::Open {
                    session: 2,
                    method: Method::Live,
                    filter: r#"{"limit":0}"#.to_owned(),
                    at: ms(30_000),
                },
                Seen::End {
                    session: 2,
                    method: Method::Live,
                    status: Status::Interrupted,
                    started: ms(30_000),
                    ended: ms(30_000),
                    found: 0,
                    messages: 0,
                },
            ]
        );
        assert!(run.stop(Stop::Clean).await.is_empty());
    }

    /// Row "socket closed" at exactly 30 s: the relay drops the TCP connection with no close frame. The `req`
    /// session ends there `interrupted`; no live session started, so none ends.
    async fn cut_at_the_limit() {
        let (mut run, relay, asked, _) = early_then_limit().await;
        let ms = ms_after(&run, asked);
        drop(relay);
        assert_eq!(
            seen(&run.held().await),
            early_end(&ms, Status::Interrupted, 1)
        );
        assert!(run.stop(Stop::Clean).await.is_empty());
    }

    /// Row "Clean stop" at exactly 30 s, with an event of the same instant. When the actor reads the event first, it
    /// starts a live session at 30 s that the stop ends `ok` at once, `[30 s, 30 s)` with its one copy. When the stop
    /// and the frame wait at once, the actor may take either first (`select!`); taken by the stop, the frame is never
    /// read and no live session starts. Either way the `req` session ends `interrupted` at 30 s, and no order gives a
    /// live row with any other start or end.
    async fn stop_at_the_limit() {
        for frame_read in [true, false] {
            let (mut run, mut relay, asked, late) = early_then_limit().await;
            let ms = ms_after(&run, asked);
            let stop_first = vec![early_end(&ms, Status::Interrupted, 1)];
            let mut frame_first = stop_first.clone();
            frame_first.extend([
                Seen::Open {
                    session: 2,
                    method: Method::Live,
                    filter: FIRST_EVENT.to_owned(),
                    at: ms(30_000),
                },
                Seen::Copy {
                    id: late.id,
                    method: Method::Live,
                    session: 2,
                    at: ms(30_000),
                },
                Seen::End {
                    session: 2,
                    method: Method::Live,
                    status: Status::Ok,
                    started: ms(30_000),
                    ended: ms(30_000),
                    found: 1,
                    messages: 1,
                },
            ]);
            write(&mut relay, &event_msg(&late)).await;
            let mut got = Vec::new();
            if frame_read {
                for _ in 0..3 {
                    got.push(seen(&run.held().await));
                }
            }
            got.extend(run.stop(Stop::Clean).await.iter().map(seen));
            if frame_read {
                assert_eq!(got, frame_first);
            } else {
                assert!(got == stop_first || got == frame_first, "{got:?}");
            }
        }
    }

    const HOUR: Duration = Duration::from_secs(3_600);

    /// The failure ladder of docs/spec/collect.md#backoff, written here by hand: the wait after failure number `n` of
    /// a run, `since` after the first failure of the run.
    fn ladder_step(n: u32, since: Duration) -> Duration {
        if since < HOUR {
            Duration::from_secs((2u64 << (n - 1).min(20)).min(900))
        } else if since < 24 * HOUR {
            HOUR
        } else {
            6 * HOUR
        }
    }

    /// The ladder applied by hand to each failure: a socket on which a live session started is a successful request,
    /// so the failure that ends it is the first of a new run.
    #[derive(Default)]
    struct Ladder {
        failures: u32,
        first: Option<Instant>,
    }

    impl Ladder {
        fn fail(&mut self, at: Instant, answered: bool) -> Duration {
            if answered {
                *self = Self::default();
            }
            let first = *self.first.get_or_insert(at);
            self.failures += 1;
            ladder_step(self.failures, at - first)
        }
    }

    /// `waited` is `want` ± 20%, the spread of docs/spec/collect.md#backoff.
    fn assert_wait(waited: Duration, want: Duration, what: &str) {
        assert!(
            want * 4 / 5 <= waited && waited <= want * 6 / 5,
            "{what}: waited {waited:?}, want {want:?} ± 20%"
        );
    }

    /// Turns of the runtime with the clock held: a frame or a close on loopback reaches the other side.
    async fn settle() {
        for _ in 0..TURNS {
            turn().await;
        }
    }

    /// What a socket of the `NoEose` relay sends after the live `REQ`, up to its drop.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Sends {
        /// Nothing: the drop comes 40 s after the `REQ`, past the 30 s limit.
        Nothing,
        /// One event at 10 s, before the limit, and the drop at 40 s.
        EarlyEvent,
        /// One event at 31 s, which starts the live session, and the drop in the same instant.
        FirstEvent,
    }

    /// Hostile case of docs/spec/collect.md#backoff: a `NoEose` relay drops its socket again and again, each time
    /// after `Sends`. The wait before each next dial is the ladder applied by hand to the drop times: a live session
    /// that started at its first event resets it, as an `EOSE` does; a socket with no event, or with events only
    /// before the 30 s limit, does not. Two drops more than 24 h apart, each after a live session, are both followed
    /// by the first step, 2 s, and not by the 6 h of a relay that does not answer. A relay that starts its session
    /// and drops at once gets 2 s each time, as one that drops right after its `EOSE`; each time its socket lasted
    /// the 30 s of the limit. Race case: an event at exactly 30 s and the drop in the same instant.
    #[tokio::test(start_paused = true)]
    async fn no_eose_relay_resets_the_ladder() {
        no_eose_drops().await;
        event_and_drop_at_the_limit().await;
    }

    async fn no_eose_drops() {
        let net = replay(config(Vec::new(), 0, vec![Hostile::NoEose])).await;
        // Events of a time after every recovery window of the test, so each one is a copy of the live request only.
        let mut events = fixtures::synthetic_at(8, unix_s(BASE_MS) + 30 * 86_400).into_iter();
        let mut run = spawn(Some((&net, 0)), None);
        let mut ladder = Ladder::default();
        let mut dialled = run.lookups.recv().await.unwrap();
        let plan = [
            Sends::FirstEvent,
            Sends::Nothing,
            Sends::Nothing,
            Sends::EarlyEvent,
            Sends::FirstEvent,
            Sends::FirstEvent,
            Sends::FirstEvent,
        ];
        let mut away_from = None;
        for (k, sends) in plan.into_iter().enumerate() {
            let asked = live_request(&net, k + 1).await;
            assert!(asked >= dialled);
            let mut got = Vec::new();
            let at = match sends {
                Sends::Nothing => None,
                Sends::EarlyEvent => Some(millis(10_000)),
                Sends::FirstEvent => Some(millis(31_000)),
            };
            if let Some(at) = at {
                advance_to(asked, at).await;
                net.publish(0, events.next().unwrap());
                loop {
                    let r = seen(&run.held().await);
                    let copy = matches!(r, Seen::Copy { .. });
                    got.push(r);
                    if copy {
                        break;
                    }
                }
            }
            if sends != Sends::FirstEvent {
                advance_to(asked, millis(40_000)).await;
            }
            let dropped = Instant::now();
            net.kill(0).await;
            settle().await;
            while let Ok(r) = run.reports.try_recv() {
                got.push(seen(&r));
            }
            let opened = got
                .iter()
                .filter(|r| matches!(r, Seen::Open { .. }))
                .count();
            let ended = got.iter().filter(|r| matches!(r, Seen::End { .. })).count();
            assert_eq!(
                opened, ended,
                "socket {k}: the drop ends every session: {got:?}"
            );
            let live = got.iter().any(|r| {
                matches!(r, Seen::Open { method: Method::Live, filter, .. } if filter == FIRST_EVENT)
            });
            assert_eq!(live, sends == Sends::FirstEvent, "socket {k}: {got:?}");
            let mut want = ladder.fail(dropped, live);
            if k == 5 {
                // The relay stays away past 24 h: its name has no address, so each dial fails at its lookup,
                // before the hourly connection count of the relay (docs/spec/collect.md#limits), and the dials
                // climb the ladder from this drop.
                away_from = Some(dropped);
                let address = run.address.lock().unwrap().take();
                net.restart(0).await.unwrap();
                let mut failed = dropped;
                loop {
                    let next = run.lookups.recv().await.unwrap();
                    assert_wait(next - failed, want, "a failed dial");
                    want = ladder.fail(next, false);
                    failed = next;
                    if next - dropped >= 24 * HOUR {
                        break;
                    }
                }
                assert_eq!(want, 6 * HOUR);
                assert_eq!(net.counters(0).upgrades.len(), k + 1, "the relay was away");
                // The actor answered its lookup at `failed` in the same turn: the next dial gets the address.
                *run.address.lock().unwrap() = address;
                dialled = run.lookups.recv().await.unwrap();
                assert_wait(dialled - failed, want, "the last failed dial");
                continue;
            }
            net.restart(0).await.unwrap();
            dialled = run.lookups.recv().await.unwrap();
            assert_wait(dialled - dropped, want, &format!("socket {k}, {sends:?}"));
            if live {
                assert_eq!(want, Duration::from_secs(2), "socket {k}");
            }
            if k == 6 {
                assert!(dropped - away_from.unwrap() > 24 * HOUR);
            }
        }
        assert_eq!(net.counters(0).eoses, 0);
        run.stop(Stop::Clean).await;
    }

    /// The instant relay 0 of `net` read its live `REQ` number `n` (from 1), with the clock held while the actor dials
    /// and asks.
    async fn live_request(net: &bigbrotr_replay::Handle, n: usize) -> Instant {
        for _ in 0..TURNS {
            let c = net.counters(0);
            let live = (0..c.reqs.len())
                .filter(|&i| c.reqs[i].sub == "live")
                .nth(n - 1);
            if let Some(i) = live {
                return c.requests[i];
            }
            turn().await;
        }
        panic!("no live REQ {n} while the clock was held");
    }

    /// Race case: a scripted relay drops twice with no event, then sends an event at exactly 30 s after the `REQ` and
    /// drops in the same instant. The actor reads the frames in order: the event starts the live session and resets
    /// the ladder before the drop, so the wait is 2 s and not the third step, 8 s.
    async fn event_and_drop_at_the_limit() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut run = spawn_at(Some(listener.local_addr().unwrap()), None);
        let mut ladder = Ladder::default();
        let event = fixtures::synthetic(1).remove(0);
        let mut dialled = run.lookups.recv().await.unwrap();
        for k in 0..3 {
            let (tcp, _) = bounded("dial", listener.accept()).await.unwrap();
            tcp.set_nodelay(true).unwrap();
            let mut relay = bounded("upgrade", tokio_tungstenite::accept_async(tcp))
                .await
                .unwrap();
            assert_eq!(read(&mut relay).await, r#"["REQ","live",{"limit":0}]"#);
            let asked = Instant::now();
            assert!(asked >= dialled);
            let answered = k == 2;
            if answered {
                advance_to(asked, millis(30_000)).await;
                write(&mut relay, &event_msg(&event)).await;
            }
            drop(relay);
            let dropped = Instant::now();
            settle().await;
            let mut got = Vec::new();
            while let Ok(r) = run.reports.try_recv() {
                got.push(seen(&r));
            }
            if answered {
                let ms = ms_after(&run, asked);
                assert_eq!(
                    got,
                    [
                        Seen::Open {
                            session: 1,
                            method: Method::Live,
                            filter: FIRST_EVENT.to_owned(),
                            at: ms(30_000),
                        },
                        Seen::Copy {
                            id: event.id,
                            method: Method::Live,
                            session: 1,
                            at: ms(30_000),
                        },
                        Seen::End {
                            session: 1,
                            method: Method::Live,
                            status: Status::Interrupted,
                            started: ms(30_000),
                            ended: ms(30_000),
                            found: 1,
                            messages: 1,
                        },
                    ]
                );
            } else {
                assert!(got.is_empty(), "{got:?}");
            }
            let want = ladder.fail(dropped, answered);
            dialled = run.lookups.recv().await.unwrap();
            assert_wait(dialled - dropped, want, &format!("socket {k}"));
        }
        assert_eq!(ladder.failures, 1);
        drop(listener);
        run.stop(Stop::Clean).await;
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
        assert_eq!(early.filter, EARLY);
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
    async fn closed_text_sets_status() {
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
        let refused = run.next().await;
        assert!(
            matches!(
                refused,
                Report::Refused {
                    refusal: bigbrotr_core::refusal::Refusal::ClosedRateLimited,
                    retry_after_s: None,
                    ..
                }
            ),
            "{refused:?}"
        );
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

    /// The `CLOSED` texts of `live_and_walk_read_closed_alike`, each with the status of the session it ends, by
    /// docs/spec/collect.md#sessions and the NIP-01 rule "a machine-readable single-word prefix followed by a `:`":
    /// a word with no `:`, in another case or unknown is no prefix, so the session ends `interrupted`. The texts are
    /// relay input: a failure names a case by its index, never by its text.
    fn closed_cases() -> Vec<(String, Status)> {
        let mut cases: Vec<(String, Status)> = [
            ("auth-required", Status::Interrupted),
            ("auth-required: sign in", Status::RefusedAuth),
            ("restricted:", Status::RefusedAuth),
            ("Auth-Required: sign in", Status::Interrupted),
            ("auth-required : sign in", Status::Interrupted),
            ("restricted", Status::Interrupted),
            ("", Status::Interrupted),
            ("bye", Status::Interrupted),
            ("not-a-prefix: x", Status::Interrupted),
            ("error: shutting down", Status::Interrupted),
            ("rate-limited", Status::Interrupted),
            ("rate-limited: slow down", Status::Refused),
        ]
        .map(|(t, s)| (t.to_owned(), s))
        .into();
        // Far above any human-readable text, below the message limit.
        cases.push((
            format!("restricted:{}", "x".repeat(100_000)),
            Status::RefusedAuth,
        ));
        cases
    }

    /// `["CLOSED",<sub>,<text>]`: the texts of `closed_cases` need no JSON escape.
    fn closed_msg(sub: &str, text: &str) -> String {
        format!(r#"["CLOSED","{sub}","{text}"]"#)
    }

    /// The live session of a scripted relay that the relay ends with `CLOSED` and `text`; with `stop`, the actor is
    /// stopped in the same wake. The ends of the live session, one or none, after the actor ended.
    async fn live_closed(text: &str, stop: bool) -> Vec<SessionEnd> {
        let (mut run, mut relay, _) = scripted().await;
        write(&mut relay, r#"["EOSE","live"]"#).await;
        let open = run.open().await;
        assert_eq!(open.method, Method::Live);
        write(&mut relay, &closed_msg("live", text)).await;
        if !stop {
            let (_, end) = run.until_end().await;
            assert_eq!(end.session, open.session);
            return vec![end];
        }
        ends_of(open.session, run.stop(Stop::Removed).await)
    }

    /// The history walk of one window on a history-only actor and a scripted relay, which answers its first `REQ`
    /// with `CLOSED` and `text`; with `stop`, the actor is stopped in the same wake. Then the relay sends the same
    /// `CLOSED` again, as to a subscription restarted on the relay: it answers nothing. The ends of the walk.
    async fn walk_closed(text: &str, stop: bool) -> Vec<SessionEnd> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut run = crate::common::actor::spawn_probe(listener.local_addr().unwrap());
        let w = Window {
            t_from: 1_000,
            t_to: 2_000,
        };
        run.actor.history(w, Class::Paged, SessionId(101), None);
        let (tcp, _) = bounded("dial", listener.accept()).await.unwrap();
        tcp.set_nodelay(true).unwrap();
        let mut relay = bounded("upgrade", tokio_tungstenite::accept_async(tcp))
            .await
            .unwrap();
        let req = read(&mut relay).await;
        let sub = req
            .strip_prefix(r#"["REQ",""#)
            .and_then(|r| r.split('"').next())
            .unwrap()
            .to_owned();
        write(&mut relay, &closed_msg(&sub, text)).await;
        if stop {
            return ends_of(SessionId(101), run.stop(Stop::Removed).await);
        }
        let (_, end) = run.until_end().await;
        assert_eq!((end.session, end.method), (SessionId(101), Method::Req));
        // The socket may be gone: the second `CLOSED` then never arrives, which answers nothing too.
        let _ = relay.send(Message::text(closed_msg(&sub, text))).await;
        let rest = run.stop(Stop::Clean).await;
        assert!(ends_of(SessionId(101), rest).is_empty());
        vec![end]
    }

    /// The ends of `session` among `reports`.
    fn ends_of(session: SessionId, reports: Vec<Report>) -> Vec<SessionEnd> {
        reports
            .into_iter()
            .filter_map(|r| match r {
                Report::SessionEnd(e) if e.session == session => Some(e),
                _ => None,
            })
            .collect()
    }

    /// Property (#1669): a live session and a history walk read one `CLOSED` text the same way, by its NIP-01 prefix
    /// (`Closed`): the same status for each text of `closed_cases`, also for a bare `auth-required` with no `:`,
    /// which ended a walk `refused_auth` and a live session `interrupted` before. A stop in the same wake as the
    /// `CLOSED` ends the session once, with that status or `interrupted`; a `CLOSED` repeated after the end answers
    /// nothing. Source of truth: the status rows of docs/spec/collect.md#sessions, written by hand in `closed_cases`.
    #[tokio::test(start_paused = true)]
    async fn live_and_walk_read_closed_alike() {
        for (i, (text, want)) in closed_cases().iter().enumerate() {
            let live = live_closed(text, false).await;
            let walk = walk_closed(text, false).await;
            assert_eq!((live[0].status, walk[0].status), (*want, *want), "case {i}");
            for ends in [live_closed(text, true).await, walk_closed(text, true).await] {
                let [end] = ends.as_slice() else {
                    panic!("case {i}: want one end, got {}", ends.len());
                };
                assert!(
                    end.status == *want || end.status == Status::Interrupted,
                    "case {i}: {:?}",
                    end.status
                );
            }
        }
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
            // The bad copies after the last good one give no report: the clock held, the actor checks them before
            // the stop.
            for _ in 0..TURNS {
                turn().await;
            }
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

    /// The next copy of the live session; any other report fails the test.
    async fn next_copy(run: &mut Run) -> Admitted {
        match run.next().await {
            Report::Copy { copy, .. } => copy,
            other => panic!("want a copy, got {other:?}"),
        }
    }

    /// Steps 7 and 8 of docs/spec/collect.md#verification with the policy and the lookup that collect gives in
    /// `Shared`: a kind at `skip` is counted before any check, so its copy with a false signature is `skipped` and
    /// not `bad_sig`, and goes to collect as the relay sent it (`Report::Skipped`: collect checks its id only,
    /// docs/spec/collect.md#dedupe-map, fill rule 4); a copy of an id whose fingerprint the lookup knows is `Check::Fingerprint`; a copy of that id
    /// with another, false signature gets the full check and is `bad_sig`; and the id is computed again also for a
    /// known id, so its true signature over changed content is `bad_id`. The lookup is filled while the actor runs,
    /// after the first copy passed the full check, as the dedupe map is (docs/spec/collect.md#dedupe-map): the actor
    /// reads it per copy. Source of truth: the steps of the spec, written here by hand, and the events signed by the
    /// replay fixtures, false only where the test breaks them.
    #[tokio::test(start_paused = true)]
    async fn admit_by_policy_and_fingerprint() {
        let events = fixtures::synthetic(8);
        let skip = events[0].kind;
        let mut kept = events.iter().filter(|e| e.kind != skip);
        let (known, unknown) = (kept.next().unwrap().clone(), kept.next().unwrap().clone());
        let policy = KindPolicy::new(&[(Selector::Kind(skip), Level::Skip)], Level::Full).unwrap();
        let map: Arc<Mutex<HashMap<EventId, [u8; 8]>>> = Arc::default();
        let lookup = Arc::clone(&map);
        let fingerprints: Fingerprints =
            Arc::new(move |id| lookup.lock().unwrap().get(id).copied());

        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let mut run = spawn_admitting(net.addr(0), policy, fingerprints);
        let open = run.open().await;
        assert_eq!(open.method, Method::Live);

        let mut skipped = events[0].clone();
        skipped.sig[0] ^= 1;
        net.publish(0, skipped.clone());
        net.publish(0, known.clone());
        match run.next().await {
            Report::Skipped(k) => assert_eq!((k.event, k.session), (skipped, open.session)),
            other => panic!("want the skipped copy, got {other:?}"),
        }
        let first = next_copy(&mut run).await;
        assert_eq!((first.event().id, first.check()), (known.id, Check::Full));
        map.lock().unwrap().insert(known.id, first.fingerprint());

        net.publish(0, known.clone());
        let mut forged = known.clone();
        forged.sig[0] ^= 1;
        net.publish(0, forged);
        let mut changed = known.clone();
        changed.content.push('!');
        net.publish(0, changed);
        // The last copy is new to the lookup: it arrives after every copy before it was admitted or counted.
        net.publish(0, unknown.clone());
        let again = next_copy(&mut run).await;
        assert_eq!(
            (again.event().id, again.check()),
            (known.id, Check::Fingerprint)
        );
        assert_eq!(again.fingerprint(), first.fingerprint());
        let last = next_copy(&mut run).await;
        assert_eq!((last.event().id, last.check()), (unknown.id, Check::Full));

        let rest = run.stop(Stop::Clean).await;
        let [Report::SessionEnd(end)] = rest.as_slice() else {
            panic!("{rest:?}");
        };
        assert_eq!(
            (end.session, end.status, end.found),
            (open.session, Status::Ok, 3)
        );
        let want: BTreeMap<String, u32> = [("skipped", 1), ("bad_sig", 1), ("bad_id", 1)]
            .into_iter()
            .map(|(k, n)| (k.to_owned(), n))
            .collect();
        assert_eq!(end.rejected, want);
    }

    /// Every session row names the kinds that admission drops (docs/spec/collect.md#sessions, the `filter` column;
    /// docs/spec/data.md#presence, "the kind of E not skipped in its filter"), the kinds as sorted closed runs, and the
    /// open and final rows of a session carry the same note. A walk whose row had no note proved the absence of a kind
    /// that it dropped. History asks for the kept kinds that relays store (docs/spec/collect.md#levels,
    /// docs/spec/config.md#filters): a REQ walk lists them when they are few (`default = "skip"`), else asks every
    /// kind; an ephemeral kind kept at `full` is kept from live only, so the note of a history row names it skipped;
    /// and with only ephemeral kinds kept, the walk asks for nothing and its note keeps no kind. A `neg` session asks
    /// and notes the same kinds as the walk (#2150: collect gives it a local set of those kinds only), and with no kind
    /// it covers its window with no request, as the walk (`no_kind_no_live_socket`). Kind 30024 (long-form content) is not
    /// ephemeral. Source of truth: the runs of each policy resolved here by hand from the two sections, the `REQ`
    /// filters that the replay relay received, and the events signed by the replay fixtures.
    #[tokio::test(start_paused = true)]
    async fn history_rows_note_the_skipped_kinds() {
        let key = &fixtures::keys()[0];
        let base = fixtures::SYNTHETIC_BASE;
        let note = fixtures::signed(key, base + 1, Kind(1), Vec::new(), "kept".to_owned());
        let long = fixtures::signed(
            key,
            base + 2,
            Kind(30_024),
            vec![vec!["d".to_owned(), "a".to_owned()]],
            "skipped".to_owned(),
        );
        let w = Window {
            t_from: base,
            t_to: base + 20,
        };
        let full = |k: u16| (Selector::Kind(Kind(k)), Level::Full);
        let skip = |k: u16| (Selector::Kind(Kind(k)), Level::Skip);
        // The policy; the note of the live row; the `kinds` of the walk and the note of the history rows; the copies of
        // the walk, and whether the relay served a kind at `skip` to it.
        let cases = [
            (
                KindPolicy::new(&[skip(30_024)], Level::Full).unwrap(),
                r#""skipped":[[20000,29999],[30024,30024]]"#,
                None,
                r#""skipped":[[20000,29999],[30024,30024]]"#,
                vec![note.id],
                true,
            ),
            (
                KindPolicy::new(&[full(1)], Level::Skip).unwrap(),
                r#""kept":[[1,1]]"#,
                Some(vec![Kind(1)]),
                r#""kept":[[1,1]]"#,
                vec![note.id],
                false,
            ),
            (
                KindPolicy::new(&[full(24_133)], Level::Full).unwrap(),
                r#""skipped":[[20000,24132],[24134,29999]]"#,
                None,
                r#""skipped":[[20000,29999]]"#,
                vec![long.id, note.id],
                false,
            ),
            (
                KindPolicy::new(&[full(1), full(24_133)], Level::Skip).unwrap(),
                r#""kept":[[1,1],[24133,24133]]"#,
                Some(vec![Kind(1)]),
                r#""kept":[[1,1]]"#,
                vec![note.id],
                false,
            ),
            (
                KindPolicy::new(&[full(24_133)], Level::Skip).unwrap(),
                r#""kept":[[24133,24133]]"#,
                Some(Vec::new()),
                r#""kept":[]"#,
                Vec::new(),
                false,
            ),
        ];
        for (policy, live_runs, kinds, runs, walked, skipped) in cases {
            let net = replay(config(vec![note.clone(), long.clone()], 1, Vec::new())).await;
            let mut run = spawn_admitting(net.addr(0), policy, Arc::new(|_| None));
            let live = run.open().await;
            assert!(live.filter.contains(live_runs), "{}", live.filter);
            let window = format!(r#""since":{},"until":{}"#, w.t_from, w.t_to - 1);
            let listed = kinds.as_ref().map_or(String::new(), |k| {
                let k: Vec<String> = k.iter().map(|k| k.0.to_string()).collect();
                format!(r#""kinds":[{}],"#, k.join(","))
            });
            let want = format!("{{{listed}{window},{runs}}}");

            run.actor.history(w, Class::Paged, SessionId(101), None);
            let (before, end) = to_end(&mut run, SessionId(101), &[UNKNOWN]).await;
            let opened: Vec<&str> = before
                .iter()
                .filter_map(|r| match r {
                    Report::SessionOpen(o) if o.session == SessionId(101) => Some(&*o.filter),
                    _ => None,
                })
                .collect();
            assert_eq!(opened, [want.as_str()]);
            assert_eq!(
                (end.method, end.status, end.window, &*end.filter),
                (Method::Req, Status::Ok, w, want.as_str())
            );
            let copied: Vec<EventId> = copies(&before).into_iter().map(|c| c.0).collect();
            assert_eq!(copied, walked);
            let rejected = BTreeMap::from([("skipped".to_owned(), 1)]);
            assert_eq!(
                end.rejected,
                if skipped { rejected } else { BTreeMap::new() }
            );
            // Each page that the relay got asks the kinds of the walk; a walk of no kind sends none.
            let pages: Vec<Option<Vec<Kind>>> = net
                .counters(0)
                .reqs
                .iter()
                .flat_map(|r| &r.filters)
                .filter(|f| f.since == Some(w.t_from))
                .map(|f| f.kinds.clone())
                .collect();
            let no_kind = kinds.as_ref().is_some_and(Vec::is_empty);
            assert_eq!(pages.is_empty(), no_kind, "{pages:?}");
            assert!(pages.iter().all(|p| *p == kinds), "{pages:?}");

            run.actor.history(w, Class::Nip77, SessionId(102), None);
            let (_, end) = to_end(&mut run, SessionId(102), &[]).await;
            assert_eq!(
                (end.method, end.status, end.window, &*end.filter),
                (Method::Neg, Status::Ok, w, want.as_str())
            );
            run.stop(Stop::Clean).await;
        }
    }

    /// Hostile: a relay that ignores the `kinds` of a walk (the tap takes the member out of each history `REQ`) serves
    /// a kind at `skip` all the same. Admission counts it `skipped` before the walk reads it, so it is no copy and no
    /// event out of the filter (docs/spec/collect.md#req-walk, rule 9 reads the copies), and the walk ends `ok` with
    /// the note of its kinds, as a walk that asks every kind. Race: the relay answers the first page with `CLOSED`
    /// (`error:`, no refusal): that walk ends `interrupted` and its final row keeps the kinds and the note of its open
    /// row; the next walk asks the kinds again on a new subscription id. Source of truth: the frames that the tap reads
    /// on the wire, and the runs of the policy resolved here by hand.
    #[tokio::test(start_paused = true)]
    async fn walk_kinds_ignored_or_closed() {
        let key = &fixtures::keys()[0];
        let base = fixtures::SYNTHETIC_BASE;
        let note = fixtures::signed(key, base + 1, Kind(1), Vec::new(), "kept".to_owned());
        let long = fixtures::signed(
            key,
            base + 2,
            Kind(30_024),
            vec![vec!["d".to_owned(), "a".to_owned()]],
            "skipped".to_owned(),
        );
        let w = Window {
            t_from: base,
            t_to: base + 20,
        };
        let policy =
            || KindPolicy::new(&[(Selector::Kind(Kind(1)), Level::Full)], Level::Skip).unwrap();
        let want = format!(
            r#"{{"kinds":[1],"since":{},"until":{},"kept":[[1,1]]}}"#,
            w.t_from,
            w.t_to - 1
        );
        let listed = r#","kinds":[1],"limit":"#;

        let net = replay(config(vec![note.clone(), long.clone()], 1, Vec::new())).await;
        let mut play = Play::pass();
        play.up = Box::new(move |text| {
            let history = text.starts_with(r#"["REQ""#) && !text.contains(r#""live""#);
            if history {
                Up::Pass(text.replace(listed, r#","limit":"#))
            } else {
                Up::Pass(text.to_owned())
            }
        });
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_admitting(tap.addr, policy(), Arc::new(|_| None));
        run.open().await;
        run.actor.history(w, Class::Paged, SessionId(101), None);
        let (before, end) = to_end(&mut run, SessionId(101), &[UNKNOWN]).await;
        assert!(
            tap.history()
                .iter()
                .any(|f| f.out && f.text.contains(listed)),
            "the walk did not list its kinds"
        );
        assert_eq!(
            (end.status, end.window, &*end.filter),
            (Status::Ok, w, want.as_str())
        );
        assert_eq!(copies(&before), [(note.id, Method::Req, 101)]);
        assert_eq!(end.rejected, BTreeMap::from([("skipped".to_owned(), 1)]));
        run.stop(Stop::Clean).await;

        let net = replay(config(vec![note.clone(), long], 1, Vec::new())).await;
        let mut play = Play::pass();
        let first = Arc::new(Mutex::new(true));
        play.up = Box::new(move |text| {
            let page = text.starts_with(r#"["REQ""#) && text.contains(listed);
            if page && std::mem::take(&mut *first.lock().unwrap()) {
                let sub = text.split('"').nth(3).unwrap_or_default();
                return Up::Answer(format!(r#"["CLOSED","{sub}","error: shutting down"]"#));
            }
            Up::Pass(text.to_owned())
        });
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_admitting(tap.addr, policy(), Arc::new(|_| None));
        run.open().await;
        run.actor.history(w, Class::Paged, SessionId(101), None);
        let (before, end) = to_end(&mut run, SessionId(101), &[UNKNOWN]).await;
        let opened: Vec<&str> = before
            .iter()
            .filter_map(|r| match r {
                Report::SessionOpen(o) if o.session == SessionId(101) => Some(&*o.filter),
                _ => None,
            })
            .collect();
        assert_eq!(opened, [want.as_str()]);
        assert_eq!(
            (end.status, end.window.is_empty(), &*end.filter),
            (Status::Interrupted, true, want.as_str())
        );
        run.actor.history(w, Class::Paged, SessionId(102), None);
        let (before, end) = to_end(&mut run, SessionId(102), &[UNKNOWN]).await;
        assert_eq!(
            (end.status, end.window, &*end.filter),
            (Status::Ok, w, want.as_str())
        );
        assert_eq!(copies(&before), [(note.id, Method::Req, 102)]);
        let subs: Vec<String> = tap
            .history()
            .iter()
            .filter(|f| f.out && f.text.contains(listed))
            .map(|f| f.head().1.to_owned())
            .collect();
        // The closed page, then the pages of the next walk: each on an id of its own.
        let ids: HashSet<&String> = subs.iter().collect();
        assert!(subs.len() > 1 && ids.len() == subs.len(), "{subs:?}");
        run.stop(Stop::Clean).await;
    }

    /// Hostile: a relay that ignores the `kinds` of a walk and stores ephemeral events serves one of a kind that the
    /// policy keeps (`20001 = "full"`), which history never lists (docs/spec/collect.md#levels): the walk lists only
    /// kind 1. The event is a copy of the walk, as on a walk over every kind, and no event out of the filter (rule 9),
    /// so the walk ends `ok` and covers its window; its row notes the kind skipped, so its absence stays unknown.
    /// Before the fix the copy was out of the filter, 1 of the 2 events of the page, and each walk of the window
    /// ended `violation` (the finding of #606 on the review of #1793). Race: the event lies at the oldest second of
    /// the page, which rule 2 asks again: the relay serves it twice, and it is one copy. Restricted: the walk `REQ`
    /// on the wire names no ephemeral kind. Source of truth: the frames that the tap reads on the wire, the events
    /// signed by the replay fixtures, and rules 2 and 9 by hand.
    #[tokio::test(start_paused = true)]
    async fn walk_kept_ephemeral_is_a_copy() {
        let key = &fixtures::keys()[0];
        let base = fixtures::SYNTHETIC_BASE;
        let ephemeral = fixtures::signed(key, base + 1, Kind(20_001), Vec::new(), "e".to_owned());
        let note = fixtures::signed(key, base + 2, Kind(1), Vec::new(), "kept".to_owned());
        let w = Window {
            t_from: base,
            t_to: base + 20,
        };
        let policy = KindPolicy::new(
            &[
                (Selector::Kind(Kind(1)), Level::Full),
                (Selector::Kind(Kind(20_001)), Level::Full),
            ],
            Level::Skip,
        )
        .unwrap();
        let listed = r#","kinds":[1],"limit":"#;
        let net = replay(config(vec![ephemeral.clone(), note.clone()], 1, Vec::new())).await;
        let mut play = Play::pass();
        play.up = Box::new(move |text| {
            let history = text.starts_with(r#"["REQ""#) && !text.contains(r#""live""#);
            if history {
                Up::Pass(text.replace(listed, r#","limit":"#))
            } else {
                Up::Pass(text.to_owned())
            }
        });
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_admitting(tap.addr, policy, Arc::new(|_| None));
        run.open().await;
        run.actor.history(w, Class::Paged, SessionId(101), None);
        let (before, end) = to_end(&mut run, SessionId(101), &[UNKNOWN]).await;
        let pages: Vec<String> = tap
            .history()
            .iter()
            .filter(|f| f.out && f.head().0 == "REQ" && f.text.contains(r#""since""#))
            .map(|f| f.text.clone())
            .collect();
        assert!(
            pages.len() > 1 && pages.iter().all(|p| p.contains(listed)),
            "{pages:?}"
        );
        // The ephemeral event at the oldest second was served by each page down to it.
        let served = tap
            .history()
            .iter()
            .filter(|f| !f.out && f.head().0 == "EVENT" && f.text.contains(r#""kind":20001"#))
            .count();
        assert!(served >= 2, "{served}");
        let want = format!(
            r#"{{"kinds":[1],"since":{},"until":{},"kept":[[1,1]]}}"#,
            w.t_from,
            w.t_to - 1
        );
        assert_eq!(
            (end.status, end.window, &*end.filter),
            (Status::Ok, w, want.as_str())
        );
        // Newest first (NIP-01).
        assert_eq!(
            copies(&before),
            [
                (note.id, Method::Req, 101),
                (ephemeral.id, Method::Req, 101)
            ]
        );
        assert!(end.rejected.is_empty(), "{:?}", end.rejected);
        run.stop(Stop::Clean).await;
    }

    /// A policy that keeps no kind gets no live part: its live `REQ` would ask `"kinds":[]`, which some relays read as
    /// every kind, so live asks nothing, as a walk of no kind sends no page (`walk::no_kind_asks_nothing`). Hostile:
    /// the tap plays such a relay, it takes an empty `kinds` out of each request, and the relay holds a stored event
    /// and pushes one live. The actor opens no live socket and sends no live `REQ`, so no live row comes. Its history
    /// part asks nothing either: a NIP-77 session over the window sends no `COUNT` and no `NEG-OPEN`, as their
    /// `"kinds":[]` would ask every kind too (#2150), so it opens no socket, and it ends `ok`, covers its window and
    /// notes every kind skipped (`"kept":[]`). Race: the stop comes after a live event was pushed, and ends the actor with no live row. Source of
    /// truth: the upgrades and the requests that the replay relay counts, the frames that the tap reads on the wire,
    /// and the policy resolved here by hand.
    #[tokio::test(start_paused = true)]
    async fn no_kind_no_live_socket() {
        let key = &fixtures::keys()[0];
        let base = fixtures::SYNTHETIC_BASE;
        let stored = fixtures::signed(key, base + 1, Kind(1), Vec::new(), "stored".to_owned());
        let pushed = fixtures::signed(key, base + 2, Kind(1), Vec::new(), "pushed".to_owned());
        let w = Window {
            t_from: base,
            t_to: base + 20,
        };
        let net = replay(config(vec![stored], 1, Vec::new())).await;
        let mut play = Play::pass();
        play.up = Box::new(|text| Up::Pass(text.replace(r#""kinds":[],"#, "")));
        let tap = Tap::play(net.addr(0), play).await;
        let policy = KindPolicy::all(Level::Skip);
        let mut run = spawn_admitting(tap.addr, policy, Arc::new(|_| None));

        run.actor.history(w, Class::Nip77, SessionId(102), None);
        let (before, end) = to_end(&mut run, SessionId(102), &[]).await;
        let want = format!(
            r#"{{"kinds":[],"since":{},"until":{},"kept":[]}}"#,
            w.t_from,
            w.t_to - 1
        );
        assert_eq!(
            (end.method, end.status, end.window, &*end.filter),
            (Method::Neg, Status::Ok, w, want.as_str())
        );
        let sent: Vec<String> = tap
            .history()
            .into_iter()
            .filter(|f| f.out)
            .map(|f| f.head().0.to_owned())
            .collect();
        assert!(
            !sent.iter().any(|h| h == "COUNT" || h == "NEG-OPEN"),
            "{sent:?}"
        );
        net.publish(0, pushed);
        let rest = run.stop(Stop::Clean).await;
        let live: Vec<&Report> = before
            .iter()
            .chain(&rest)
            .filter(|r| match r {
                Report::SessionOpen(o) => o.method == Method::Live,
                Report::SessionEnd(e) => e.method == Method::Live,
                Report::Copy { .. } => true,
                _ => false,
            })
            .collect();
        assert!(live.is_empty(), "{live:?}");
        let c = net.counters(0);
        assert!(c.upgrades.is_empty(), "no socket: {:?}", c.upgrades);
        let subs: Vec<&str> = c.reqs.iter().map(|r| r.sub.as_str()).collect();
        assert!(!subs.contains(&"live"), "{subs:?}");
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
        assert_eq!(
            end.filter,
            r#"{"limit":0,"skipped":[[20000,29999]],"gap":"message_limit"}"#
        );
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
            Some(front) => spawn_wss(front.addr, limits()),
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
        run.actor.history(w, Class::Paged, SessionId(101), None);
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

    /// Property (#1029): a copy that fails admission gives its permit back at once. The relay sends A, then B with a
    /// broken signature, then C; with the copies of A and C held, the live pool holds exactly their bytes, so B's
    /// permit went back when B was rejected. Source of truth: the event B written here, its signature changed; the
    /// permits of the copies.
    #[tokio::test(start_paused = true)]
    async fn rejected_copy_gives_its_permit_back() {
        let mut corpus = fixtures::synthetic(3);
        corpus[1].sig[0] ^= 1;
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);
        run.open().await;
        for e in &corpus {
            net.publish(0, e.clone());
        }
        let mut held = Vec::new();
        for e in [&corpus[0], &corpus[2]] {
            let Report::Copy { copy, permit } = run.next().await else {
                panic!("want a copy");
            };
            assert_eq!(copy.event().id, e.id);
            held.push(permit);
        }
        let bytes: u64 = held.iter().map(|p| p.bytes()).sum();
        assert_eq!(run.pool.in_use(PoolKind::Live), bytes);
        let rest = run.stop(Stop::Clean).await;
        let end = rest
            .iter()
            .find_map(|r| match r {
                Report::SessionEnd(e) => Some(e),
                _ => None,
            })
            .unwrap();
        assert_eq!(end.rejected.get("bad_sig"), Some(&1));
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
        run.actor
            .history(windows[0], Class::Paged, SessionId(101), None);
        run.actor.fetch(vec![fetched], SessionId(101));
        run.actor
            .history(windows[1], Class::Paged, SessionId(102), None);
        run.actor
            .history(windows[2], Class::Paged, SessionId(103), None);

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
            // Every kind is kept, the ephemeral ones too, which history never asks for (docs/spec/collect.md#levels).
            assert_eq!(
                end.filter,
                format!(
                    r#"{{"since":{},"until":{},"skipped":[[20000,29999]]}}"#,
                    w.t_from,
                    w.t_to - 1
                )
            );
            assert_eq!((end.pages, end.messages, end.found), (1, 1, 0));
            if id == 101 {
                // The fetch, between the first and the second window: the relay holds nothing.
                let Report::Fetched {
                    session, missed, ..
                } = run.next().await
                else {
                    panic!("want the end of the fetch");
                };
                assert_eq!((session, missed), (SessionId(101), vec![fetched]));
            }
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
            turn().await;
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
        run.actor.history(a, Class::Paged, SessionId(101), None);
        run.actor.history(b, Class::Paged, SessionId(102), None);
        // The clock is held while the test yields, so the `EOSE` of A, 13 bytes, is not out yet when the `REQ` of A
        // is counted, and the event is pushed to the open subscription of A.
        for _ in 0..1_000 {
            if net.counters(0).reqs.len() == 2 {
                break;
            }
            turn().await;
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
    /// copy of its session. Each filter is a request under the host ceiling: the live `REQ` and the test fill the
    /// ceiling first, so no filter goes out before that minute has passed. Source of truth: the `REQ`s that the replay
    /// relay counts, and the time of each.
    #[tokio::test(start_paused = true)]
    async fn fetch_splits_500() {
        let corpus = fixtures::synthetic(1_200);
        let net = replay(config(corpus.clone(), 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);
        assert_eq!(run.open().await.method, Method::Live);

        // The live `REQ` took one slot of the minute; the test takes the rest.
        for _ in 1..REQUESTS_PER_MINUTE {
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
        // The minute of the ceiling starts at the live `REQ`, the first request.
        let full = c.requests[0];
        for &i in &fetched {
            assert_eq!(c.reqs[i].filters.len(), 1);
            assert!(
                c.requests[i] >= full + Duration::from_secs(60),
                "a filter went out over the full ceiling"
            );
        }
    }

    /// `n` slots of the minute of the host ceiling, taken by the test before the actor runs.
    fn take_slots(run: &Run, n: u32) {
        for _ in 0..n {
            let _slot = run.table.try_request(&run.url).unwrap();
        }
    }

    /// The reports up to the end of session `session`; each spot check of it is answered with `check`.
    async fn to_end(
        run: &mut Run,
        session: SessionId,
        check: &[EventId],
    ) -> (Vec<Report>, SessionEnd) {
        let mut before = Vec::new();
        loop {
            match run.next().await {
                Report::Checkpoint { session: of, .. } if of == session => {
                    run.actor.check(session, check.to_vec());
                }
                Report::SessionEnd(e) if e.session == session => return (before, e),
                other => before.push(other),
            }
        }
    }

    /// An id that no relay of the tests holds: a spot check of it passes.
    const UNKNOWN: EventId = EventId([9; 32]);

    /// #1784 on a replay relay: the window `[s, u)` holds E, of kind 30024 at `skip`, at its oldest second `s`, and
    /// F, of kind 1, 3 s above it. The walk asks every kind, so the relay serves E: E moves the boundary to `s`, and
    /// the page of only E at `s` completes that second, so `until` falls below `since` and the walk ends `ok` with
    /// `t_from = s`.
    /// E is counted `skipped` once, though rule 2 asks its second twice, and only F is a copy. Race: the relay ends the
    /// page of only E with `CLOSED` (`error:`): the walk ends `interrupted` and covers nothing, as no check passed, and
    /// the next walk of the window covers it. Hostile: a walk that lists its kept kinds gets E from a relay that ignores
    /// `kinds`, and reads the same pages. Source of truth: rules 2, 3 and 9 of docs/spec/collect.md#req-walk by hand,
    /// the frames that the tap reads on the wire, and the events signed by the replay fixtures.
    #[tokio::test(start_paused = true)]
    async fn skipped_copy_at_the_oldest_second() {
        let key = &fixtures::keys()[0];
        let base = fixtures::SYNTHETIC_BASE;
        let e = fixtures::signed(
            key,
            base,
            Kind(30_024),
            vec![vec!["d".to_owned(), "a".to_owned()]],
            "skipped".to_owned(),
        );
        let f = fixtures::signed(key, base + 3, Kind(1), Vec::new(), "kept".to_owned());
        let w = Window {
            t_from: base,
            t_to: base + 20,
        };
        let policy = || {
            KindPolicy::new(&[(Selector::Kind(Kind(30_024)), Level::Skip)], Level::Full).unwrap()
        };
        let skipped_once = BTreeMap::from([("skipped".to_owned(), 1)]);

        let net = replay(config(vec![e.clone(), f.clone()], 1, Vec::new())).await;
        let mut run = spawn_admitting(net.addr(0), policy(), Arc::new(|_| None));
        run.open().await;
        run.actor.history(w, Class::Paged, SessionId(101), None);
        let (before, end) = to_end(&mut run, SessionId(101), &[UNKNOWN]).await;
        assert_eq!((end.status, end.window), (Status::Ok, w));
        assert_eq!(copies(&before), [(f.id, Method::Req, 101)]);
        assert_eq!(end.rejected, skipped_once);
        // F and E; E alone at `s`, which completes it, so `until` falls below `since`; the spot check.
        assert_eq!((end.pages, end.found), (3, 1));
        run.stop(Stop::Clean).await;

        let net = replay(config(vec![e.clone(), f.clone()], 1, Vec::new())).await;
        let mut play = Play::pass();
        let eoses = Mutex::new(0);
        play.down = Box::new(move |text| {
            if !text.starts_with(r#"["EOSE","h"#) {
                return Some(text.to_owned());
            }
            let mut n = eoses.lock().unwrap();
            *n += 1;
            // The second page of the first walk: only E.
            if *n == 2 {
                let sub = text.split('"').nth(3).unwrap_or_default();
                return Some(format!(r#"["CLOSED","{sub}","error: shutting down"]"#));
            }
            Some(text.to_owned())
        });
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_admitting(tap.addr, policy(), Arc::new(|_| None));
        run.open().await;
        run.actor.history(w, Class::Paged, SessionId(101), None);
        let (before, end) = to_end(&mut run, SessionId(101), &[UNKNOWN]).await;
        assert_eq!(
            (end.status, end.window.is_empty()),
            (Status::Interrupted, true)
        );
        assert_eq!(copies(&before), [(f.id, Method::Req, 101)]);
        assert_eq!(end.rejected, skipped_once);
        run.actor.history(w, Class::Paged, SessionId(102), None);
        let (before, end) = to_end(&mut run, SessionId(102), &[UNKNOWN]).await;
        assert_eq!((end.status, end.window), (Status::Ok, w));
        assert_eq!(copies(&before), [(f.id, Method::Req, 102)]);
        assert_eq!(end.rejected, skipped_once);
        run.stop(Stop::Clean).await;

        // Hostile: the walk lists its one kept kind, and the relay ignores `kinds` (the tap takes the member out), so
        // it serves E all the same: the same pages, and E is `skipped`, not out of the filter (rule 9).
        let listed = r#","kinds":[1],"limit":"#;
        let net = replay(config(vec![e, f.clone()], 1, Vec::new())).await;
        let mut play = Play::pass();
        play.up = Box::new(move |text| {
            let history = text.starts_with(r#"["REQ""#) && !text.contains(r#""live""#);
            if history {
                Up::Pass(text.replace(listed, r#","limit":"#))
            } else {
                Up::Pass(text.to_owned())
            }
        });
        let tap = Tap::play(net.addr(0), play).await;
        let kept_one =
            KindPolicy::new(&[(Selector::Kind(Kind(1)), Level::Full)], Level::Skip).unwrap();
        let mut run = spawn_admitting(tap.addr, kept_one, Arc::new(|_| None));
        run.open().await;
        run.actor.history(w, Class::Paged, SessionId(101), None);
        let (before, end) = to_end(&mut run, SessionId(101), &[UNKNOWN]).await;
        let pages: Vec<String> = tap
            .history()
            .into_iter()
            .filter(|f| f.out && f.text.contains(r#""since":"#))
            .map(|f| f.text)
            .collect();
        assert!(
            pages.len() == 2 && pages.iter().all(|p| p.contains(listed)),
            "{pages:?}"
        );
        assert_eq!((end.status, end.window), (Status::Ok, w));
        assert_eq!(copies(&before), [(f.id, Method::Req, 101)]);
        assert_eq!(end.rejected, skipped_once);
        assert_eq!((end.pages, end.found), (3, 1));
        run.stop(Stop::Clean).await;
    }

    /// #2150: each copy of a kind at `skip` that a relay stores goes to collect as `Report::Skipped`, with the event as
    /// the relay sent it and the permit of its bytes, so that collect holds its id 48 h as skipped
    /// (docs/spec/collect.md#dedupe-map, fill rule 4); an ephemeral copy at `skip` never does, as no NIP-77 set lists
    /// one. The window holds R, of kind 7 at `skip`, P, of kind 20001 at `skip`, and N, of kind 1 at `full`. Restricted:
    /// a policy whose only kind at `skip` is ephemeral reports no copy at all, and parses no copy again. Hostile: R2 has
    /// the id of N under kind 7 (a forged id): it goes to collect as the relay sent it, as the id is not checked here,
    /// and `Map::skip` computes it (`admit::tests::skipped_forged_id_not_held`). Source of truth: the events signed by
    /// the replay fixtures and the policy resolved here by hand.
    #[tokio::test(start_paused = true)]
    async fn skipped_copy_reported() {
        let key = &fixtures::keys()[0];
        let base = fixtures::SYNTHETIC_BASE;
        let ephemeral = fixtures::signed(key, base + 1, Kind(20_001), Vec::new(), "e".to_owned());
        let note = fixtures::signed(key, base + 2, Kind(1), Vec::new(), "kept".to_owned());
        let reaction = fixtures::signed(key, base + 3, Kind(7), Vec::new(), "+".to_owned());
        let mut forged = fixtures::signed(key, base + 4, Kind(7), Vec::new(), "-".to_owned());
        forged.id = note.id;
        let w = Window {
            t_from: base,
            t_to: base + 20,
        };
        let corpus = vec![ephemeral.clone(), note.clone(), reaction.clone()];
        let skipped = |reports: &[Report]| -> Vec<(Event, u64)> {
            reports
                .iter()
                .filter_map(|r| match r {
                    Report::Skipped(k) => {
                        assert!(k.permit.bytes() > 0, "the permit of its bytes");
                        Some((k.event.clone(), k.session.0))
                    }
                    _ => None,
                })
                .collect()
        };

        let policy = KindPolicy::new(
            &[
                (Selector::Kind(Kind(7)), Level::Skip),
                (Selector::Kind(Kind(20_001)), Level::Skip),
            ],
            Level::Full,
        )
        .unwrap();
        let mut with_forged = corpus.clone();
        with_forged.push(forged.clone());
        let net = replay(config(with_forged, 1, Vec::new())).await;
        let mut run = spawn_admitting(net.addr(0), policy, Arc::new(|_| None));
        run.open().await;
        run.actor.history(w, Class::Paged, SessionId(101), None);
        let (before, end) = to_end(&mut run, SessionId(101), &[UNKNOWN]).await;
        assert_eq!((end.status, end.window), (Status::Ok, w));
        assert_eq!(copies(&before), [(note.id, Method::Req, 101)]);
        let mut got = skipped(&before);
        got.sort_by_key(|(e, _)| e.created_at);
        got.dedup();
        assert_eq!(got, [(reaction.clone(), 101), (forged, 101)]);
        run.stop(Stop::Clean).await;

        let only_ephemeral =
            KindPolicy::new(&[(Selector::Kind(Kind(20_001)), Level::Skip)], Level::Full).unwrap();
        let net = replay(config(corpus, 1, Vec::new())).await;
        let mut run = spawn_admitting(net.addr(0), only_ephemeral, Arc::new(|_| None));
        run.open().await;
        run.actor.history(w, Class::Paged, SessionId(101), None);
        let (before, end) = to_end(&mut run, SessionId(101), &[UNKNOWN]).await;
        assert_eq!(end.status, Status::Ok);
        assert_eq!(skipped(&before), []);
        assert_eq!(
            copies(&before),
            [(reaction.id, Method::Req, 101), (note.id, Method::Req, 101)]
        );
        assert_eq!(end.rejected, BTreeMap::from([("skipped".to_owned(), 1)]));
        run.stop(Stop::Clean).await;
    }

    /// The host ceiling holds for every request of the actor, of its live part and of its history part together
    /// (docs/spec/collect.md#req-walk, rule 6): the live `REQ`, the recovery `REQ` and a walk of 2,000 events at 50 a
    /// page (a tap cuts each page), asked at once, reach the relay at most 18 in any minute, and each took a slot: the
    /// relay counts as many requests as the table gave. The requests past the first 18 wait for room, one longer than
    /// the silence limit, and the walk still ends `ok`: the silence clock does not run while a request waits for
    /// room. Source of truth: the request times that the replay relay counts, and the ceiling of the spec by hand.
    #[tokio::test(start_paused = true)]
    async fn requests_take_a_slot() {
        let net = replay(config(fixtures::synthetic(2_000), 1, Vec::new())).await;
        let tap = Tap::spawn(net.addr(0), Some(50)).await;
        let mut run = spawn_at(Some(tap.addr), Some(BASE_MS));
        let w = Window {
            t_from: fixtures::SYNTHETIC_BASE,
            t_to: fixtures::SYNTHETIC_BASE + 2_000,
        };
        run.actor.history(w, Class::Paged, SessionId(101), None);
        let (_, end) = to_end(&mut run, SessionId(101), &[UNKNOWN]).await;
        assert_eq!((end.status, end.window), (Status::Ok, w));
        assert!(end.pages >= 40, "{} pages", end.pages);

        let times = net.counters(0).requests;
        // The live `REQ`, the recovery, and the pages and the spot check of the walk, each answered with `EOSE`.
        assert_eq!(times.len(), 2 + usize::try_from(end.pages).unwrap());
        assert_eq!(
            run.metrics.requests.get(),
            u64::try_from(times.len()).unwrap(),
            "a request without a slot"
        );
        assert_eq!(
            most_in_a_minute(&times),
            usize::try_from(REQUESTS_PER_MINUTE).unwrap()
        );
        let longest = times.windows(2).map(|t| t[1] - t[0]).max().unwrap();
        assert!(
            longest > Duration::from_secs(u64::from(limits().silent_s)),
            "no request waited longer than the silence limit: {longest:?}"
        );
    }

    /// Every kind of request of the actor takes a slot (docs/spec/collect.md#req-walk, rule 6): the live `REQ`, the
    /// one that replaces it when the relay ignores `limit:0` (the tap drops the limit), the recovery `REQ`, the pages
    /// and the spot check of a walk, a body fetch, the `COUNT` and the `NEG-OPEN` of a NIP-77 session, and the steps
    /// of a probe. The requests on the wire equal the slots that the table gave, so none went out past it; the
    /// frames that are no request (`CLOSE`, `NEG-MSG`, `NEG-CLOSE`) take none. Source of truth: the frames that the
    /// tap reads on the wire, with no code of the actor.
    #[tokio::test(start_paused = true)]
    async fn every_request_takes_a_slot() {
        let corpus = fixtures::synthetic(20);
        let net = replay(config(corpus.clone(), 1, Vec::new())).await;
        let mut play = Play::pass();
        play.up = Box::new(|text| {
            Up::Pass(text.replace(r#"["REQ","live",{"limit":0}]"#, r#"["REQ","live",{}]"#))
        });
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_at(Some(tap.addr), Some(BASE_MS));
        // The live session starts at the `EOSE` of the replacement, which asks from the first `EOSE` on.
        loop {
            if let Report::SessionOpen(o) = run.next().await
                && o.method == Method::Live
            {
                assert!(o.filter.contains(r#""start":"since""#), "{}", o.filter);
                break;
            }
        }
        let w = Window {
            t_from: fixtures::SYNTHETIC_BASE,
            t_to: fixtures::SYNTHETIC_BASE + 20,
        };
        run.actor.history(w, Class::Paged, SessionId(101), None);
        assert_eq!(
            to_end(&mut run, SessionId(101), &[UNKNOWN]).await.1.status,
            Status::Ok
        );
        run.actor.fetch(vec![corpus[0].id, UNKNOWN], SessionId(102));
        loop {
            if let Report::Fetched { missed, .. } = run.next().await {
                assert_eq!(missed, [UNKNOWN]);
                break;
            }
        }
        run.actor.history(w, Class::Nip77, SessionId(103), None);
        assert_eq!(
            to_end(&mut run, SessionId(103), &[]).await.1.status,
            Status::Ok
        );
        let probed = run.actor.probe(vec![UNKNOWN]);
        tokio::time::timeout(Duration::from_secs(3_600), probed)
            .await
            .unwrap()
            .unwrap();

        let mut kinds: BTreeMap<&str, u64> = BTreeMap::new();
        let log = tap.log();
        for f in log.iter().filter(|f| f.out) {
            let kind = match f.head() {
                ("REQ", "live") if f.text.contains("since") => "live replacing",
                ("REQ", "live") => "live",
                ("REQ", "gap") => "recovery",
                ("REQ", _) if f.text.contains(r#""ids""#) => "ids",
                ("REQ", _) => "page or probe step",
                ("COUNT", _) => "count",
                ("NEG-OPEN", _) => "neg-open",
                _ => continue,
            };
            *kinds.entry(kind).or_default() += 1;
        }
        let names: Vec<&str> = kinds.keys().copied().collect();
        assert_eq!(
            names,
            [
                "count",
                "ids",
                "live",
                "live replacing",
                "neg-open",
                "page or probe step",
                "recovery"
            ]
        );
        assert_eq!(
            run.metrics.requests.get(),
            kinds.values().sum::<u64>(),
            "requests on the wire {kinds:?}"
        );
    }

    /// The live part and the history part ask for the one slot left in the minute at once: the live `REQ`, the
    /// recovery `REQ` and the first page of a walk. One of them goes out, the others wait for the minute to pass, then
    /// every request goes out and both parts work: the live session starts, and the walk ends `ok`. Source of
    /// truth: the request times that the replay relay counts.
    #[tokio::test(start_paused = true)]
    async fn two_parts_race_for_one_slot() {
        let net = replay(config(fixtures::synthetic(20), 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), Some(BASE_MS));
        let full = Instant::now();
        take_slots(&run, REQUESTS_PER_MINUTE - 1);
        let w = Window {
            t_from: fixtures::SYNTHETIC_BASE,
            t_to: fixtures::SYNTHETIC_BASE + 20,
        };
        run.actor.history(w, Class::Paged, SessionId(101), None);
        let (before, end) = to_end(&mut run, SessionId(101), &[]).await;
        assert_eq!(end.status, Status::Ok);
        // The live session opens at the `EOSE` of its `REQ`, before the end of the walk or after.
        let is_live = |r: &Report| matches!(r, Report::SessionOpen(o) if o.method == Method::Live);
        let mut live = before.iter().any(is_live);
        while !live {
            live = is_live(&run.next().await);
        }
        let times = net.counters(0).requests;
        let in_first_minute = times
            .iter()
            .filter(|t| **t < full + Duration::from_secs(60))
            .count();
        assert_eq!(in_first_minute, 1, "{times:?}");
        // The live `REQ`, the recovery, the pages of the walk.
        assert_eq!(times.len(), 2 + usize::try_from(end.pages).unwrap());
        assert_eq!(
            run.metrics.requests.get(),
            u64::from(REQUESTS_PER_MINUTE - 1) + u64::try_from(times.len()).unwrap()
        );
    }

    /// Holds the clock until the status of the actor of `run` says `want` of its wait for the host
    /// (`Status::host_wait`), and the table says the same (`Table::holding`).
    async fn host_wait_is(run: &Run, want: bool) {
        for _ in 0..10 * TURNS {
            if run.actor.status().host_wait == want && run.table.holding(&run.url) == want {
                return;
            }
            turn().await;
        }
        panic!("the status and the table never said host_wait {want}");
    }

    /// The window of the first 20 events of `fixtures::synthetic`: one page.
    fn twenty() -> Window {
        Window {
            t_from: fixtures::SYNTHETIC_BASE,
            t_to: fixtures::SYNTHETIC_BASE + 20,
        }
    }

    /// Box 2 of #1869 (docs/spec/flow.md#status, the bottleneck rule, step 3): the host of a replay relay has spent
    /// its request ceiling, the 18 slots of the minute that the test took. The walk of a due window waits for its
    /// slot, and the status of the actor says that it waits for its host until the slot comes at the end of the
    /// minute, then no more. Source of truth: the request times that the replay relay counts, and the minute of the
    /// test's slots.
    #[tokio::test(start_paused = true)]
    async fn history_waits_for_host() {
        let net = replay(config(fixtures::synthetic(20), 1, Vec::new())).await;
        let mut run = spawn_probe(net.addr(0));
        let full = Instant::now();
        take_slots(&run, REQUESTS_PER_MINUTE);
        assert!(!run.actor.status().host_wait);
        run.actor
            .history(twenty(), Class::Paged, SessionId(101), None);
        assert_eq!(run.open().await.session, SessionId(101));
        host_wait_is(&run, true).await;
        assert_eq!(net.counters(0).upgrades.len(), 1);
        advance_to(full, Duration::from_secs(59)).await;
        assert!(run.actor.status().host_wait);
        assert!(net.counters(0).requests.is_empty());

        let (_, end) = to_end(&mut run, SessionId(101), &[]).await;
        assert_eq!((end.status, end.found), (Status::Ok, 20));
        assert!(net.counters(0).requests[0] >= full + Duration::from_secs(60));
        host_wait_is(&run, false).await;
    }

    /// The 12 new connections of the hour of the relay of `run`, taken now, at `at` (docs/spec/collect.md#limits).
    fn spend_relay(run: &Run, at: SocketAddr) {
        for _ in 0..CONNECTIONS_PER_RELAY {
            drop(run.table.try_admit(&run.url, &[at], Socket::Other).unwrap());
        }
    }

    /// The 60 new connections of the hour of the host of `run`, taken now by 5 other relays of the host, 12 each, at
    /// `at`: the relay of `run` has all of its own.
    fn spend_host(run: &Run, at: SocketAddr) {
        for port in 1..=CONNECTIONS_PER_HOST / CONNECTIONS_PER_RELAY {
            let other = canonical(&format!("ws://{}:{port}", run.url.host())).unwrap();
            assert_ne!(other, run.url);
            for _ in 0..CONNECTIONS_PER_RELAY {
                drop(run.table.try_admit(&other, &[at], Socket::Other).unwrap());
            }
        }
    }

    /// The start of the UTC clock hour of `BASE_MS`, in Unix milliseconds: the new connections of a relay and of a
    /// host count in the UTC clock hour (docs/spec/collect.md#limits). `BASE_MS` is 860 s into it: 1,700,000,060 s =
    /// 472,222 h + 860 s.
    const HOUR_MS: i64 = (1_700_000_060 - 860) * 1_000;
    /// The time from `BASE_MS` to the end of its hour.
    const REST_OF_HOUR: Duration = Duration::from_secs(3_600 - 860);

    /// The dial of the history socket waits for the new connections of the UTC hour that `spend` took: the due request
    /// waits for its host, and the status says so until the next hour lets the dial through, then no more. Each new
    /// connection of the table goes to the role once, with its hour: those that `spend` took in the hour of the start,
    /// and the dial of the actor in the next hour (box 2 of #2048). Source of truth: the upgrade times that the replay
    /// relay counts, the hour of the test's start by hand, and the connections that the table counted.
    async fn dial_waits_for_host(spend: fn(&Run, SocketAddr)) {
        let net = replay(config(fixtures::synthetic(20), 1, Vec::new())).await;
        let mut run = spawn_probe(net.addr(0));
        let mut counted = run.table.new_connections();
        let spent = Instant::now();
        assert_eq!(run.clock.unix_ms(), HOUR_MS + 860_000);
        spend(&run, net.addr(0));
        run.actor
            .history(twenty(), Class::Paged, SessionId(101), None);
        assert_eq!(run.open().await.session, SessionId(101));
        host_wait_is(&run, true).await;
        advance_to(spent, REST_OF_HOUR - Duration::from_secs(1)).await;
        assert!(run.actor.status().host_wait);
        assert!(net.counters(0).upgrades.is_empty());

        let (_, end) = to_end(&mut run, SessionId(101), &[]).await;
        assert_eq!((end.status, end.found), (Status::Ok, 20));
        assert!(net.counters(0).upgrades[0] >= spent + REST_OF_HOUR);
        host_wait_is(&run, false).await;
        let mut hours = Vec::new();
        while let Ok(new) = counted.try_recv() {
            hours.push(new.hour_ms);
        }
        let opened = usize::try_from(run.metrics.connections_opened.get()).unwrap();
        assert_eq!(hours.len(), opened);
        assert_eq!(hours.pop(), Some(HOUR_MS + 3_600_000));
        assert!(hours.iter().all(|h| *h == HOUR_MS), "{hours:?}");
    }

    /// Box 2 of #2048, the live part: the live dial of an actor goes to the role once, with its relay and the UTC hour
    /// of the start. The dials of an actor whose name has no address end at the lookup, before the table: they give
    /// none. Source of truth: the upgrades that the replay relay counts, the lookups that the resolver saw, and the
    /// hour of the test's start by hand.
    #[tokio::test(start_paused = true)]
    async fn live_dial_counted_once() {
        let net = replay(config(fixtures::synthetic(2), 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);
        let mut counted = run.table.new_connections();
        assert_eq!(run.open().await.method, Method::Live);
        let new = counted.try_recv().unwrap();
        assert_eq!((new.relay, new.hour_ms), (run.url.clone(), HOUR_MS));
        assert!(counted.try_recv().is_err());
        assert_eq!(net.counters(0).upgrades.len(), 1);

        let mut nowhere = spawn(None, None);
        let mut none = nowhere.table.new_connections();
        for _ in 0..3 {
            nowhere.lookups.recv().await.unwrap();
        }
        assert!(none.try_recv().is_err());
        assert_eq!(nowhere.metrics.connections_opened.get(), 0);
    }

    /// The history dial waits for the 12 new connections of the hour of its relay (`dial_waits_for_host`).
    #[tokio::test(start_paused = true)]
    async fn history_dial_waits_for_host() {
        dial_waits_for_host(spend_relay).await;
    }

    /// The history dial waits for the 60 new connections of the hour of its host, which the other relays of the host
    /// took (`dial_waits_for_host`).
    #[tokio::test(start_paused = true)]
    async fn history_dial_waits_for_its_host_count() {
        dial_waits_for_host(spend_host).await;
    }

    /// Holds the clock until the table counts the relay of `run`, which collect holds, as waiting for its host: the
    /// dial of the history socket waits for its hour and not for the hold. The status says no wait for the host then.
    async fn held_dial_is_no_wait_for_host(run: &Run) {
        for _ in 0..10 * TURNS {
            if run.table.holding(&run.url) {
                assert!(!run.actor.status().host_wait);
                return;
            }
            turn().await;
        }
        panic!("the dial never waited for its host");
    }

    /// Race: collect holds the relay while the history dial waits for the 12 new connections of the hour of the
    /// relay; the hold comes before the window, then again during the wait. The request waits for collect too, so
    /// the status says no wait for the host while the hold lasts, and says it again when the hold ends. After the
    /// UTC hour the walk ends `ok`, and the status says no wait. Source of truth: the hold that the test sets, the hour
    /// of the test's connections, and the upgrade times that the replay relay counts.
    #[tokio::test(start_paused = true)]
    async fn hold_ends_the_dial_wait_for_host() {
        let net = replay(config(fixtures::synthetic(20), 1, Vec::new())).await;
        let mut run = spawn_probe(net.addr(0));
        let spent = Instant::now();
        assert_eq!(run.clock.unix_ms(), HOUR_MS + 860_000);
        spend_relay(&run, net.addr(0));
        run.actor.hold_reads(true);
        run.actor
            .history(twenty(), Class::Paged, SessionId(101), None);
        held_dial_is_no_wait_for_host(&run).await;
        run.actor.hold_reads(false);
        host_wait_is(&run, true).await;
        run.actor.hold_reads(true);
        held_dial_is_no_wait_for_host(&run).await;
        run.actor.hold_reads(false);
        host_wait_is(&run, true).await;
        assert!(net.counters(0).upgrades.is_empty());

        advance_to(spent, REST_OF_HOUR - Duration::from_secs(1)).await;
        let (_, end) = to_end(&mut run, SessionId(101), &[]).await;
        assert_eq!((end.status, end.found), (Status::Ok, 20));
        assert!(net.counters(0).upgrades[0] >= spent + REST_OF_HOUR);
        host_wait_is(&run, false).await;
    }

    /// Hostile: a pause of the host begins while the walk waits for its slot (another relay of the host is refused).
    /// The request never goes out, the walk ends `refused`, and the status no longer says that a request waits for the
    /// host; the pause is the table's to tell (`Table::paused`). Source of truth: the requests that the replay relay
    /// counts, and the pause that the test set.
    #[tokio::test(start_paused = true)]
    async fn pause_ends_the_wait_for_host() {
        let net = replay(config(fixtures::synthetic(20), 1, Vec::new())).await;
        let mut run = spawn_probe(net.addr(0));
        take_slots(&run, REQUESTS_PER_MINUTE);
        run.actor
            .history(twenty(), Class::Paged, SessionId(101), None);
        assert_eq!(run.open().await.session, SessionId(101));
        host_wait_is(&run, true).await;
        run.table.refused(
            &run.url,
            bigbrotr_core::refusal::Refusal::Http(429),
            Some(300),
            0,
        );
        let (_, end) = to_end(&mut run, SessionId(101), &[]).await;
        assert_eq!((end.status, end.found), (Status::Refused, 0));
        assert!(run.table.paused(&run.url).is_some());
        host_wait_is(&run, false).await;
        assert!(net.counters(0).requests.is_empty());
        assert_eq!(run.metrics.requests.get(), u64::from(REQUESTS_PER_MINUTE));
    }

    /// Race: a hold of collect that begins while the walk waits for its slot drops the wait: the request waits for
    /// collect, not for its host, so the status says no wait for the host until the hold ends, and again then. A stop
    /// during the wait ends it at once: the walk ends `interrupted`, nothing went out, and the relay is no longer
    /// counted as waiting for its host. Source of truth: the requests that the replay relay counts.
    #[tokio::test(start_paused = true)]
    async fn hold_and_stop_end_the_wait_for_host() {
        let net = replay(config(fixtures::synthetic(20), 1, Vec::new())).await;
        let mut run = spawn_probe(net.addr(0));
        take_slots(&run, REQUESTS_PER_MINUTE);
        run.actor
            .history(twenty(), Class::Paged, SessionId(101), None);
        assert_eq!(run.open().await.session, SessionId(101));
        host_wait_is(&run, true).await;
        run.actor.hold_reads(true);
        host_wait_is(&run, false).await;
        run.actor.hold_reads(false);
        host_wait_is(&run, true).await;

        let (table, url) = (run.table.clone(), run.url.clone());
        let rest = run.stop(Stop::Clean).await;
        let [Report::SessionEnd(end)] = rest.as_slice() else {
            panic!("{rest:?}");
        };
        assert_eq!(
            (end.session, end.status),
            (SessionId(101), Status::Interrupted)
        );
        assert!(!table.holding(&url));
        assert!(net.counters(0).requests.is_empty());
    }

    /// Restricted to history: the live `REQ` that waits for the ceiling of its host is no history request, so the
    /// status says no wait for the host; a window given then waits for the same ceiling, and the status says so.
    /// Source of truth: the requests that the replay relay counts.
    #[tokio::test(start_paused = true)]
    async fn live_request_is_no_wait_for_host() {
        let net = replay(config(fixtures::synthetic(20), 1, Vec::new())).await;
        let run = spawn(Some((&net, 0)), None);
        take_slots(&run, REQUESTS_PER_MINUTE);
        for _ in 0..TURNS {
            if !net.counters(0).upgrades.is_empty() {
                break;
            }
            turn().await;
        }
        assert_eq!(net.counters(0).upgrades.len(), 1);
        for _ in 0..TURNS {
            turn().await;
        }
        assert!(!run.actor.status().host_wait);
        assert!(!run.table.holding(&run.url));

        run.actor
            .history(twenty(), Class::Paged, SessionId(101), None);
        host_wait_is(&run, true).await;
        assert!(net.counters(0).requests.is_empty());
    }

    /// A stop while the live `REQ`, the recovery `REQ` and a page of a walk wait for room: the actor ends at once, not
    /// at the end of the minute, nothing goes to the relay, and the waits hold nothing: the table counts only the
    /// slots of the test, and gives the whole minute again when they leave the window. The walk ends `interrupted`
    /// and claims nothing. Source of truth: the counts of the replay relay and of the table.
    #[tokio::test(start_paused = true)]
    async fn stop_while_requests_wait() {
        let net = replay(config(fixtures::synthetic(20), 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), Some(BASE_MS));
        let full = Instant::now();
        take_slots(&run, REQUESTS_PER_MINUTE);
        let w = Window {
            t_from: fixtures::SYNTHETIC_BASE,
            t_to: fixtures::SYNTHETIC_BASE + 20,
        };
        run.actor.history(w, Class::Paged, SessionId(101), None);
        // Both sockets open, and the walk opens its session before its first request.
        let open = run.open().await;
        assert_eq!((open.session, open.method), (SessionId(101), Method::Req));
        while net.counters(0).upgrades.len() < 2 {
            turn().await;
        }
        tokio::time::advance(Duration::from_secs(30)).await;
        assert!(net.counters(0).requests.is_empty());

        let stopped = Instant::now();
        let (url, table, metrics) = (run.url.clone(), run.table.clone(), run.metrics.clone());
        let rest = run.stop(Stop::Clean).await;
        assert!(
            Instant::now() - stopped <= Duration::from_secs(1),
            "the stop waited for room"
        );
        let ends: Vec<&SessionEnd> = rest
            .iter()
            .filter_map(|r| match r {
                Report::SessionEnd(e) => Some(e),
                _ => None,
            })
            .collect();
        assert_eq!(ends.len(), 1, "{rest:?}");
        assert_eq!(
            (
                ends[0].session,
                ends[0].status,
                ends[0].window.t_from,
                ends[0].window.t_to
            ),
            (SessionId(101), Status::Interrupted, w.t_to, w.t_to)
        );
        assert!(net.counters(0).requests.is_empty());
        assert_eq!(metrics.requests.get(), u64::from(REQUESTS_PER_MINUTE));
        tokio::time::advance(
            (full + Duration::from_secs(60)).saturating_duration_since(Instant::now()),
        )
        .await;
        for _ in 0..REQUESTS_PER_MINUTE {
            let _slot = table.try_request(&url).unwrap();
        }
    }

    /// A relay scripted here that answers the live `REQ` while it waits for room, before it goes out: an `EOSE` and an
    /// event of `live`, an event of `gap`, a refused `NOTICE`, then a flood of 1,000 events of `live`. None of them
    /// answers a request: no session opens, no copy and no refusal come, and the host is not paused. The `REQ` goes
    /// out when the minute has passed, and the live session starts at the `EOSE` that answers it. Source of truth:
    /// the frames written here by hand, and the time the relay reads the `REQ`.
    #[tokio::test(start_paused = true)]
    async fn answers_before_the_request_answer_nothing() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut run = spawn_at(Some(listener.local_addr().unwrap()), None);
        let full = Instant::now();
        take_slots(&run, REQUESTS_PER_MINUTE);
        let (tcp, _) = bounded("dial", listener.accept()).await.unwrap();
        tcp.set_nodelay(true).unwrap();
        let mut relay = bounded("upgrade", tokio_tungstenite::accept_async(tcp))
            .await
            .unwrap();
        let events = fixtures::synthetic(1_001);
        write(&mut relay, r#"["EOSE","live"]"#).await;
        write(&mut relay, &event_msg(&events[0])).await;
        write(
            &mut relay,
            &format!(
                r#"["EVENT","gap",{}]"#,
                String::from_utf8(events[1].to_json()).unwrap()
            ),
        )
        .await;
        write(&mut relay, r#"["NOTICE","rate limit: slow down"]"#).await;
        for e in &events[1..] {
            write(&mut relay, &event_msg(e)).await;
        }
        for _ in 0..1_000 {
            turn().await;
        }
        assert!(run.reports.try_recv().is_err());
        assert!(run.table.paused(&run.url).is_none());
        assert_eq!(run.metrics.requests.get(), u64::from(REQUESTS_PER_MINUTE));

        // The first instant the minute of the test has room again.
        advance_to(full, Duration::from_secs(60)).await;
        assert_eq!(read(&mut relay).await, r#"["REQ","live",{"limit":0}]"#);
        let asked = Instant::now();
        assert!(
            asked >= full + Duration::from_secs(60),
            "{:?}",
            asked - full
        );
        write(&mut relay, r#"["EOSE","live"]"#).await;
        let open = run.open().await;
        assert_eq!(
            (open.method, open.filter.as_str()),
            (Method::Live, r#"{"limit":0,"start":"eose"}"#)
        );
        assert!(open.started_ms >= run.clock.unix_ms_at(asked));
    }

    /// A relay that closes the socket while the live `REQ` waits for room: the actor sends nothing and reports
    /// nothing, the wait counts no request, and the actor dials again. Source of truth: the frames that the scripted
    /// relay reads, and the count of the table.
    #[tokio::test(start_paused = true)]
    async fn close_while_the_request_waits() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut run = spawn_at(Some(listener.local_addr().unwrap()), None);
        take_slots(&run, REQUESTS_PER_MINUTE);
        let (tcp, _) = bounded("dial", listener.accept()).await.unwrap();
        let mut relay = bounded("upgrade", tokio_tungstenite::accept_async(tcp))
            .await
            .unwrap();
        relay.close(None).await.unwrap();
        // The actor reads the close frame and answers it; no text frame comes before.
        while let Some(Ok(msg)) = relay.next().await {
            assert!(!msg.is_text(), "{msg:?}");
        }
        let again = tokio::time::timeout(Duration::from_secs(3_600), listener.accept()).await;
        assert!(again.is_ok(), "no second dial");
        assert!(run.reports.try_recv().is_err());
        assert_eq!(run.metrics.requests.get(), u64::from(REQUESTS_PER_MINUTE));
    }

    /// A pause of the host that begins while the live `REQ` waits for room wins over the room that comes
    /// (docs/spec/collect.md#limits, "A `refused` pause always wins"): the `REQ` does not go out when the minute has
    /// passed, only at the end of the pause, and the wait counts no request. Source of truth: the time the scripted
    /// relay reads the `REQ`, and the pause that the table gives.
    #[tokio::test(start_paused = true)]
    async fn pause_while_the_request_waits() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut run = spawn_at(Some(listener.local_addr().unwrap()), None);
        take_slots(&run, REQUESTS_PER_MINUTE);
        let (tcp, _) = bounded("dial", listener.accept()).await.unwrap();
        tcp.set_nodelay(true).unwrap();
        let mut relay = bounded("upgrade", tokio_tungstenite::accept_async(tcp))
            .await
            .unwrap();
        for _ in 0..1_000 {
            turn().await;
        }
        // Another relay of the host is refused, with its own wait of 300 s.
        let pause = run.table.refused(
            &run.url,
            bigbrotr_core::refusal::Refusal::Http(429),
            Some(300),
            0,
        );
        let refused = Instant::now();
        advance_to(refused, Duration::from_secs(299)).await;
        assert_eq!(run.metrics.requests.get(), u64::from(REQUESTS_PER_MINUTE));
        advance_to(refused, Duration::from_secs(300)).await;
        assert_eq!(read(&mut relay).await, r#"["REQ","live",{"limit":0}]"#);
        assert!(run.clock.unix_ms_at(Instant::now()) >= pause.until_ms);
        assert_eq!(
            run.metrics.requests.get(),
            u64::from(REQUESTS_PER_MINUTE) + 1
        );
        assert!(run.reports.try_recv().is_err());
    }

    /// The next `REQ` from the actor, over the failure ladder or a host pause; a `CLOSE` before it is skipped.
    async fn next_req(relay: &mut WebSocketStream<TcpStream>) -> String {
        let req = async {
            loop {
                match relay.next().await.unwrap().unwrap() {
                    Message::Text(t) if !t.as_str().starts_with(r#"["CLOSE","#) => {
                        return t.as_str().to_owned();
                    }
                    Message::Text(_) | Message::Ping(_) => {}
                    other => panic!("want a text frame, got {other:?}"),
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(3_600), req)
            .await
            .expect("no REQ from the actor")
    }

    /// The `since` and the `until` of a recovery `REQ` of the actor, read from the NIP-01 form written here by hand.
    fn gap_span(req: &str) -> (u64, u64) {
        let (_, since, until) = gap_req(req);
        (since, until)
    }

    /// The subscription id (`gap`, or `gap-<n>` for the recovery that n others preceded on the socket), the `since`
    /// and the `until` of a recovery `REQ` of the actor.
    fn gap_req(req: &str) -> (String, u64, u64) {
        let (sub, span) = req
            .strip_prefix(r#"["REQ",""#)
            .and_then(|r| r.strip_suffix("}]"))
            .and_then(|r| r.split_once(r#"",{"since":"#))
            .filter(|(sub, _)| {
                *sub == "gap"
                    || sub
                        .strip_prefix("gap-")
                        .is_some_and(|n| n.parse::<u32>().is_ok())
            })
            .unwrap_or_else(|| panic!("want a recovery REQ, got {req}"));
        let (since, until) = span.split_once(r#","until":"#).unwrap();
        (
            sub.to_owned(),
            since.parse().unwrap(),
            until.parse().unwrap(),
        )
    }

    /// The next connection of the actor to the scripted relay of `listener`: the relay's side, and the recovery `REQ`
    /// that follows the live `REQ`.
    async fn reconnect(listener: &TcpListener) -> (WebSocketStream<TcpStream>, String) {
        let (tcp, _) = tokio::time::timeout(Duration::from_secs(3_600), listener.accept())
            .await
            .expect("no dial")
            .unwrap();
        tcp.set_nodelay(true).unwrap();
        let mut relay = bounded("upgrade", tokio_tungstenite::accept_async(tcp))
            .await
            .unwrap();
        assert_eq!(next_req(&mut relay).await, r#"["REQ","live",{"limit":0}]"#);
        let gap = next_req(&mut relay).await;
        (relay, gap)
    }

    /// The reports of the actor until it waits on the clock, with the clock held.
    async fn drain(run: &mut Run) -> Vec<Report> {
        let mut out = Vec::new();
        for _ in 0..TURNS {
            while let Ok(r) = run.reports.try_recv() {
                out.push(r);
            }
            turn().await;
        }
        out
    }

    /// The final row of each session of `reports`: every session that opened ended once, and no other ended.
    fn all_ended(reports: &[Report]) -> HashMap<SessionId, SessionEnd> {
        let mut opened = HashSet::new();
        let mut ended = HashMap::new();
        for r in reports {
            match r {
                Report::SessionOpen(o) => assert!(opened.insert(o.session), "{r:?}"),
                Report::SessionEnd(e) => {
                    assert!(opened.contains(&e.session), "{r:?}");
                    assert!(ended.insert(e.session, e.clone()).is_none(), "{r:?}");
                }
                _ => {}
            }
        }
        let open: Vec<&SessionId> = opened.iter().filter(|s| !ended.contains_key(s)).collect();
        assert!(open.is_empty(), "left open: {open:?} in {reports:?}");
        ended
    }

    /// How the scripted relay of `live_closed_ends_the_recovery` answers while the recovery runs.
    enum Cut {
        /// `CLOSED` of the live `REQ` with this text: the socket ends.
        Closed(&'static str),
        /// One event of the recovery, then the relay drops the socket with no close frame.
        Dropped,
        /// The recovery's `EOSE` and a live `CLOSED` in one write: the same wake of the actor.
        EoseThenClosed,
    }

    /// Property (#1409, case 1): after a restart, a socket that ends while the recovery runs leaves no session
    /// `open`. At a live `CLOSED` that is no rate limit, the live request ends with the status of its prefix and the
    /// recovery `interrupted` at the same instant; a relay that drops the socket mid-gap ends the recovery so too. The
    /// gap start survives: the next connection asks the gap from the same `since`. A recovery whose `EOSE` came in the
    /// same wake, before the `CLOSED` and while no live session ran, moves the gap start to its own request time
    /// (docs/spec/collect.md#live, "Recovery after a gap"). Source of truth: the frames written here by hand and the
    /// `REQ`s the relay reads.
    #[tokio::test(start_paused = true)]
    async fn live_closed_ends_the_recovery() {
        let w = BASE_MS - 3_600_000;
        let events = fixtures::synthetic(1);
        for (cut, live_status) in [
            (
                Cut::Closed("error: shutting down"),
                Some(Status::Interrupted),
            ),
            (
                Cut::Closed("auth-required: sign in"),
                Some(Status::RefusedAuth),
            ),
            (Cut::Closed(""), Some(Status::Interrupted)),
            (Cut::Dropped, None),
            (Cut::EoseThenClosed, Some(Status::Interrupted)),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut run = spawn_at(Some(listener.local_addr().unwrap()), Some(w));
            let (mut relay, first) = reconnect(&listener).await;
            let (since, until) = gap_span(&first);
            assert_eq!(since, unix_s(w) - 120);
            let Report::SessionOpen(gap) = run.held().await else {
                panic!("want the recovery session");
            };
            assert_eq!(gap.method, Method::Req);
            let cut_ms = run.clock.unix_ms_at(Instant::now());
            let next_since = match cut {
                Cut::Closed(text) => {
                    write(&mut relay, &format!(r#"["CLOSED","live","{text}"]"#)).await;
                    since
                }
                Cut::Dropped => {
                    let msg = format!(
                        r#"["EVENT","gap",{}]"#,
                        String::from_utf8(events[0].to_json()).unwrap()
                    );
                    write(&mut relay, &msg).await;
                    assert!(matches!(run.held().await, Report::Copy { .. }));
                    drop(relay);
                    since
                }
                Cut::EoseThenClosed => {
                    relay
                        .feed(Message::text(r#"["EOSE","gap"]"#))
                        .await
                        .unwrap();
                    relay
                        .feed(Message::text(r#"["CLOSED","live","error: gone"]"#))
                        .await
                        .unwrap();
                    relay.flush().await.unwrap();
                    until - 120
                }
            };
            let mut reports = vec![Report::SessionOpen(gap.clone())];
            reports.extend(drain(&mut run).await);
            let ends = all_ended(&reports);
            let gap_end = &ends[&gap.session];
            assert_eq!(
                (gap_end.status, gap_end.ended_ms),
                (Status::Interrupted, cut_ms)
            );
            let lives: Vec<Status> = ends
                .values()
                .filter(|e| e.method == Method::Live)
                .map(|e| e.status)
                .collect();
            assert_eq!(lives, Vec::from_iter(live_status));
            let (_relay, again) = reconnect(&listener).await;
            assert_eq!(gap_span(&again).0, next_since);
        }
    }

    /// Property (#1409, case 2): a stop while a frame waits for its live permit ends the live session at or before
    /// the arrival of that frame, whose copy never comes: the session covers no time after the last frame it read,
    /// also with the stop in the same wake as the frame. The relay drops what it cannot queue. Source of truth: the
    /// served log of the replay relay, which names the frames that left it, and the instant of each push.
    #[tokio::test(start_paused = true)]
    async fn stop_ends_at_the_frame_that_waits() {
        let events = fixtures::synthetic(2);
        let room = events.iter().map(|e| event_msg(e).len()).max().unwrap();
        for wait in [Duration::ZERO, Duration::from_secs(5)] {
            let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
                "actor-stop-frame-waits-{}-{}.log",
                std::process::id(),
                wait.as_secs()
            ));
            let mut cfg = config(Vec::new(), 0, vec![Hostile::DropWhenUnread { buffer: 1 }]);
            cfg.served_log = Some(ServedLog::create(&path).unwrap());
            let net = replay(cfg).await;
            let pool = Pool::new(u64::try_from(room).unwrap(), POOL_BYTES, POOL_BYTES);
            pool.credit().set(POOL_BYTES);
            let mut run = spawn_with(net.addr(0), pool, Arc::new(Counter::default()));
            let open = run.open().await;
            assert_eq!(open.method, Method::Live);
            net.publish(0, events[0].clone());
            let Report::Copy {
                copy: first,
                permit,
            } = run.held().await
            else {
                panic!("want the first copy");
            };
            assert_eq!(first.event().id, events[0].id);
            net.publish(0, events[1].clone());
            // The actor reads the frame and waits for room, which the held copy keeps.
            let late = drain(&mut run).await;
            assert!(late.is_empty(), "{late:?}");
            tokio::time::advance(wait).await;
            let clock = run.clock.clone();
            let rest = run.stop(Stop::Clean).await;
            drop(permit);
            let [Report::SessionEnd(end)] = rest.as_slice() else {
                panic!("want only the end of the live session: {rest:?}");
            };
            let served: Vec<EventId> = std::fs::read_to_string(&path)
                .unwrap()
                .lines()
                .map(|line| {
                    let f: Vec<&str> = line.split('\t').collect();
                    assert_eq!(f[2], "live", "{line}");
                    EventId(hex::decode(f[1]).unwrap().try_into().unwrap())
                })
                .collect();
            std::fs::remove_file(&path).unwrap();
            assert_eq!(served, [events[0].id, events[1].id]);
            let pushed = net.pushed();
            let arrived = clock.unix_ms_at(pushed[1].at);
            assert_eq!(
                (end.session, end.status, end.found),
                (open.session, Status::Ok, 1)
            );
            assert!(
                end.ended_ms <= arrived,
                "ended {} after the dropped frame came at {arrived}",
                end.ended_ms
            );
            assert!(end.ended_ms >= clock.unix_ms_at(pushed[0].at));
        }
    }

    /// The scripted relay of `refused_live_keeps_the_gap`: what it writes once it read the live and the recovery
    /// `REQ`.
    const REFUSED_ORDERS: [[&str; 2]; 2] = [
        [
            r#"["CLOSED","live","rate-limited: slow down"]"#,
            r#"["EOSE","gap"]"#,
        ],
        [
            r#"["EOSE","gap"]"#,
            r#"["CLOSED","live","rate-limited: slow down"]"#,
        ],
    ];

    /// Property (#1409, case 3): a recovery answered while the live `REQ` is refused keeps the gap: the time from its
    /// request on is unread. Its `EOSE` moves the gap start to its request time, in both orders of the `EOSE` and the
    /// `CLOSED`, and the next recovery, after the host pause, asks from there − 120 s to its own request time
    /// (docs/spec/collect.md#live, "Recovery after a gap"). Source of truth: the frames written here by hand and the
    /// `REQ`s the relay reads.
    #[tokio::test(start_paused = true)]
    async fn refused_live_keeps_the_gap() {
        let w = BASE_MS - 3_600_000;
        for frames in REFUSED_ORDERS {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut run = spawn_at(Some(listener.local_addr().unwrap()), Some(w));
            let (mut relay, first) = reconnect(&listener).await;
            let (since, until) = gap_span(&first);
            assert_eq!(since, unix_s(w) - 120);
            for f in frames {
                relay.feed(Message::text(f)).await.unwrap();
            }
            relay.flush().await.unwrap();
            assert_eq!(next_req(&mut relay).await, r#"["REQ","live",{"limit":0}]"#);
            write(&mut relay, r#"["EOSE","live"]"#).await;
            let again = next_req(&mut relay).await;
            let (again_since, again_until) = gap_span(&again);
            assert_eq!(again_since, until - 120, "{frames:?}");
            assert!(again_until >= until);
            let reports = drain(&mut run).await;
            let ends: Vec<(Method, Status)> = reports
                .iter()
                .filter_map(|r| match r {
                    Report::SessionEnd(e) => Some((e.method, e.status)),
                    _ => None,
                })
                .collect();
            assert!(
                ends.contains(&(Method::Req, Status::Interrupted)),
                "{reports:?}"
            );
            assert!(
                ends.contains(&(Method::Live, Status::Refused)),
                "{reports:?}"
            );
            assert_eq!(
                run.stop(Stop::Clean)
                    .await
                    .iter()
                    .filter(|r| matches!(r, Report::SessionEnd(e) if e.method == Method::Live && e.status == Status::Ok))
                    .count(),
                1
            );
        }
    }

    /// The scripted relay of `live_asked_before_the_recovery_reads_its_gap`: what it writes once it read the live and
    /// the recovery `REQ`, and whether the actor then replaces the live subscription (the relay ignored `limit:0`).
    fn early_orders() -> [(Vec<String>, bool); 3] {
        let eose = |sub: &str| format!(r#"["EOSE","{sub}"]"#);
        let stored = event_msg(&fixtures::synthetic(1)[0]);
        [
            (vec![eose("gap"), eose("live")], false),
            (vec![stored.clone(), eose("live"), eose("gap")], true),
            (vec![stored, eose("gap"), eose("live")], true),
        ]
    }

    /// Property (#1409): a recovery answered before the session of the live `REQ` that went out before it leaves no
    /// gap once that session starts: the subscription was open at the relay from before the recovery request. So the
    /// actor asks one recovery, as when the live `EOSE` comes first, and the gap of the next live end starts at that
    /// end. Three orders in one write (same wake): the recovery `EOSE` then the live `EOSE`; a relay that ignores
    /// `limit:0` (a stored event, the live `EOSE`, then the recovery `EOSE`, the sequence of relay 2 of
    /// `restart_gap_hostile_answers`); the same with the recovery `EOSE` first. After the live session starts, the
    /// relay refuses it 20 s later at E: the next `REQ` is the live one after the host pause, not a second recovery,
    /// and the recovery after it asks `since` = E − 120 s (docs/spec/collect.md#live, "Recovery after a gap").
    /// Source of truth: the frames written here by hand, the paused clock and the `REQ`s the relay reads.
    #[tokio::test(start_paused = true)]
    async fn live_asked_before_the_recovery_reads_its_gap() {
        let w = BASE_MS - 3_600_000;
        for (frames, replaced) in early_orders() {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let run = spawn_at(Some(listener.local_addr().unwrap()), Some(w));
            let (mut relay, first) = reconnect(&listener).await;
            let (_, until) = gap_span(&first);
            for f in &frames {
                relay.feed(Message::text(f.as_str())).await.unwrap();
            }
            relay.flush().await.unwrap();
            if replaced {
                let live = next_req(&mut relay).await;
                assert!(live.starts_with(r#"["REQ","live",{"since":"#), "{live}");
                write(&mut relay, r#"["EOSE","live"]"#).await;
            }
            tokio::time::advance(Duration::from_secs(20)).await;
            let e = unix_s(run.clock.unix_ms_at(Instant::now()));
            assert!(e > until);
            write(&mut relay, r#"["CLOSED","live","rate-limited: slow down"]"#).await;
            assert_eq!(
                next_req(&mut relay).await,
                r#"["REQ","live",{"limit":0}]"#,
                "{frames:?}"
            );
            write(&mut relay, r#"["EOSE","live"]"#).await;
            let (again_since, _) = gap_span(&next_req(&mut relay).await);
            assert_eq!(again_since, e - 120, "{frames:?}");
        }
    }

    /// Property (#1409): only the live subscription that was open at the recovery request reads its gap. The
    /// recovery's `EOSE` comes while the live `REQ` waits, then the relay refuses that `REQ` (`rate-limited:`): the
    /// session of the live `REQ` after the host pause, a new subscription, does not end the gap. The relay drops the
    /// socket 20 s later, with the second recovery not answered (hostile): the next connection asks `since` = the
    /// first recovery's `until` − 120 s again, not the end of that live session − 120 s
    /// (docs/spec/collect.md#live, "Recovery after a gap"). Source of truth: the frames written here by hand and the
    /// `REQ`s the relay reads.
    #[tokio::test(start_paused = true)]
    async fn new_subscription_does_not_read_the_gap() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _run = spawn_at(
            Some(listener.local_addr().unwrap()),
            Some(BASE_MS - 3_600_000),
        );
        let (mut relay, first) = reconnect(&listener).await;
        let (_, until) = gap_span(&first);
        write(&mut relay, r#"["EOSE","gap"]"#).await;
        write(&mut relay, r#"["CLOSED","live","rate-limited: slow down"]"#).await;
        assert_eq!(next_req(&mut relay).await, r#"["REQ","live",{"limit":0}]"#);
        write(&mut relay, r#"["EOSE","live"]"#).await;
        assert_eq!(gap_span(&next_req(&mut relay).await).0, until - 120);
        tokio::time::advance(Duration::from_secs(20)).await;
        drop(relay);
        let (_relay, next) = reconnect(&listener).await;
        assert_eq!(gap_span(&next).0, until - 120);
    }

    /// Property (#1409): the session of a 24 h renewal does not end a gap that it did not read. The pause limit ends
    /// the live session while the first recovery waits for its slot; that recovery goes out with reads held and gets
    /// its `EOSE` while the 60 s restart waits, so no live `REQ` waits for an answer. The restart's recovery is
    /// refused (`CLOSED`). The renewal 24 h later sends `CLOSE` and a new live `REQ`: after its `EOSE` the actor asks
    /// the recovery again, `since` = the first recovery's `until` − 120 s (docs/spec/collect.md#live, "Recovery after
    /// a gap"). Source of truth: the frames written here by hand, the paused clock and the `REQ`s the relay reads.
    #[tokio::test(start_paused = true)]
    async fn renewal_does_not_read_the_gap() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let run = spawn_at(
            Some(listener.local_addr().unwrap()),
            Some(BASE_MS - 3_600_000),
        );
        // One slot is left: the recovery waits a minute for the next.
        take_slots(&run, REQUESTS_PER_MINUTE - 1);
        let (mut tx, mut texts) = split_relay(&listener).await;
        assert_eq!(next_text(&mut texts).await, r#"["REQ","live",{"limit":0}]"#);
        tx.send(Message::text(r#"["EOSE","live"]"#)).await.unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        run.actor.hold_reads(true);
        let (_, until) = gap_span(&next_text(&mut texts).await);
        tokio::time::sleep(Duration::from_secs(5)).await;
        run.actor.hold_reads(false);
        tx.send(Message::text(r#"["EOSE","gap"]"#)).await.unwrap();
        let (second, since, _) = gap_req(&next_text(&mut texts).await);
        assert_eq!((second.as_str(), since), ("gap-1", until - 120));
        tx.send(Message::text(format!(
            r#"["CLOSED","{second}","error: no"]"#
        )))
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_secs(24 * 3_600 - 30)).await;
        take_slots(&run, REQUESTS_PER_MINUTE - 1);
        assert_eq!(
            next_text(&mut texts).await,
            r#"["REQ","live-1",{"limit":0}]"#
        );
        tx.send(Message::text(r#"["EOSE","live-1"]"#))
            .await
            .unwrap();
        assert_eq!(gap_span(&next_text(&mut texts).await).0, until - 120);
    }

    /// Property (race): the live session after a 24 h renewal takes its id before the session it follows writes its
    /// end row, and a history window session that opens and ends while that id is awaited is reported before both.
    /// The end row carries the instant of the renewal, not the instant at which the id came; the next live session
    /// carries the id taken then, although the recovery request may take the next id before that session starts
    /// (docs/spec/collect.md#live; docs/spec/collect.md#sessions). Source of truth: the session ids, which the test
    /// hands out one at a time, the paused clock, and the order of the reports.
    #[tokio::test(start_paused = true)]
    async fn renewal_takes_its_id_before_the_end_row() {
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let gate = Arc::new(Gate::new());
        gate.open.add_permits(1);
        let pool = Pool::new(POOL_BYTES, POOL_BYTES, POOL_BYTES);
        pool.credit().set(POOL_BYTES);
        let mut run = spawn_with(net.addr(0), pool, gate.clone());
        let first = run.open().await;
        assert_eq!((first.method, first.session), (Method::Live, SessionId(1)));

        tokio::time::sleep(Duration::from_secs(24 * 3_600 + 1)).await;
        assert_eq!(gate.asked.load(Ordering::Relaxed), 2, "no id asked");
        let w = Window {
            t_from: 1_000,
            t_to: 2_000,
        };
        run.actor.history(w, Class::Paged, SessionId(101), None);
        assert_eq!(run.open().await.session, SessionId(101));
        let Report::Checkpoint { session, .. } = run.next().await else {
            panic!("want the checkpoint of the empty page");
        };
        run.actor.check(session, Vec::new());
        let walked = run.end().await;
        assert_eq!(
            (walked.session, walked.status, walked.window),
            (SessionId(101), Status::Ok, w)
        );
        assert!(run.reports.try_recv().is_err(), "an end row before the id");

        gate.open.add_permits(8);
        let end = run.end().await;
        assert_eq!(
            (end.session, end.status, end.ended_ms),
            (first.session, Status::Ok, first.started_ms + 24 * 3_600_000)
        );
        let next = loop {
            match run.next().await {
                Report::SessionOpen(o) if o.method == Method::Live => break o,
                Report::SessionOpen(_) | Report::SessionEnd(_) => {}
                other => panic!("want the next live session, got {other:?}"),
            }
        };
        assert_eq!(next.session, SessionId(2));
        assert!(next.started_ms >= walked.ended_ms);
    }

    /// Property (#1409, hostile): a recovery that the relay refuses (`CLOSED`) answers nothing, so the session of the
    /// live `REQ` that waited at its request ends no gap. The relay sends `CLOSED` for the recovery, then the live
    /// `EOSE`, and drops the socket 20 s later: the next connection asks the gap from the same `since`
    /// (docs/spec/collect.md#live, "Recovery after a gap"). Source of truth: the frames written here by hand and the
    /// `REQ`s the relay reads.
    #[tokio::test(start_paused = true)]
    async fn refused_recovery_keeps_the_gap() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _run = spawn_at(
            Some(listener.local_addr().unwrap()),
            Some(BASE_MS - 3_600_000),
        );
        let (mut relay, first) = reconnect(&listener).await;
        let (since, _) = gap_span(&first);
        write(&mut relay, r#"["CLOSED","gap","error: no"]"#).await;
        write(&mut relay, r#"["EOSE","live"]"#).await;
        tokio::time::advance(Duration::from_secs(20)).await;
        drop(relay);
        let (_relay, next) = reconnect(&listener).await;
        assert_eq!(gap_span(&next).0, since);
    }

    /// The relay's side of a scripted socket whose reader runs on while the actor holds its reads: the writer, and
    /// the texts of the actor.
    async fn split_relay(
        listener: &TcpListener,
    ) -> (
        futures_util::stream::SplitSink<WebSocketStream<TcpStream>, Message>,
        tokio::sync::mpsc::UnboundedReceiver<String>,
    ) {
        let (tcp, _) = listener.accept().await.unwrap();
        tcp.set_nodelay(true).unwrap();
        let relay = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let (tx, mut rx) = relay.split();
        let (fwd, texts) = tokio::sync::mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            while let Some(Ok(m)) = rx.next().await {
                if let Message::Text(t) = m {
                    let _ = fwd.send(t.as_str().to_owned());
                }
            }
        });
        (tx, texts)
    }

    /// The next text of `split_relay` that is no `CLOSE`, within an hour of the paused clock.
    async fn next_text(texts: &mut tokio::sync::mpsc::UnboundedReceiver<String>) -> String {
        loop {
            let text = any_text(texts).await;
            if !text.starts_with(r#"["CLOSE","#) {
                return text;
            }
        }
    }

    /// The next text of `split_relay`, within an hour of the paused clock.
    async fn any_text(texts: &mut tokio::sync::mpsc::UnboundedReceiver<String>) -> String {
        tokio::time::timeout(Duration::from_secs(3_600), texts.recv())
            .await
            .expect("no text from the actor")
            .unwrap()
    }

    /// Every slot left in the minute of the host ceiling: the next request of the actor waits for the next minute.
    fn take_all_slots(run: &Run) {
        while run.table.try_request(&run.url).is_ok() {}
    }

    /// Property (#1409): a session that the 60 s restart opens after a recovery request does not read the time from
    /// that request to its start. The pause limit ends the live session; the first recovery goes out with reads held;
    /// the restart opens the next session, and its own recovery waits for a slot; then the first recovery's `EOSE`
    /// comes, while that session runs. The recovery that follows asks `since` = the first recovery's `until` − 120 s
    /// (docs/spec/collect.md#live, rule 2 and "Recovery after a gap"). Source of truth: the frames written here by
    /// hand, the paused clock and the `REQ`s the relay reads.
    #[tokio::test(start_paused = true)]
    async fn restart_after_the_request_does_not_read_the_gap() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let run = spawn_at(
            Some(listener.local_addr().unwrap()),
            Some(BASE_MS - 3_600_000),
        );
        // One slot is left: the recovery waits a minute for the next.
        take_slots(&run, REQUESTS_PER_MINUTE - 1);
        let (mut tx, mut texts) = split_relay(&listener).await;
        assert_eq!(next_text(&mut texts).await, r#"["REQ","live",{"limit":0}]"#);
        tx.send(Message::text(r#"["EOSE","live"]"#)).await.unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        run.actor.hold_reads(true);
        let (_, until) = gap_span(&next_text(&mut texts).await);
        tokio::time::sleep(Duration::from_secs(5)).await;
        run.actor.hold_reads(false);
        // The restart comes 60 s after the release: its recovery finds no slot.
        tokio::time::sleep(Duration::from_secs(57)).await;
        take_all_slots(&run);
        tokio::time::sleep(Duration::from_secs(13)).await;
        tx.send(Message::text(r#"["EOSE","gap"]"#)).await.unwrap();
        assert_eq!(gap_span(&next_text(&mut texts).await).0, until - 120);
    }

    /// Property (#1409): a recovery leaves the gap from the first live end after its request, not from the last. A
    /// live session runs when the recovery goes out. The pause limit ends it at E1; the 60 s restart opens the next
    /// session, and its recovery waits for a slot; the pause limit ends that session too, at E2; then the first
    /// recovery's `EOSE` comes. No session read E1 to the restart, so the recovery that follows asks `since` =
    /// E1 − 120 s, not E2 − 120 s (docs/spec/collect.md#live, "Recovery after a gap"). Source of truth: the frames
    /// written here by hand, the paused clock and the `REQ`s the relay reads.
    #[tokio::test(start_paused = true)]
    async fn first_end_after_the_request_starts_the_gap() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let run = spawn_at(
            Some(listener.local_addr().unwrap()),
            Some(BASE_MS - 3_600_000),
        );
        let (mut tx, mut texts) = split_relay(&listener).await;
        assert_eq!(next_text(&mut texts).await, r#"["REQ","live",{"limit":0}]"#);
        tx.send(Message::text(r#"["EOSE","live"]"#)).await.unwrap();
        let (_, until) = gap_span(&next_text(&mut texts).await);
        tokio::time::sleep(Duration::from_secs(5)).await;
        let e1 = unix_s(run.clock.unix_ms_at(Instant::now()));
        assert!(e1 > until);
        run.actor.hold_reads(true);
        tokio::time::sleep(Duration::from_secs(15)).await;
        run.actor.hold_reads(false);
        // The restart comes 60 s after the release: its recovery finds no slot.
        tokio::time::sleep(Duration::from_secs(57)).await;
        take_all_slots(&run);
        tokio::time::sleep(Duration::from_secs(8)).await;
        run.actor.hold_reads(true);
        tokio::time::sleep(Duration::from_secs(15)).await;
        run.actor.hold_reads(false);
        tx.send(Message::text(r#"["EOSE","gap"]"#)).await.unwrap();
        assert_eq!(gap_span(&next_text(&mut texts).await).0, e1 - 120);
    }

    /// What the scripted relay of `replaced_recovery_answers_nothing` sends for the first recovery after it read the
    /// `REQ` of the recovery that replaced it.
    #[derive(Clone, Copy, Debug)]
    enum Stale {
        /// Its `EOSE`: the relay answered it before the `CLOSE` and the new `REQ` came.
        Eose,
        /// Two events of its answer, then its `EOSE`.
        Events,
        /// A `CLOSED`, as some relays answer a `CLOSE`.
        Closed,
    }

    /// Property (#1555): a frame of a recovery that the actor replaced answers nothing. After a restart the first
    /// recovery R1 (`gap`) goes out with a live session running; the pause limit ends that session, and the 60 s
    /// restart opens the next one and sends `CLOSE` of R1, then R2 (`gap-1`) from the same `since`. The relay then
    /// sends the `EOSE`, events or a `CLOSED` of R1: the session of R2 stays open with no copy and no refusal. A relay
    /// that then drops the socket leaves the gap where it was: the next connection asks from the `since` of R2, not
    /// from the drop. A relay that answers R2 (its `EOSE` twice, in the same write as the stale frames: one wake) ends
    /// R2 once and gets `CLOSE` of `gap-1`; a session ran at R2's request, so the gap ends, and the next connection
    /// asks from the drop (docs/spec/collect.md#live, "Recovery after a gap"). Source of truth: the frames written
    /// here by hand, the paused clock and the texts the relay reads.
    #[tokio::test(start_paused = true)]
    async fn replaced_recovery_answers_nothing() {
        let w = BASE_MS - 3_600_000;
        for stale in [Stale::Eose, Stale::Events, Stale::Closed] {
            for answered in [false, true] {
                let case = format!("{stale:?}, R2 answered: {answered}");
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let mut run = spawn_at(Some(listener.local_addr().unwrap()), Some(w));
                let (mut tx, mut texts) = split_relay(&listener).await;
                assert_eq!(next_text(&mut texts).await, r#"["REQ","live",{"limit":0}]"#);
                tx.send(Message::text(r#"["EOSE","live"]"#)).await.unwrap();
                let (r1, since, _) = gap_req(&next_text(&mut texts).await);
                assert_eq!((r1.as_str(), since), ("gap", unix_s(w) - 120));
                tokio::time::sleep(Duration::from_secs(5)).await;
                run.actor.hold_reads(true);
                tokio::time::sleep(Duration::from_secs(15)).await;
                run.actor.hold_reads(false);
                let mut before = Vec::new();
                let r2 = loop {
                    let text = any_text(&mut texts).await;
                    if text.starts_with(r#"["REQ","gap"#) {
                        break text;
                    }
                    before.push(text);
                };
                assert_eq!(before, [r#"["CLOSE","gap"]"#], "{case}");
                assert_eq!(gap_req(&r2).0, "gap-1", "{case}");
                assert_eq!(gap_req(&r2).1, since, "{case}");
                let mut reports = drain(&mut run).await;
                let Some(r2_session) = reports.iter().rev().find_map(|r| match r {
                    Report::SessionOpen(o) if o.method == Method::Req => Some(o.session),
                    _ => None,
                }) else {
                    panic!("want the session of R2: {reports:?}");
                };
                let mut frames = Vec::new();
                if let Stale::Events = stale {
                    for e in fixtures::synthetic(2) {
                        frames.push(event_msg(&e).replacen(r#""live""#, r#""gap""#, 1));
                    }
                }
                frames.push(match stale {
                    Stale::Eose | Stale::Events => r#"["EOSE","gap"]"#.to_owned(),
                    Stale::Closed => r#"["CLOSED","gap","error: closed"]"#.to_owned(),
                });
                if answered {
                    frames.extend([
                        r#"["EOSE","gap-1"]"#.to_owned(),
                        r#"["EOSE","gap-1"]"#.to_owned(),
                    ]);
                }
                for f in &frames {
                    tx.feed(Message::text(f.as_str())).await.unwrap();
                }
                tx.flush().await.unwrap();
                tokio::time::sleep(Duration::from_secs(1)).await;
                let after = drain(&mut run).await;
                let r2_ends: Vec<Status> = after
                    .iter()
                    .filter_map(|r| match r {
                        Report::SessionEnd(e) if e.session == r2_session => Some(e.status),
                        _ => None,
                    })
                    .collect();
                let want: &[Status] = if answered {
                    &[Status::Interrupted]
                } else {
                    &[]
                };
                assert_eq!(r2_ends, want, "{case}: {after:?}");
                assert!(
                    !after
                        .iter()
                        .any(|r| matches!(r, Report::Copy { .. } | Report::Refused { .. })),
                    "{case}: {after:?}"
                );
                if answered {
                    assert_eq!(any_text(&mut texts).await, r#"["CLOSE","gap-1"]"#, "{case}");
                }
                reports.extend(after);
                let dropped = unix_s(run.clock.unix_ms_at(Instant::now()));
                tx.close().await.unwrap();
                let (_relay, next) = reconnect(&listener).await;
                let want = if answered { dropped - 120 } else { since };
                assert_eq!(gap_span(&next).0, want, "{case}");
            }
        }
    }

    /// What the scripted relay of `renewal_survives_the_closed_of_its_close` sends, in one write (one wake of the
    /// actor), after it read the `CLOSE` of `live` and the `REQ` of `live-1` of the 24 h renewal.
    #[derive(Clone, Copy, Debug)]
    enum Renewed {
        /// A `CLOSED` of `live`, as NIP-01 allows in answer to a `CLOSE`, then the `EOSE` of `live-1`.
        Closed,
        /// Two events of `live` that it sent before it read the `CLOSE`, its `CLOSED`, then the `EOSE` of `live-1`.
        Events,
        /// A `CLOSED` of `live`, then a `CLOSED` of `live-1`: it refuses the new subscription.
        Refused,
    }

    /// Property (#1582): a `CLOSED` that answers the `CLOSE` of the 24 h renewal ends nothing. The relay answers the
    /// `CLOSE` with `CLOSED` of the old id, then the new `REQ` with `EOSE`, in one wake: the new live session opens at
    /// that `EOSE` and stays open, the socket stays, and in 2 min the actor sends only the one recovery of the switch. Events of
    /// the old id before the new `EOSE` are copies of the switch in the new session's id; one of the old id after it
    /// answers nothing, one of the new id is a copy of the new session. A `CLOSED` of the new id still ends the new
    /// subscription and the socket, as before (docs/spec/collect.md#live). Source of truth: the frames written here
    /// by hand, the paused clock and the texts the relay reads.
    #[tokio::test(start_paused = true)]
    async fn renewal_survives_the_closed_of_its_close() {
        for case in [Renewed::Closed, Renewed::Events, Renewed::Refused] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut run = spawn_at(Some(listener.local_addr().unwrap()), None);
            let (mut tx, mut texts) = split_relay(&listener).await;
            assert_eq!(next_text(&mut texts).await, r#"["REQ","live",{"limit":0}]"#);
            tx.send(Message::text(r#"["EOSE","live"]"#)).await.unwrap();
            tokio::time::sleep(Duration::from_secs(24 * 3_600 + 5)).await;
            assert_eq!(
                any_text(&mut texts).await,
                r#"["CLOSE","live"]"#,
                "{case:?}"
            );
            assert_eq!(
                any_text(&mut texts).await,
                r#"["REQ","live-1",{"limit":0}]"#,
                "{case:?}"
            );
            let before = drain(&mut run).await;
            let Some(renewed_ms) = before.iter().find_map(|r| match r {
                Report::SessionEnd(e) if e.method == Method::Live && e.status == Status::Ok => {
                    Some(e.ended_ms)
                }
                _ => None,
            }) else {
                panic!("{case:?}: the first session ends ok: {before:?}");
            };
            let events = fixtures::synthetic(4);
            let mut frames = Vec::new();
            if let Renewed::Events = case {
                frames.extend(events[..2].iter().map(event_msg));
            }
            frames.push(r#"["CLOSED","live",""]"#.to_owned());
            frames.push(match case {
                Renewed::Closed | Renewed::Events => r#"["EOSE","live-1"]"#.to_owned(),
                Renewed::Refused => r#"["CLOSED","live-1","error: no"]"#.to_owned(),
            });
            for f in &frames {
                tx.feed(Message::text(f.as_str())).await.unwrap();
            }
            tx.flush().await.unwrap();
            let after = drain(&mut run).await;
            if let Renewed::Refused = case {
                assert!(
                    after.iter().any(|r| matches!(
                        r,
                        Report::SessionEnd(e) if e.method == Method::Live && e.status == Status::Interrupted
                    )),
                    "{case:?}: {after:?}"
                );
                // The socket ends and the actor dials again.
                let _ = reconnect(&listener).await;
                continue;
            }
            let opened: Vec<SessionId> = after
                .iter()
                .filter_map(|r| match r {
                    Report::SessionOpen(o) if o.method == Method::Live => Some(o.session),
                    _ => None,
                })
                .collect();
            let [renewed] = opened[..] else {
                panic!("{case:?}: want one new live session: {after:?}");
            };
            assert!(
                !after.iter().any(|r| matches!(r, Report::SessionEnd(_))),
                "{case:?}: {after:?}"
            );
            let switch = match case {
                Renewed::Events => 2,
                _ => 0,
            };
            let switched: Vec<(Method, u64)> =
                copies(&after).into_iter().map(|(_, m, s)| (m, s)).collect();
            assert_eq!(
                switched,
                vec![(Method::Live, renewed.0); switch],
                "{case:?}"
            );
            // After the new `EOSE`: an event of the old id answers nothing, one of the new id is a live copy.
            tx.send(Message::text(event_msg(&events[2]))).await.unwrap();
            tx.send(Message::text(event_msg(&events[3]).replacen(
                r#""live""#,
                r#""live-1""#,
                1,
            )))
            .await
            .unwrap();
            let later = drain(&mut run).await;
            assert_eq!(
                copies(&later),
                [(events[3].id, Method::Live, renewed.0)],
                "{case:?}: {later:?}"
            );
            tokio::time::sleep(Duration::from_secs(120)).await;
            let quiet = drain(&mut run).await;
            assert!(
                !quiet
                    .iter()
                    .any(|r| matches!(r, Report::SessionEnd(_) | Report::SessionOpen(_))),
                "{case:?}: {quiet:?}"
            );
            // The one recovery of the switch, from the end of the first session, and nothing else: the socket is
            // still open (its reader still runs).
            let (sub, since, _) = gap_req(&any_text(&mut texts).await);
            assert_eq!(
                (sub.as_str(), since),
                ("gap", unix_s(renewed_ms) - 120),
                "{case:?}"
            );
            let text = texts.try_recv();
            assert!(
                matches!(text, Err(tokio::sync::mpsc::error::TryRecvError::Empty)),
                "{case:?}: {text:?}"
            );
        }
    }

    /// Renews the live session of a scripted relay that answered its first `REQ` with `EOSE`: the relay reads the
    /// `CLOSE` of `live` and the `REQ` of `live-1`; the reports up to then are read.
    async fn renewed(
        run: &mut Run,
        tx: &mut futures_util::stream::SplitSink<WebSocketStream<TcpStream>, Message>,
        texts: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
    ) {
        assert_eq!(next_text(texts).await, r#"["REQ","live",{"limit":0}]"#);
        tx.send(Message::text(r#"["EOSE","live"]"#)).await.unwrap();
        tokio::time::sleep(Duration::from_secs(24 * 3_600 + 5)).await;
        assert_eq!(any_text(texts).await, r#"["CLOSE","live"]"#);
        assert_eq!(any_text(texts).await, r#"["REQ","live-1",{"limit":0}]"#);
        drain(run).await;
    }

    /// Hostile (#1589 review): an event of the subscription that the renewal replaced, after the new one was answered,
    /// answers nothing, also while the next session waits for its 60 s restart (`Live::owns`). The relay answers the
    /// new `REQ`; the pause limit ends that session; then the relay sends an event of the old id, and one of the new
    /// id. Only the second is a copy, in the id of the session that the restart opens. Source of truth: the frames
    /// written here by hand.
    #[tokio::test(start_paused = true)]
    async fn stale_id_after_the_answer_is_no_copy() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut run = spawn_at(Some(listener.local_addr().unwrap()), None);
        let (mut tx, mut texts) = split_relay(&listener).await;
        renewed(&mut run, &mut tx, &mut texts).await;
        tx.send(Message::text(r#"["EOSE","live-1"]"#))
            .await
            .unwrap();
        let answered = drain(&mut run).await;
        assert!(
            answered
                .iter()
                .any(|r| matches!(r, Report::SessionOpen(o) if o.method == Method::Live)),
            "{answered:?}"
        );
        run.actor.hold_reads(true);
        tokio::time::sleep(Duration::from_secs(15)).await;
        run.actor.hold_reads(false);
        let ended = drain(&mut run).await;
        assert!(
            ended
                .iter()
                .any(|r| matches!(r, Report::SessionEnd(e) if e.method == Method::Live)),
            "the pause limit ends it: {ended:?}"
        );
        let events = fixtures::synthetic(2);
        tx.send(Message::text(event_msg(&events[0]))).await.unwrap();
        tx.send(Message::text(event_msg(&events[1]).replacen(
            r#""live""#,
            r#""live-1""#,
            1,
        )))
        .await
        .unwrap();
        let mut reports = drain(&mut run).await;
        tokio::time::sleep(Duration::from_secs(61)).await;
        reports.extend(drain(&mut run).await);
        let restarted = reports
            .iter()
            .find_map(|r| match r {
                Report::SessionOpen(o) if o.method == Method::Live => Some(o.session),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no restart: {reports:?}"));
        assert_eq!(
            copies(&reports),
            [(events[1].id, Method::Live, restarted.0)],
            "{reports:?}"
        );
    }

    /// Property (#1409): a live subscription asked after a recovery request does not read the time from that request
    /// on. The relay refuses the live `REQ` (`rate-limited:`) and leaves the recovery open over the host pause; the
    /// new live `REQ` goes out with the one slot of the minute, and the next recovery waits for its own. The first recovery's
    /// `EOSE` and the new subscription's `EOSE` come in both orders: the next recovery asks `since` = the first
    /// recovery's `until` − 120 s (docs/spec/collect.md#live, "Recovery after a gap"). Source of truth: the frames
    /// written here by hand and the `REQ`s the relay reads.
    #[tokio::test(start_paused = true)]
    async fn later_subscription_does_not_read_the_gap() {
        for frames in [
            [r#"["EOSE","gap"]"#, r#"["EOSE","live"]"#],
            [r#"["EOSE","live"]"#, r#"["EOSE","gap"]"#],
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let run = spawn_at(
                Some(listener.local_addr().unwrap()),
                Some(BASE_MS - 3_600_000),
            );
            let (mut relay, first) = reconnect(&listener).await;
            let (_, until) = gap_span(&first);
            // Other relays of the host were refused: its ceiling is at the floor, one request a minute, whatever
            // the spread of the host pause. So the new live `REQ` goes out alone, a minute before the recovery.
            while run.table.ceiling(&run.url) > REQUESTS_FLOOR {
                run.table.on_refused(&run.url);
            }
            write(&mut relay, r#"["CLOSED","live","rate-limited: slow down"]"#).await;
            assert_eq!(next_req(&mut relay).await, r#"["REQ","live",{"limit":0}]"#);
            let asked = Instant::now();
            for f in frames {
                write(&mut relay, f).await;
            }
            let again = next_req(&mut relay).await;
            assert_eq!(asked.elapsed(), Duration::from_secs(60));
            assert_eq!(gap_span(&again).0, until - 120, "{frames:?}");
        }
    }

    /// Property (#1409): a recovery answered after a live session that ended after its request keeps the gap from the
    /// end of that session, not from the request: the live session read the time from the request to its end
    /// (docs/spec/collect.md#live, "Recovery after a gap"). A restart sends the live and the recovery `REQ` at S; the
    /// live session starts, the relay refuses it 20 s later at E with `rate-limited:`, and the recovery's `EOSE` comes
    /// with no live session running. The next recovery asks `since` = E − 120 s, not S − 120 s. Source of truth: the
    /// frames written here by hand, the paused clock and the `REQ`s the relay reads.
    #[tokio::test(start_paused = true)]
    async fn refused_live_after_the_request_keeps_its_end() {
        let w = BASE_MS - 3_600_000;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let run = spawn_at(Some(listener.local_addr().unwrap()), Some(w));
        let (mut relay, first) = reconnect(&listener).await;
        let (_, until) = gap_span(&first);
        write(&mut relay, r#"["EOSE","live"]"#).await;
        tokio::time::advance(Duration::from_secs(20)).await;
        let e = unix_s(run.clock.unix_ms_at(Instant::now()));
        assert!(e > until);
        write(&mut relay, r#"["CLOSED","live","rate-limited: slow down"]"#).await;
        write(&mut relay, r#"["EOSE","gap"]"#).await;
        assert_eq!(next_req(&mut relay).await, r#"["REQ","live",{"limit":0}]"#);
        write(&mut relay, r#"["EOSE","live"]"#).await;
        let (again_since, _) = gap_span(&next_req(&mut relay).await);
        assert_eq!(again_since, e - 120);
    }

    /// Property (#1409, case 4): a violation in the recovery moves the violation ladder like any other: the live
    /// session that it ends on the socket resets nothing. A relay that forges every copy of its recovery answer
    /// ends each recovery `violation`; the waits before the second and the third connection are 15 min and 30 min,
    /// ±20% (docs/spec/collect.md#backoff). Source of truth: the replay relay's upgrade times.
    #[tokio::test(start_paused = true)]
    async fn recovery_violations_move_the_ladder() {
        let net = replay(config(
            fixtures::synthetic(20),
            0,
            vec![Hostile::ForgedCopy],
        ))
        .await;
        let mut run = spawn(Some((&net, 0)), Some(BASE_MS));
        let mut ends = Vec::new();
        while ends.len() < 6 {
            if let Report::SessionEnd(e) = run.next().await {
                ends.push((e.method, e.status));
            }
        }
        let per_socket = [
            (Method::Req, Status::Violation),
            (Method::Live, Status::Interrupted),
        ];
        for socket in ends.chunks(2) {
            let mut got = socket.to_vec();
            got.sort_by_key(|&(m, _)| m == Method::Live);
            assert_eq!(got, per_socket);
        }
        let ups = net.counters(0).upgrades;
        assert!(ups.len() >= 3, "{ups:?}");
        for (k, (lo, hi)) in [(720, 1_080), (1_440, 2_160)].into_iter().enumerate() {
            let waited = ups[k + 1] - ups[k];
            assert!(
                (Duration::from_secs(lo)..=Duration::from_secs(hi)).contains(&waited),
                "wait {}: {waited:?}",
                k + 1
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
