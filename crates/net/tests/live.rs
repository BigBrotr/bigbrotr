//! Property: keepalive and recovery of a live subscription (docs/spec/collect.md#live). A socket whose relay misses
//! two pongs closes, and its session covers only the time a frame proved the relay there; a live subscription that
//! comes back asks its gap with one `REQ` from the end of the previous live session − 120 s to the request time. A
//! send that a relay does not take within 10 s ends the socket the same way, on the history socket too; one that does
//! not fit the 1 MiB send
//! buffer ends it at once, and a relay that pings and reads nothing gets no more pongs than the kernel and that buffer
//! hold. A relay that answers `limit:0` from its store sends that page once.
//! Source of truth: the replay server's counts of pings, upgrades and requests, with the time of each; for an order
//! of messages that the replay server cannot send, the frames of a relay scripted in the test, in the NIP-01 form
//! written here by hand, or the wire at a tap in front of the replay server; for the bytes on the way, the queues of
//! both sockets in `/proc/net/tcp`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

mod live {
    use std::net::SocketAddr;
    use std::time::Duration;

    use std::collections::{BTreeMap, HashSet};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use bigbrotr_core::policy::{LiveLists, Selector};
    use bigbrotr_core::session::Status;
    use bigbrotr_core::sign::Signer;
    use bigbrotr_core::{
        Access, Class, Digest, Event, Kind, KindPolicy, Level, Method, SessionId, Sha256, Window,
    };
    use bigbrotr_net::actor::status::{NoLive, ReqFilter, Socket};
    use bigbrotr_net::actor::{FirstAnswer, Ladder, Report, SessionEnd, SessionOpen, Stop, Stored};
    use bigbrotr_net::addr::Clock;
    use bigbrotr_replay::{Filter, Hostile, fixtures};
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::Instant;
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::Message;

    use crate::common::actor::{
        BASE_MS, Run, answers, config, identity, replay, spawn, spawn_admitting, spawn_at,
        spawn_listing, spawn_stored, turn, unix_s,
    };
    use crate::common::tap::{Play, Tap, Up};

    /// The payload of each ping of a relay that fills the socket buffers: 125 bytes, the most a control frame holds
    /// (RFC 6455, 5.5).
    const PING_PAYLOAD: [u8; 125] = [0; 125];
    /// The answer of the actor to one such ping: 2 header bytes, the 4-byte mask of a client frame, the payload
    /// (RFC 6455, 5.2).
    const PONG: usize = 2 + 4 + PING_PAYLOAD.len();
    /// The send limit of the actor (start value).
    const SEND_WAIT: Duration = Duration::from_secs(10);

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

    /// The next connection of the actor, upgraded, its frames sent at once (no Nagle wait).
    async fn accept(listener: &TcpListener) -> WebSocketStream<TcpStream> {
        let (tcp, _) = listener.accept().await.unwrap();
        tcp.set_nodelay(true).unwrap();
        tokio_tungstenite::accept_async(tcp).await.unwrap()
    }

    fn event_msg(sub: &str, e: &Event) -> String {
        format!(
            r#"["EVENT","{sub}",{}]"#,
            String::from_utf8(e.to_json()).unwrap()
        )
    }

    /// `kinds` as JSON numbers, written here apart from the actor's code.
    fn list(kinds: impl IntoIterator<Item = u16>) -> String {
        let items: Vec<String> = kinds.into_iter().map(|k| k.to_string()).collect();
        format!("[{}]", items.join(","))
    }

    /// One case of `kept_kinds_filter`: the rules and the default, the `kinds` of the live `REQ`, the note of its rows.
    type Case = (Vec<(Selector, Level)>, Level, Option<String>, String);

    /// The live filter from the kind levels (docs/spec/collect.md#live-filter; #sessions, the `filter`
    /// column). When at most 64 kinds are at a level other than `skip` (with `default = "skip"` and a short list, or
    /// an open default whose rules skip all other kinds), the live `REQ` lists them and the session row carries
    /// `kept`; with 65, the `REQ` asks for all kinds and the row carries `skipped`, every kind at `skip`, the
    /// ephemeral ones included. The row writes the kinds as sorted closed runs. A relay that sends a kind outside the
    /// listed filter gets it dropped at admission as `skipped`, and reported to collect, which holds its id 48 h
    /// (`Report::Skipped`, docs/spec/collect.md#skipped-id); the recovery `REQ` of the next socket lists
    /// the same kinds. Source of truth: the rules of each case, resolved by hand (`KindPolicy` resolves them in core); the
    /// frames the scripted relay reads.
    #[tokio::test(start_paused = true)]
    async fn kept_kinds_filter() {
        let full = |k: u16| (Selector::Kind(Kind(k)), Level::Full);
        let range = |lo: u16, hi: u16| (Selector::Range(Kind(lo), Kind(hi)), Level::Full);
        let skip = |lo: u16, hi: u16| (Selector::Range(Kind(lo), Kind(hi)), Level::Skip);
        // (rules, default, the kinds of the `REQ`, the note of the row)
        let cases: Vec<Case> = vec![
            (
                vec![full(7), (Selector::Kind(Kind(1)), Level::Meta)],
                Level::Skip,
                Some("[1,7]".into()),
                r#""kept":[[1,1],[7,7]]"#.into(),
            ),
            (
                vec![range(100, 163)],
                Level::Skip,
                Some(list(100..=163)),
                r#""kept":[[100,163]]"#.into(),
            ),
            (
                vec![range(100, 164)],
                Level::Skip,
                None,
                r#""skipped":[[0,99],[165,65535]]"#.into(),
            ),
            // The policy of collect: only the ephemeral kinds are skipped.
            (
                Vec::new(),
                Level::Full,
                None,
                r#""skipped":[[20000,29999]]"#.into(),
            ),
            (
                vec![(Selector::Kind(Kind(7)), Level::Skip)],
                Level::Full,
                None,
                r#""skipped":[[7,7],[20000,29999]]"#.into(),
            ),
            // A named ephemeral kind is kept: it is not in `skipped`.
            (
                vec![full(24_133)],
                Level::Lean,
                None,
                r#""skipped":[[20000,24132],[24134,29999]]"#.into(),
            ),
            // An open default whose rules skip all but kinds 1 and 7: the listed filter is exact.
            (
                vec![skip(0, 0), skip(2, 6), skip(8, 65_535)],
                Level::Full,
                Some("[1,7]".into()),
                r#""kept":[[1,1],[7,7]]"#.into(),
            ),
        ];
        for (rules, default, kinds, note) in cases {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let policy = KindPolicy::new(&rules, default).unwrap();
            let mut run =
                spawn_admitting(listener.local_addr().unwrap(), policy, Arc::new(|_| None));
            let mut relay = accept(&listener).await;
            let asked = match &kinds {
                Some(k) => format!(r#"{{"kinds":{k},"limit":0}}"#),
                None => r#"{"limit":0}"#.to_owned(),
            };
            assert_eq!(
                read(&mut relay).await,
                format!(r#"["REQ","live",{asked}]"#),
                "{rules:?}"
            );
            write(&mut relay, r#"["EOSE","live"]"#).await;
            let open = run.open().await;
            let members = asked.trim_start_matches('{').trim_end_matches('}');
            assert_eq!(
                open.filter,
                format!(r#"{{{members},{note},"start":"eose"}}"#),
                "{rules:?}"
            );
            let rest = run.stop(Stop::Clean).await;
            let [Report::SessionEnd(end)] = rest.as_slice() else {
                panic!("want the live end, got {rest:?}");
            };
            assert_eq!(end.filter, open.filter);
        }

        // Kinds 1 and 7 kept. The relay sends kind 1, then a kind outside the filter: one copy, one `skipped`.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let rules = [(Selector::Kind(Kind(1)), Level::Full), full(7)];
        let policy = KindPolicy::new(&rules, Level::Skip).unwrap();
        let mut run = spawn_admitting(listener.local_addr().unwrap(), policy, Arc::new(|_| None));
        let mut relay = accept(&listener).await;
        read(&mut relay).await;
        write(&mut relay, r#"["EOSE","live"]"#).await;
        let open = run.open().await;
        let events = fixtures::synthetic(40);
        let kept = events.iter().find(|e| e.kind == Kind(1)).unwrap();
        let outside = events.iter().find(|e| e.kind == Kind(6)).unwrap();
        write(&mut relay, &event_msg("live", kept)).await;
        write(&mut relay, &event_msg("live", outside)).await;
        let Report::Copy { copy, .. } = run.next().await else {
            panic!("want the copy of kind 1");
        };
        assert_eq!((copy.event().id, copy.session()), (kept.id, open.session));
        let Report::Skipped(skipped) = run.next().await else {
            panic!("want the copy of kind 6, skipped");
        };
        assert_eq!((&skipped.event, skipped.session), (outside, open.session));
        // The relay closes the socket: the live session ends with the count, and the next socket asks the gap with
        // the kept kinds.
        relay.close(None).await.unwrap();
        let end = run.end().await;
        assert_eq!(end.session, open.session);
        assert_eq!(end.found, 1);
        assert_eq!(end.rejected, BTreeMap::from([("skipped".to_owned(), 1)]));
        let mut relay = accept(&listener).await;
        assert_eq!(
            read(&mut relay).await,
            r#"["REQ","live",{"kinds":[1,7],"limit":0}]"#
        );
        let Report::SessionOpen(gap) = run.next().await else {
            panic!("want the recovery session");
        };
        let since = unix_s(end.ended_ms) - 120;
        let until = unix_s(gap.started_ms) + 900;
        assert_eq!(
            read(&mut relay).await,
            format!(
                r#"["REQ","gap",{{"kinds":[1,7],"since":{since},"until":{until},"limit":500}}]"#
            )
        );
        // The recovery is a `req` row: it notes the kinds of a history row, here those of live, as no kept kind is
        // ephemeral (`live_req_rows_note_the_history_kinds`).
        assert_eq!(
            gap.filter,
            format!(
                r#"{{"kinds":[1,7],"since":{since},"until":{until},"limit":500,"kept":[[1,1],[7,7]]}}"#
            )
        );
        run.stop(Stop::Clean).await;
    }

    /// The kinds of the registry file that live lists, with `more`, read from the file apart from the code: each line
    /// of one kind or of a range of at most 100, the ephemeral ones left out; ascending.
    fn registry(more: &[u16]) -> Vec<u16> {
        let file = include_str!("../../../config/kinds.tsv");
        let mut kinds: Vec<u16> = file
            .lines()
            .flat_map(|l| {
                let kinds = l.split('\t').next().unwrap();
                let (lo, hi) = kinds.split_once('-').unwrap_or((kinds, kinds));
                let (lo, hi): (u16, u16) = (lo.parse().unwrap(), hi.parse().unwrap());
                (lo..=hi).filter(move |_| hi - lo < 100)
            })
            .chain(more.iter().copied())
            .filter(|k| !(20_000..30_000).contains(k))
            .collect();
        kinds.sort_unstable();
        kinds.dedup();
        kinds
    }

    /// `registry` without the kinds that a relay can refuse to an anonymous reader: those with the mark `encrypted` or
    /// `restricted` in the file, and 14, 15, 444, 1058 and 1060 (docs/spec/collect.md#live-filter). The mark `text` is of
    /// the search and refuses nothing.
    fn public(more: &[u16]) -> Vec<u16> {
        let file = include_str!("../../../config/kinds.tsv");
        let marked: HashSet<u16> = file
            .lines()
            .filter(|l| {
                let mut marks = l.split('\t').nth(4).unwrap().split(' ');
                marks.any(|m| m == "encrypted" || m == "restricted")
            })
            .flat_map(|l| {
                let kinds = l.split('\t').next().unwrap();
                let (lo, hi) = kinds.split_once('-').unwrap_or((kinds, kinds));
                lo.parse::<u16>().unwrap()..=hi.parse().unwrap()
            })
            .chain([14, 15, 444, 1058, 1060])
            .collect();
        let mut kinds = registry(more);
        kinds.retain(|k| !marked.contains(k));
        kinds
    }

    /// The name of a list: the first 16 hex digits of the sha256 of its kinds joined by commas.
    fn name(kinds: &[u16]) -> String {
        let text: Vec<String> = kinds.iter().map(u16::to_string).collect();
        let hash = Sha256::digest(text.join(","));
        hash.iter().take(8).map(|b| format!("{b:02x}")).collect()
    }

    /// The lists of the default policy of collect over a record with the kinds `record`.
    fn lists(record: &[u16]) -> Arc<LiveLists> {
        let policy = KindPolicy::new(&[], Level::Full).unwrap();
        let record = record.iter().map(|k| Kind(*k));
        Arc::new(LiveLists::of(&policy, record).unwrap())
    }

    /// The live `REQ` with the id `sub` for `kinds`, for all kinds with none.
    fn live_req(sub: &str, kinds: Option<&[u16]>) -> String {
        match kinds {
            Some(k) => format!(
                r#"["REQ","{sub}",{{"kinds":{},"limit":0}}]"#,
                list(k.iter().copied())
            ),
            None => format!(r#"["REQ","{sub}",{{"limit":0}}]"#),
        }
    }

    /// Live asks for the kinds of the registry and those of the record, not for every kind: the frames of the relay hold
    /// no ephemeral kind, and one number of a range of 1,000 only when the record has it. The live row and the recovery
    /// row name the list, inside the 907 B of the `filter` column. A list that changes while the session runs is asked by
    /// the next live `REQ` and its recovery. Source of truth: `config/kinds.tsv` read by the test, the frames, and
    /// docs/spec/collect.md#live-filter, #sessions.
    #[tokio::test(start_paused = true)]
    async fn lists_known_kinds() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (tx, rx) = tokio::sync::watch::channel(lists(&[5_050, 48_123]));
        let mut run = spawn_listing(listener.local_addr().unwrap(), None, rx);
        let mut relay = accept(&listener).await;
        let known = registry(&[5_050, 48_123]);
        for k in [0, 1, 4, 1_059, 5_050, 10_002, 30_023, 48_123] {
            assert!(known.contains(&k), "{k}");
        }
        for k in [5_051, 6_050, 20_001, 21_421, 24_133, 48_124] {
            assert!(!known.contains(&k), "{k}");
        }
        let asked = read(&mut relay).await;
        assert_eq!(asked, live_req("live", Some(&known)));
        assert!(asked.len() < 16_384, "{}", asked.len());
        assert_eq!(run.actor.status().live_filter, None);
        // The kind joins while the session runs: nothing is asked again.
        write(&mut relay, r#"["EOSE","live"]"#).await;
        let answer = loop {
            match run.next().await {
                Report::Answered { answer, .. } => break answer,
                Report::Dial(_) => {}
                other => panic!("want the first answer, got {other:?}"),
            }
        };
        assert_eq!(answer, FirstAnswer::Eose);
        let open = run.open().await;
        assert_eq!(
            open.filter,
            format!(
                r#"{{"limit":0,"listed":"{}","skipped":[[20000,29999]],"start":"eose"}}"#,
                name(&known)
            )
        );
        assert!(open.filter.len() <= 907);
        assert_eq!(run.actor.status().live_filter, Some(ReqFilter::Known));
        tx.send_replace(lists(&[5_050, 48_123, 48_124]));
        tokio::time::advance(Duration::from_secs(20)).await;
        assert!(
            tokio::time::timeout(Duration::from_secs(5), read(&mut relay))
                .await
                .is_err(),
            "no new REQ while the session runs"
        );
        relay.close(None).await.unwrap();
        let end = run.end().await;
        assert_eq!(end.filter, open.filter);

        let mut relay = accept(&listener).await;
        let known = registry(&[5_050, 48_123, 48_124]);
        assert_eq!(read(&mut relay).await, live_req("live", Some(&known)));
        // The relay took a list before, so its gap is asked with no wait for the `EOSE`.
        let gap = read(&mut relay).await;
        let since = unix_s(end.ended_ms) - 120;
        let head = format!(
            r#"["REQ","gap",{{"kinds":{},"since":{since},"until":"#,
            list(known.iter().copied())
        );
        assert!(gap.starts_with(&head), "{}", &gap[gap.len() - 80..]);
        let open = loop {
            if let Report::SessionOpen(o) = run.next().await {
                break o;
            }
        };
        assert_eq!(open.method, Method::Req);
        let named = format!(r#""listed":"{}""#, name(&known));
        assert!(open.filter.contains(&named), "{}", open.filter);
        assert!(!open.filter.contains(r#""kinds""#), "{}", open.filter);
        assert!(open.filter.len() <= 907);
        run.stop(Stop::Clean).await;
    }

    /// What the relay of `refused_list_falls_back` answers to a list.
    #[derive(Clone, Copy, Debug)]
    enum Says {
        Closed(&'static str),
        Notice,
        /// A `NOTICE` with a word of the refused class: it pauses the host too.
        Limit,
        Nothing,
    }

    /// A relay that does not take the list of kinds gets the next filter on the same socket: the public kinds, then all.
    /// Its `CLOSED`, `NOTICE` or silence is no refusal: no host pause, no first answer, no session row, no failure. An
    /// event that is published while a filter is refused comes by the recovery, which asks from the first `REQ` with
    /// the kinds of the filter that the relay took. A relay that refuses only the open filter keeps the list. A `NOTICE`
    /// that reads as a refusal of any request (`limit`) pauses the host, and the list is still not taken: the next filter
    /// goes out after the silence and the pause. Source of truth: the frames of the scripted relay and
    /// docs/spec/collect.md#live-filter.
    #[tokio::test(start_paused = true)]
    async fn refused_list_falls_back() {
        const MANY: Says = Says::Closed("error: too many kinds in filter: 10");
        const AUTH: Says = Says::Closed("auth-required: kind 4 is for its receiver");
        const BLOCKED: Says = Says::Closed("blocked: too many kinds");
        let (known, public) = (registry(&[]), public(&[]));
        assert!(public.len() < known.len());
        // The answers to the lists before the one that the relay takes, and how long the actor waits for each.
        let cases: [(&[Says], u64); 11] = [
            (&[], 0),
            (&[AUTH], 0),
            (&[MANY, MANY], 0),
            (&[BLOCKED, AUTH], 0),
            (&[Says::Notice], 5),
            (&[Says::Notice, Says::Notice], 5),
            (&[Says::Nothing], 30),
            (&[Says::Nothing, Says::Nothing], 30),
            (&[AUTH, Says::Nothing], 30),
            (&[Says::Limit], 30),
            (&[Says::Limit, Says::Limit], 30),
        ];
        for (says, wait_s) in cases {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let (_tx, rx) = tokio::sync::watch::channel(lists(&[]));
            let mut run = spawn_listing(listener.local_addr().unwrap(), None, rx);
            let mut relay = accept(&listener).await;
            let filters = [
                (Some(known.as_slice()), ReqFilter::Known),
                (Some(public.as_slice()), ReqFilter::Public),
                (None, ReqFilter::All),
            ];
            let mut subs: Vec<String> = Vec::new();
            let mut first = 0;
            for (says, (kinds, _)) in says.iter().zip(filters) {
                let asked = read(&mut relay).await;
                let sub = asked.split('"').nth(3).unwrap().to_owned();
                assert_eq!(asked, live_req(&sub, kinds), "{says:?}");
                if subs.is_empty() {
                    first = run.clock.unix_ms_at(Instant::now());
                }
                let at = Instant::now();
                match says {
                    Says::Closed(text) => {
                        write(&mut relay, &format!(r#"["CLOSED","{sub}","{text}"]"#)).await;
                    }
                    Says::Notice | Says::Limit | Says::Nothing => {
                        let text = match says {
                            Says::Notice => Some("filter is too large"),
                            Says::Limit => Some("too many kinds in filter, the limit is 100"),
                            _ => None,
                        };
                        if let Some(text) = text {
                            write(&mut relay, &format!(r#"["NOTICE","{text}"]"#)).await;
                        }
                        assert_eq!(
                            read(&mut relay).await,
                            format!(r#"["CLOSE","{sub}"]"#),
                            "{says:?}"
                        );
                        let waited = at.elapsed().as_secs();
                        assert!((wait_s..=wait_s + 1).contains(&waited), "{waited}");
                    }
                }
                subs.push(sub);
            }
            // The next one is taken: its session names its list, and the time since the first `REQ` is a gap of it.
            let (kinds, taken) = filters[says.len()];
            let asked = read(&mut relay).await;
            let sub = asked.split('"').nth(3).unwrap().to_owned();
            assert_eq!(asked, live_req(&sub, kinds), "{says:?}");
            write(&mut relay, &format!(r#"["EOSE","{sub}"]"#)).await;
            let mut open = Vec::new();
            let mut answers = Vec::new();
            while open.is_empty() {
                match run.next().await {
                    Report::Answered { answer, .. } => answers.push(answer),
                    Report::SessionOpen(o) if o.method == Method::Live => open.push(o),
                    // The recovery beside an open filter, which waits for no answer.
                    Report::SessionOpen(_) | Report::Dial(_) => {}
                    Report::Refused { .. } if matches!(says.first(), Some(Says::Limit)) => {}
                    other => panic!("{says:?}: {other:?}"),
                }
            }
            assert_eq!(answers, [FirstAnswer::Eose], "{says:?}");
            assert_eq!(run.actor.status().live_filter, Some(taken), "{says:?}");
            assert_eq!(run.actor.status().failed_run, 0, "{says:?}");
            assert_eq!(run.table.paused(&run.url), None, "{says:?}");
            match kinds {
                Some(k) => {
                    let named = format!(r#""listed":"{}""#, name(k));
                    assert!(open[0].filter.contains(&named), "{}", open[0].filter);
                }
                None => assert!(!open[0].filter.contains("listed"), "{}", open[0].filter),
            }
            if !says.is_empty() {
                let gap = read(&mut relay).await;
                let kinds = kinds.map_or(String::new(), |k| {
                    format!(r#""kinds":{},"#, list(k.iter().copied()))
                });
                let since = unix_s(first) - 120;
                let head = format!(r#"["REQ","gap",{{{kinds}"since":{since},"until":"#);
                assert!(
                    gap.starts_with(&head),
                    "{says:?}: {since} {}",
                    &gap[gap.len() - 90..]
                );
                let e = &fixtures::synthetic(1)[0];
                write(&mut relay, &event_msg("gap", e)).await;
                let copy = loop {
                    if let Report::Copy { copy, .. } = run.next().await {
                        break copy;
                    }
                };
                assert_eq!((copy.event().id, copy.method()), (e.id, Method::Req));
            }
            // Never a second connection, and no filter after the one that the relay took.
            assert!(
                tokio::time::timeout(Duration::from_secs(45), listener.accept())
                    .await
                    .is_err(),
                "{says:?}"
            );
            run.stop(Stop::Clean).await;
        }
    }

    /// A list that the relay took, by its `EOSE` or by an event of it, and closes 10 s after the `REQ` ends its session as
    /// any other: no other filter goes out, the socket ends, and the next connection asks the same list. Source of truth:
    /// the frames; docs/spec/collect.md#live-filter ("before any `EOSE` or event of it").
    #[tokio::test(start_paused = true)]
    async fn a_taken_list_is_not_refused() {
        let known = registry(&[]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (_tx, rx) = tokio::sync::watch::channel(lists(&[]));
        let run = spawn_listing(listener.local_addr().unwrap(), None, rx);
        let event = event_msg("live", &fixtures::synthetic(1)[0]);
        for taken in [r#"["EOSE","live"]"#, event.as_str()] {
            let mut relay = accept(&listener).await;
            assert_eq!(read(&mut relay).await, live_req("live", Some(&known)));
            write(&mut relay, taken).await;
            tokio::time::sleep(Duration::from_secs(10)).await;
            write(&mut relay, r#"["CLOSED","live","error: shutting down"]"#).await;
            while let Some(Ok(frame)) = relay.next().await {
                let live = matches!(&frame, Message::Text(t) if !t.starts_with(r#"["REQ","gap""#));
                assert!(!live, "{frame:?}");
            }
            assert_eq!(run.actor.status().live_filter, Some(ReqFilter::Known));
        }
        let mut relay = accept(&listener).await;
        assert_eq!(read(&mut relay).await, live_req("live", Some(&known)));
        run.stop(Stop::Clean).await;
    }

    /// Hostile: a relay that closes every filter gets the three of one connection, then nothing until the wait of a
    /// failure is over, and again: the filters make no loop. Then it takes the list: a connection starts at the known
    /// kinds. A relay that ends the socket at the list gets the next filter on the next connection. An `EOSE` after a
    /// `NOTICE` answers the list, which stays. A list that was refused is tried again after a probe with a result.
    /// Source of truth: the frames and their times; docs/spec/collect.md#live-filter, #backoff.
    #[tokio::test(start_paused = true)]
    async fn refused_filters_make_no_loop() {
        let (known, public) = (registry(&[]), public(&[]));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (_tx, rx) = tokio::sync::watch::channel(lists(&[]));
        let mut run = spawn_listing(listener.local_addr().unwrap(), None, rx);
        let mut ended: Option<Instant> = None;
        for round in 0..3_u32 {
            let mut relay = accept(&listener).await;
            if let Some(ended) = ended {
                let least = Duration::from_millis(800 * (1 << (round - 1)));
                assert!(
                    ended.elapsed() >= least,
                    "round {round}: {:?}",
                    ended.elapsed()
                );
            }
            for kinds in [Some(known.as_slice()), Some(public.as_slice()), None] {
                let asked = read(&mut relay).await;
                let sub = asked.split('"').nth(3).unwrap().to_owned();
                assert_eq!(asked, live_req(&sub, kinds), "round {round}");
                write(&mut relay, &format!(r#"["CLOSED","{sub}","error: no"]"#)).await;
            }
            // The socket ends at the third; the recovery went out beside the open filter.
            while let Some(Ok(frame)) = relay.next().await {
                let live = matches!(&frame, Message::Text(t) if !t.starts_with(r#"["REQ","gap""#));
                assert!(!live, "{frame:?}");
            }
            ended = Some(Instant::now());
        }
        let mut relay = accept(&listener).await;
        assert_eq!(read(&mut relay).await, live_req("live", Some(&known)));
        // The relay drops the connection at the list, with no `CLOSED`.
        relay.close(None).await.unwrap();
        let mut relay = accept(&listener).await;
        assert_eq!(read(&mut relay).await, live_req("live", Some(&public)));
        write(&mut relay, r#"["NOTICE","slow today"]"#).await;
        tokio::time::advance(Duration::from_secs(3)).await;
        write(&mut relay, r#"["EOSE","live"]"#).await;
        let open = loop {
            if let Report::SessionOpen(o) = run.next().await
                && o.filter.contains(r#""start""#)
            {
                break o;
            }
        };
        let named = format!(r#""listed":"{}""#, name(&public));
        assert!(open.filter.contains(&named), "{}", open.filter);
        assert_eq!(run.actor.status().live_filter, Some(ReqFilter::Public));

        // The relay keeps its filter on the next connection; after a probe with a result it is tried again.
        relay.close(None).await.unwrap();
        let mut relay = accept(&listener).await;
        assert_eq!(read(&mut relay).await, live_req("live", Some(&public)));
        write(&mut relay, r#"["EOSE","live"]"#).await;
        let probed = run.actor.probe(Vec::new());
        let mut history = accept(&listener).await;
        let old = &fixtures::synthetic(1)[0];
        let answers = async {
            loop {
                let frame = read(&mut history).await;
                let sub = frame.split('"').nth(3).unwrap().to_owned();
                if frame.starts_with(r#"["REQ""#) {
                    if frame.contains(r#""limit":1}"#) {
                        write(&mut history, &event_msg(&sub, old)).await;
                    }
                    write(&mut history, &format!(r#"["EOSE","{sub}"]"#)).await;
                } else if frame.starts_with(r#"["NEG-OPEN""#) {
                    write(&mut history, &format!(r#"["NEG-ERR","{sub}","no"]"#)).await;
                }
            }
        };
        tokio::select! {
            () = answers => unreachable!(),
            result = probed => drop(result.expect("the probe has a result")),
        }
        relay.close(None).await.unwrap();
        let mut relay = accept(&listener).await;
        assert_eq!(read(&mut relay).await, live_req("live", Some(&known)));
        run.stop(Stop::Clean).await;
    }

    /// What the relay of `scripted` answers to each `REQ`, and those that it got.
    struct Script {
        says: Arc<Mutex<Option<&'static str>>>,
        reqs: Arc<Mutex<Vec<String>>>,
    }

    /// A relay in front of `net` that closes each `REQ` with the text of `says`, or serves it with none.
    async fn scripted(net: &bigbrotr_replay::Handle, says: Option<&'static str>) -> (Tap, Script) {
        let script = Script {
            says: Arc::new(Mutex::new(says)),
            reqs: Arc::default(),
        };
        let mut play = Play::pass();
        let (says, reqs) = (script.says.clone(), script.reqs.clone());
        play.up = Box::new(move |text| {
            let mut words = text.split('"');
            let (kind, sub) = (words.nth(1), words.nth(1).unwrap_or("").to_owned());
            if kind != Some("REQ") {
                return Up::Pass(text.to_owned());
            }
            reqs.lock().unwrap().push(text.to_owned());
            match *says.lock().unwrap() {
                Some(why) => Up::Answer(format!(r#"["CLOSED","{sub}","{why}"]"#)),
                None => Up::Pass(text.to_owned()),
            }
        });
        (Tap::play(net.addr(0), play).await, script)
    }

    impl Script {
        /// The live `REQ`s since the last call.
        fn live(&self) -> Vec<String> {
            let reqs = std::mem::take(&mut *self.reqs.lock().unwrap());
            let live = reqs.into_iter();
            live.filter(|t| t.starts_with(r#"["REQ","live"#)).collect()
        }

        fn say(&self, says: Option<&'static str>) {
            *self.says.lock().unwrap() = says;
        }
    }

    const DAY: Duration = Duration::from_secs(86_400);

    /// The live session that starts next.
    async fn next_live(run: &mut Run) -> SessionOpen {
        loop {
            if let Report::SessionOpen(o) = run.next().await
                && o.method == Method::Live
            {
                return o;
            }
        }
    }

    /// Property: with no key, a relay that answers `auth-required:` gets one live `REQ`, then no live connection for as
    /// long as no probe passes: not on the failure ladder, and not after a restart of collect, whose actor starts from
    /// the stored `auth_required`. A probe that the relay refuses too changes nothing, nor does one whose step 1 gets
    /// another answer that is no pass; the probe whose step 1 passes brings the live subscription back. Until then the
    /// status names the cause (`no_live`), from the first moment of a restart, and not after. With lists of kinds each filter is asked once, on the one connection. Source
    /// of truth: the connections and the requests that the relay got; docs/spec/collect.md#backoff, rule 8.
    #[tokio::test(start_paused = true)]
    async fn auth_required_waits_for_probe() {
        const NO: &str = "auth-required: members only";
        let net = replay(config(fixtures::synthetic(3), 1, Vec::new())).await;
        for listed in [false, true] {
            let (tap, relay) = scripted(&net, Some(NO)).await;
            let (_tx, rx) = tokio::sync::watch::channel(lists(&[]));
            let live = listed.then_some(rx);
            let run = spawn_stored(Some(tap.addr), answers(), None, live.clone());
            tokio::time::sleep(10 * DAY).await;
            assert_eq!(run.metrics.connections_opened.get(), 1);
            assert_eq!(relay.live().len(), if listed { 3 } else { 1 });
            let s = run.actor.status();
            assert_eq!(s.socket, Socket::Probe);
            assert_eq!(s.next_attempt_ms, None);
            assert_eq!(s.auth_required, Some(true));
            assert_eq!(s.no_live, Some(NoLive::AuthRequired));
            assert_eq!(run.table.paused(&run.url), None);
            run.stop(Stop::Clean).await;

            // The restart: no live request at all, also after a probe that is refused.
            let stored = Stored {
                no_live: Some(NoLive::AuthRequired),
                ..answers()
            };
            let mut run = spawn_stored(Some(tap.addr), stored, None, live);
            assert_eq!(run.actor.status().no_live, Some(NoLive::AuthRequired));
            tokio::time::sleep(10 * DAY).await;
            assert_eq!(run.metrics.connections_opened.get(), 0);
            for says in [NO, "error: come back later"] {
                relay.say(Some(says));
                let refused = run.actor.probe(Vec::new()).await.unwrap();
                assert!(refused.probe.auth_required, "{says}");
                tokio::time::sleep(DAY).await;
                assert_eq!(relay.live(), Vec::<String>::new());
                let s = run.actor.status();
                assert_eq!(s.auth_required, Some(true), "{says}");
                assert_eq!(s.no_live, Some(NoLive::AuthRequired), "{says}");
            }

            relay.say(None);
            let passed = run.actor.probe(Vec::new()).await.unwrap();
            assert!(!passed.probe.auth_required);
            next_live(&mut run).await;
            assert_eq!(relay.live().len(), 1);
            let s = run.actor.status();
            assert_eq!(
                (s.socket, s.auth_required, s.no_live),
                (Socket::Connected, Some(false), None)
            );
            run.stop(Stop::Clean).await;
        }
    }

    /// What the actor said within an hour of its clock.
    async fn hour_of(run: &mut Run) -> Vec<Report> {
        let hour = Instant::now() + Duration::from_secs(3_600);
        drain(run, hour).await
    }

    /// The live sessions that opened within an hour of the clock of the actor and claim some time: not the row of a wait
    /// that ends, which covers nothing.
    async fn opened(run: &mut Run) -> Vec<SessionOpen> {
        let mut opens = Vec::new();
        for report in hour_of(run).await {
            match report {
                Report::SessionOpen(o) if o.method == Method::Live => opens.push(o),
                Report::SessionEnd(e) if e.started_ms == e.ended_ms => {
                    opens.retain(|o: &SessionOpen| o.session != e.session);
                }
                _ => {}
            }
        }
        opens
    }

    /// Property: a live session claims no time before the relay is known to answer a question that names no id: a probe
    /// found it, now or before. It starts at that instant, on the subscription that runs. No proof is a probe with no id to
    /// ask after an empty answer, one whose question for the ids is lost, and none is left of an earlier one once a probe
    /// finds the refusal, also when the next probe has no id to ask again. Source of truth: replay relays, one that serves
    /// its events and one that answers each such question with an empty `EOSE` (`Hostile::EmptyAnswer`).
    #[tokio::test(start_paused = true)]
    async fn no_claim_before_the_proof() {
        let events = fixtures::synthetic(3);
        let id = vec![events[0].id];
        let net = replay(config(events, 1, vec![Hostile::EmptyAnswer])).await;
        let (serves, refuses) = (net.addr(0), net.addr(1));
        let play = Play {
            up: Box::new(|text| match text.contains(r#""ids""#) {
                true => Up::Later(Vec::new()),
                false => Up::Pass(text.to_owned()),
            }),
            ..Play::pass()
        };
        let tap = Tap::play(refuses, play).await;
        let known = |refused| Stored {
            broad_filters_refused: refused,
            ..Stored::default()
        };
        let (none, some) = (Vec::new, || id.clone());
        for (relay, before, probes, proven, live) in [
            (serves, Some(false), vec![], true, true),
            (serves, None, vec![], false, true),
            (serves, None, vec![none()], true, true),
            (refuses, None, vec![none()], false, true),
            (tap.addr, None, vec![some()], false, true),
            (refuses, None, vec![some()], false, false),
            (refuses, Some(true), vec![none()], false, true),
            (refuses, Some(false), vec![some(), none()], false, true),
        ] {
            let case = format!("{relay} {before:?} {probes:?}");
            let mut run = spawn_stored(Some(relay), known(before), None, None);
            let first = opened(&mut run).await;
            assert_eq!(first.len(), usize::from(before == Some(false)), "{case}");
            let at = run.clock.unix_ms();
            let asked = !probes.is_empty();
            for ids in probes {
                run.actor.probe(ids).await.unwrap();
            }
            let opens = opened(&mut run).await;
            assert_eq!(opens.len(), usize::from(asked && proven), "{case}");
            assert!(opens.iter().all(|o| o.started_ms >= at), "{case}");
            let s = run.actor.status();
            assert_eq!(s.live_since_ms.is_some(), proven, "{case}");
            assert_eq!(s.socket == Socket::Connected, live, "{case}");
            run.stop(Stop::Clean).await;
        }
        // One subscription each: the start of the session asks no other.
        assert_eq!(net.live_subscriptions(0), 0);
        let live = |r: &&bigbrotr_replay::Req| r.sub.starts_with("live");
        assert_eq!(net.counters(0).reqs.iter().filter(live).count(), 3);
    }

    /// Property: an event of the live subscription proves it too: its copy carries the id of the session, which starts
    /// after it and never before. Source of truth: the event that the relay pushes.
    #[tokio::test(start_paused = true)]
    async fn an_event_is_a_proof() {
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let mut run = spawn_stored(Some(net.addr(0)), Stored::default(), None, None);
        assert!(opened(&mut run).await.is_empty());
        let now = unix_s(run.clock.unix_ms());
        net.publish(0, fixtures::synthetic_at(1, now).remove(0));
        let (mut copy, mut open) = (None, None);
        for report in hour_of(&mut run).await {
            match report {
                Report::Copy { copy: c, .. } if c.method() == Method::Live => {
                    copy = Some((c.session(), c.recv_ms()));
                }
                Report::SessionOpen(o) if o.method == Method::Live => open = Some(o),
                _ => {}
            }
        }
        let (session, recv_ms) = copy.expect("the event is no live copy");
        let open = open.expect("the event proves nothing");
        assert_eq!(session, open.session);
        assert!(open.started_ms >= recv_ms, "{open:?} {recv_ms}");
    }

    /// Property: the time in which live waits for the proof is a gap from its first second: the next recovery asks from
    /// there, whether the socket ended in between, or collect stopped, or the relay answered an earlier recovery with an
    /// empty `EOSE`, which says nothing. Source of truth: an event that the relay got while no socket of ours was there;
    /// the rows, which are all that a restart knows; the `REQ`s that the relay read.
    #[tokio::test(start_paused = true)]
    async fn a_wait_is_a_gap() {
        for stops in [false, true] {
            let net = replay(config(Vec::new(), 1, Vec::new())).await;
            // It answers a recovery with nothing while `hides`.
            let hides = Arc::new(AtomicBool::new(true));
            let hidden = Arc::clone(&hides);
            let play = Play {
                up: Box::new(move |text| match text.split('"').nth(3) {
                    Some(sub) if sub.starts_with("gap") && hidden.load(Ordering::SeqCst) => {
                        Up::Answer(format!(r#"["EOSE","{sub}"]"#))
                    }
                    _ => Up::Pass(text.to_owned()),
                }),
                ..Play::pass()
            };
            let tap = Tap::play(net.addr(0), play).await;
            let relay = Some(tap.addr);
            let mut run = spawn_stored(relay, Stored::default(), None, None);
            let from = run.clock.unix_ms();
            assert!(opened(&mut run).await.is_empty());
            net.kill(0).await;
            let ends = |r| match r {
                Report::SessionEnd(e) => Some(e),
                _ => None,
            };
            let rows = hour_of(&mut run).await.into_iter().filter_map(ends);
            let rows: Vec<SessionEnd> = rows.collect();
            let [row] = &rows[..] else {
                panic!("{stops}: {rows:?}");
            };
            let gap = row.gap_from_ms.flatten().unwrap();
            assert!((from..from + 1_000).contains(&gap), "{stops}: {row:?}");
            assert!(
                row.window.is_empty() && row.started_ms == row.ended_ms,
                "{row:?}"
            );
            if stops {
                let now = run.clock.unix_ms();
                run.stop(Stop::Clean).await;
                let stored = Stored {
                    gap_from_ms: Some(gap),
                    ..Stored::default()
                };
                run = spawn_stored(relay, stored, None, None);
                run.clock.step(now - BASE_MS);
            }
            let missed = fixtures::synthetic_at(1, unix_s(gap)).remove(0);
            net.publish(0, missed.clone());
            net.restart(0).await.unwrap();
            let (_, empty) = run.until_end().await;
            assert_eq!(
                (empty.method, empty.gap_from_ms),
                (Method::Req, Some(Some(gap)))
            );
            hides.store(false, Ordering::SeqCst);
            run.actor.probe(Vec::new()).await.unwrap();
            let (before, end) = run.until_end().await;
            let copies = before.iter().filter_map(|r| match r {
                Report::Copy { copy, .. } => Some((copy.event().id, copy.method())),
                _ => None,
            });
            assert_eq!(
                copies.collect::<Vec<_>>(),
                [(missed.id, Method::Req)],
                "{stops}"
            );
            assert_eq!((end.method, end.gap_from_ms), (Method::Req, Some(None)));
            let log = tap.log();
            let gaps = log.iter().filter(|f| f.text.starts_with(r#"["REQ","gap"#));
            let gaps: Vec<_> = gaps.map(|f| &f.text).collect();
            let since = format!(r#""since":{}"#, unix_s(gap) - 120);
            assert_eq!(gaps.len(), 2, "{stops}: {gaps:?}");
            assert!(gaps.iter().all(|r| r.contains(&since)), "{gaps:?}");
            assert!(run.actor.status().live_since_ms.is_some(), "{stops}");
        }
    }

    /// Property: where live asks the open filter alone, one `blocked:` to it waits for the next probe too, and the status
    /// says that and no login. A new start of the actor asks again at once, as one answer can be of the moment, and a
    /// probe that passes brings live back. Source of truth: the live `REQ`s that the relay got;
    /// docs/spec/collect.md#backoff, rule 8.
    #[tokio::test(start_paused = true)]
    async fn blocked_open_filter_waits_for_probe() {
        let net = replay(config(fixtures::synthetic(3), 1, Vec::new())).await;
        let (tap, relay) = scripted(&net, Some("blocked: not now")).await;
        for passes in [false, true] {
            relay.say(Some("blocked: not now"));
            let mut run = spawn_stored(Some(tap.addr), answers(), None, None);
            tokio::time::sleep(10 * DAY).await;
            assert_eq!(relay.live().len(), 1);
            let s = run.actor.status();
            assert_eq!(
                (s.socket, s.no_live, s.auth_required),
                (Socket::Probe, Some(NoLive::Blocked), None)
            );
            if passes {
                relay.say(None);
                run.actor.probe(Vec::new()).await.unwrap();
                next_live(&mut run).await;
                assert_eq!(run.actor.status().no_live, None);
            }
            run.stop(Stop::Clean).await;
        }
    }

    /// Property: with a key, a relay that takes the `AUTH` and answers `restricted:` to the authenticated live `REQ`
    /// gets that one and no new live `REQ` until its next probe. Each start asks once again, as the relay can have
    /// admitted the key meanwhile, so the stored flag does not hold the actor then. Source of truth: the replay relay,
    /// which checks the `AUTH`, and the frames at the tap; docs/spec/collect.md#backoff, rule 8.
    #[tokio::test(start_paused = true)]
    async fn auth_refused_waits_for_probe() {
        let net = replay(config(fixtures::synthetic(3), 0, vec![Hostile::AuthRead])).await;
        let authed = Arc::new(AtomicBool::new(false));
        let member = Arc::new(AtomicBool::new(false));
        let mut play = Play::pass();
        let (seen, is_member) = (authed.clone(), member.clone());
        play.up = Box::new(move |text| {
            if text.starts_with(r#"["AUTH""#) {
                seen.store(true, Ordering::SeqCst);
            }
            let sub = text.split('"').nth(3).unwrap_or("");
            let refused = seen.load(Ordering::SeqCst) && !is_member.load(Ordering::SeqCst);
            if text.starts_with(r#"["REQ""#) && refused {
                return Up::Answer(format!(r#"["CLOSED","{sub}","restricted: not a member"]"#));
            }
            Up::Pass(text.to_owned())
        });
        let tap = Tap::play(net.addr(0), play).await;
        let sent = |kind: &str| {
            let log = tap.log().into_iter();
            log.filter(|f| f.out && f.head() == (kind, "live")).count()
        };
        let auths = || {
            let log = tap.log().into_iter();
            log.filter(|f| f.out && f.text.starts_with(r#"["AUTH""#))
                .count()
        };
        let key = || Some(identity(Signer::from_secret([3; 32]).unwrap(), None));
        let mut run = spawn_stored(Some(tap.addr), answers(), key(), None);
        tokio::time::sleep(10 * DAY).await;
        assert_eq!(run.metrics.connections_opened.get(), 1);
        assert_eq!((sent("REQ"), auths()), (2, 1));
        let s = run.actor.status();
        assert_eq!((s.socket, s.auth_required), (Socket::Probe, Some(true)));

        // The relay admits the key: the probe passes with it, and live reads with `access = auth`.
        member.store(true, Ordering::SeqCst);
        authed.store(false, Ordering::SeqCst);
        let passed = run.actor.probe(Vec::new()).await.unwrap();
        assert!(passed.probe.auth_required, "the anonymous reader stays out");
        // First the anonymous session that the relay refuses.
        while next_live(&mut run).await.access != Access::Auth {}
        run.stop(Stop::Clean).await;
    }

    /// Property: a relay whose name has no address fails for 2 h; the actor of the next start of collect dials it at
    /// the stored `next_attempt`, not at once, and its next wait is the hourly one: 1 h, ± 20%. A time that is further
    /// away than the longest wait, as after a step of the clock, counts as that wait. Source of truth: the times of the
    /// lookups; docs/spec/collect.md#backoff, the failure ladder.
    #[tokio::test(start_paused = true)]
    async fn ladder_survives_restart() {
        let hour = Duration::from_secs(3_600);
        let run = spawn_stored(None, answers(), None, None);
        tokio::time::sleep(2 * hour).await;
        let s = run.actor.status();
        assert_eq!(s.socket, Socket::Backoff);
        let left = s.next_attempt_ms.unwrap() - run.clock.unix_ms_at(Instant::now());
        assert!(left > 0);
        run.stop(Stop::Clean).await;

        let stored = |next_ms: i64| Stored {
            ladder: Ladder {
                failures: s.attempts,
                next_attempt_ms: Some(BASE_MS + next_ms),
            },
            ..answers()
        };
        let start = Instant::now();
        let mut run = spawn_stored(None, stored(left), None, None);
        turn().await;
        let waits = run.actor.status();
        assert_eq!(
            (waits.socket, waits.next_attempt_ms, waits.attempts),
            (Socket::Backoff, Some(BASE_MS + left), s.attempts)
        );
        let first = run.lookups.recv().await.unwrap();
        assert_eq!(
            first - start,
            Duration::from_millis(u64::try_from(left).unwrap())
        );
        let next = run.lookups.recv().await.unwrap() - first;
        assert!((hour * 4 / 5..=hour * 6 / 5).contains(&next), "{next:?}");
        run.stop(Stop::Clean).await;

        let start = Instant::now();
        let mut run = spawn_stored(None, stored(i64::MAX - BASE_MS), None, None);
        let first = run.lookups.recv().await.unwrap() - start;
        assert_eq!(first, 6 * hour);
        // A time that is past: at once.
        let start = Instant::now();
        let mut run = spawn_stored(None, stored(-60_000), None, None);
        assert_eq!(run.lookups.recv().await.unwrap(), start);
    }

    /// Property: `CLOSED blocked:` to the last filter of a live `REQ` that lists kinds refuses this installation: the
    /// host pause of 60 s, one refusal with the key `blocked`, a session status `refused`, and no failure of the
    /// ladder; after the pause the subscription comes back once the relay serves. A relay whose `REQ` lists no kinds
    /// refused the filter: no pause, no refusal, and no other `REQ` until a probe. Source of truth: the reports, the
    /// times and the frames; docs/spec/collect.md#backoff, rule 8.
    #[tokio::test(start_paused = true)]
    async fn blocked_is_refused() {
        const NO: &str = "blocked: your address is not welcome";
        let net = replay(config(fixtures::synthetic(3), 1, Vec::new())).await;
        let (tap, relay) = scripted(&net, Some(NO)).await;
        let (_tx, rx) = tokio::sync::watch::channel(lists(&[]));
        let mut run = spawn_stored(Some(tap.addr), answers(), None, Some(rx));
        let refusal = loop {
            if let Report::Refused { refusal, .. } = run.next().await {
                break refusal;
            }
        };
        assert_eq!((refusal.key(), refusal.is_no()), ("blocked", true));
        turn().await;
        assert_eq!(relay.live().len(), 3, "the three filters, once each");
        let s = run.actor.status();
        assert_eq!(s.socket, Socket::Refused);
        assert_eq!(s.auth_required, None);
        assert!(run.table.paused(&run.url).is_some());
        let at = Instant::now();
        relay.say(None);
        next_live(&mut run).await;
        let waited = at.elapsed().as_secs();
        assert!((48..=75).contains(&waited), "{waited}");
        run.stop(Stop::Clean).await;

        relay.live();
        relay.say(Some(NO));
        let mut run = spawn_stored(Some(tap.addr), answers(), None, None);
        tokio::time::sleep(10 * DAY).await;
        assert_eq!(relay.live().len(), 1);
        assert_eq!(run.table.paused(&run.url), None);
        assert_eq!(run.actor.status().socket, Socket::Probe);
        while let Ok(report) = run.reports.try_recv() {
            assert!(!matches!(report, Report::Refused { .. }), "{report:?}");
        }
    }

    /// Property: a list that the relay took and closes later ends the session as any other, and the next
    /// connection asks it again (docs/spec/collect.md#live-filter, the last sentence of "The filter that a relay
    /// took"): the relay refused none of the other filters.
    #[tokio::test(start_paused = true)]
    async fn a_taken_list_closed_later_is_asked_again() {
        for why in [
            "auth-required: the time of guests is over",
            "restricted: too many reads",
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let (_tx, rx) = tokio::sync::watch::channel(lists(&[]));
            let mut run = spawn_listing(listener.local_addr().unwrap(), None, rx);
            let mut relay = accept(&listener).await;
            let known = read(&mut relay).await;
            write(&mut relay, r#"["EOSE","live"]"#).await;
            next_live(&mut run).await;
            write(&mut relay, &format!(r#"["CLOSED","live","{why}"]"#)).await;
            let again = tokio::time::timeout(DAY, accept(&listener)).await;
            let s = run.actor.status();
            let mut relay =
                again.unwrap_or_else(|_| panic!("{why}: no connection in a day: {s:?}"));
            assert_eq!(read(&mut relay).await, known, "{why}");
            run.stop(Stop::Clean).await;
        }
    }

    /// Property: a relay that takes each live `REQ` only to close it with a fixed refusal gets no connection for each
    /// of them for ever: the known kinds three times in a day, then each other filter once, then nothing before a
    /// probe. Source of truth: the `REQ`s that the listener read; docs/spec/collect.md#live-filter.
    #[tokio::test(start_paused = true)]
    async fn a_list_taken_only_to_be_closed_ends() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (_tx, rx) = tokio::sync::watch::channel(lists(&[]));
        let run = spawn_listing(listener.local_addr().unwrap(), None, rx);
        let mut asked = Vec::new();
        while let Ok(mut relay) = tokio::time::timeout(DAY / 2, accept(&listener)).await {
            asked.push(read(&mut relay).await);
            write(&mut relay, r#"["EOSE","live"]"#).await;
            write(&mut relay, r#"["CLOSED","live","restricted: no"]"#).await;
        }
        assert_eq!(asked.len(), 5, "{asked:?}");
        assert!(asked[..3].iter().all(|f| *f == asked[0]), "{asked:?}");
        assert!(
            asked[3] != asked[0] && asked[3].contains("kinds"),
            "{asked:?}"
        );
        assert_eq!(asked[4], r#"["REQ","live",{"limit":0}]"#);
        let s = run.actor.status();
        assert_eq!((s.socket, s.auth_required), (Socket::Probe, Some(true)));
        run.stop(Stop::Clean).await;
    }

    /// The `req` rows of the live socket note the kinds as a history row does. Kinds 1 and 24133 are kept: the live
    /// `REQ` and its recovery ask both (docs/spec/collect.md#live-filter), and the live row notes both kept. But
    /// relays do not store ephemeral events, so the history coverage of kind 24133 stays unknown
    /// (docs/spec/collect.md#levels): the rows of the early events and of the recovery note kind 1 only. Hostile: the
    /// relay answers `limit:0` with an event of kind 24133, and serves one to the recovery too. Each is a `req` copy
    /// of its session, a sighting, and no note changes. Race: the actor stops while the recovery waits for its
    /// `EOSE`. The recovery ends `interrupted` with the filter of its open row. Source of truth: the policy resolved
    /// here by hand, and the frames that the scripted relay reads.
    #[tokio::test(start_paused = true)]
    async fn live_req_rows_note_the_history_kinds() {
        let rules = [
            (Selector::Kind(Kind(1)), Level::Full),
            (Selector::Kind(Kind(24_133)), Level::Full),
        ];
        let policy = KindPolicy::new(&rules, Level::Skip).unwrap();
        let key = &fixtures::keys()[0];
        let ephemeral =
            |at: u64| fixtures::signed(key, at, Kind(24_133), Vec::new(), String::new());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut run = spawn_admitting(listener.local_addr().unwrap(), policy, Arc::new(|_| None));
        let mut relay = accept(&listener).await;
        assert_eq!(
            read(&mut relay).await,
            r#"["REQ","live",{"kinds":[1,24133],"limit":0}]"#
        );

        // Events before `EOSE`. The clock is held until the live session starts, so the
        // event is read before the 30 s of the first-event rule.
        let early = ephemeral(fixtures::SYNTHETIC_BASE);
        write(&mut relay, &event_msg("live", &early)).await;
        let Report::SessionOpen(open) = run.held().await else {
            panic!("want the early session");
        };
        let early_filter = r#"{"kinds":[1,24133],"limit":0,"kept":[[1,1]]}"#;
        assert_eq!((open.method, &*open.filter), (Method::Req, early_filter));
        let Report::Copy { copy, .. } = run.held().await else {
            panic!("want the copy of the early event");
        };
        assert_eq!(
            (copy.event().id, copy.method(), copy.session()),
            (early.id, Method::Req, open.session)
        );
        write(&mut relay, r#"["EOSE","live"]"#).await;
        let Report::SessionEnd(end) = run.held().await else {
            panic!("want the end of the early session");
        };
        assert_eq!(
            (end.session, end.status, &*end.filter),
            (open.session, Status::Interrupted, early_filter)
        );
        let Report::SessionOpen(live) = run.held().await else {
            panic!("want the live session");
        };
        assert_eq!(live.method, Method::Live);
        assert!(
            live.filter.contains(r#""kept":[[1,1],[24133,24133]]"#),
            "{}",
            live.filter
        );

        // The relay closes the socket; the next one asks the gap with the kinds of live.
        relay.close(None).await.unwrap();
        let end = run.end().await;
        assert_eq!(end.session, live.session);
        let mut relay = accept(&listener).await;
        assert_eq!(
            read(&mut relay).await,
            r#"["REQ","live",{"kinds":[1,24133],"limit":0}]"#
        );
        let gap = run.open().await;
        let since = unix_s(end.ended_ms) - 120;
        let until = unix_s(gap.started_ms) + 900;
        assert_eq!(
            read(&mut relay).await,
            format!(
                r#"["REQ","gap",{{"kinds":[1,24133],"since":{since},"until":{until},"limit":500}}]"#
            )
        );
        let gap_filter = format!(
            r#"{{"kinds":[1,24133],"since":{since},"until":{until},"limit":500,"kept":[[1,1]]}}"#
        );
        assert_eq!((gap.method, &gap.filter), (Method::Req, &gap_filter));
        let served = ephemeral(since + 1);
        write(&mut relay, &event_msg("gap", &served)).await;
        let Report::Copy { copy, .. } = run.next().await else {
            panic!("want the copy of the recovery");
        };
        assert_eq!(
            (copy.event().id, copy.method(), copy.session()),
            (served.id, Method::Req, gap.session)
        );

        let rest = run.stop(Stop::Clean).await;
        let [Report::SessionEnd(end)] = rest.as_slice() else {
            panic!("want the end of the recovery, got {rest:?}");
        };
        assert_eq!(
            (end.session, end.status, end.found, &end.filter),
            (gap.session, Status::Interrupted, 1, &gap_filter)
        );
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
    /// at the `gap_from_ms` it gets (W). The final row of the live session reports the gap start that its end
    /// leaves (its own end), and the row of the recovery, whose `EOSE` came after the new live session started,
    /// reports no gap (docs/spec/collect.md#live, "the kept start of a gap").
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
        assert_eq!(end.gap_from_ms, Some(Some(end.ended_ms)));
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
        // 900 s past the time of the request.
        let until = c.reqs[2].filters[0].until.unwrap();
        let asked = until - 900;
        let want = Filter {
            since: Some(since),
            until: Some(until),
            limit: Some(500),
            ..Filter::default()
        };
        assert_eq!(c.reqs[2].filters, [want]);
        // The session row names the time of the request, which lies between the end of the session and the time the
        // relay read the request.
        assert_eq!(asked, unix_s(gap.started_ms));
        assert!(unix_s(end.ended_ms) <= asked);
        assert!(asked <= unix_s(run.clock.unix_ms_at(c.requests[2])));
        // The policy keeps every kind, so the recovery asks every kind; as a `req` row it notes the ephemeral kinds
        // skipped (docs/spec/collect.md#levels).
        assert_eq!(
            gap.filter,
            format!(r#"{{"since":{since},"until":{until},"limit":500,"skipped":[[20000,29999]]}}"#)
        );
        got.sort_unstable();
        let mut want: Vec<_> = corpus.iter().map(|e| e.id).collect();
        want.sort_unstable();
        assert_eq!(got, want);
        assert_eq!(gap_end.status, Status::Interrupted);
        assert_eq!(
            gap_end.window,
            Window {
                t_from: asked + 1,
                t_to: asked + 1
            }
        );
        assert_eq!(gap_end.gap_from_ms, Some(None));

        // After a restart of collect: the first subscription asks from W − 120 s.
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let w = BASE_MS - 3_600_000;
        let mut run = spawn(Some((&net, 0)), Some(w));
        let gap = run.open().await;
        assert_eq!(gap.method, Method::Req);
        let (_, gap_end) = run.until_end().await;
        assert_eq!(gap_end.session, gap.session);
        assert_eq!(gap_end.gap_from_ms, Some(None));
        let c = net.counters(0);
        assert_eq!(c.reqs[1].sub, "gap");
        assert_eq!(c.reqs[1].filters[0].since, Some(unix_s(w) - 120));
        assert_eq!(c.reqs[1].filters[0].until, Some(unix_s(BASE_MS) + 900));
    }

    /// Property: no session covers a time in which the machine slept: the wall clock went on by 8 h and the clock of the
    /// timers stood still. The live session ends at its last frame, whatever the actor meets first: the end of the socket, as
    /// the relay gave up; an event on a socket that still lives; a stop of collect. The gap starts there, and the next
    /// connection asks it. Source of truth: the script; the last frame is the answer to the live `REQ`, before the sleep.
    #[tokio::test(start_paused = true)]
    async fn a_sleep_of_the_host_is_a_gap() {
        const SLEEP_MS: i64 = 8 * 3_600_000;
        for first in ["the relay gave up", "an event", "a stop"] {
            let net = replay(config(fixtures::synthetic(1), 1, Vec::new())).await;
            let mut run = spawn(Some((&net, 0)), None);
            let open = run.open().await;
            run.clock.step(SLEEP_MS);
            match first {
                "an event" => {
                    let at = unix_s(BASE_MS + SLEEP_MS);
                    net.publish(0, fixtures::synthetic_at(1, at).remove(0));
                }
                "a stop" => run.actor.stop(Stop::Clean),
                _ => net.kill(0).await,
            }
            let end = run.end().await;
            assert_eq!(
                (end.session, end.status),
                (open.session, Status::Interrupted),
                "{first}"
            );
            assert_eq!(end.cause.as_deref(), Some("machine_slept"), "{first}");
            let covers_ms = end.ended_ms - open.started_ms;
            assert!((0..1_000).contains(&covers_ms), "{first}: {covers_ms} ms");
            assert_eq!(end.gap_from_ms, Some(Some(end.ended_ms)), "{first}");
            if first == "a stop" {
                continue;
            }
            if first == "the relay gave up" {
                net.restart(0).await.unwrap();
            }
            let since = format!(r#""since":{},"#, unix_s(end.ended_ms) - 120);
            let gap = loop {
                match run.next().await {
                    Report::SessionOpen(o) if o.method == Method::Req => break o,
                    _ => {}
                }
            };
            assert!(gap.filter.contains(&since), "{first}: {}", gap.filter);
        }
    }

    /// Property: a wall clock that is set back, or forward by less than the 10 s that a session may go unread, ends no live
    /// session; one that is set forward by more ends it at its last frame. Source of truth: docs/spec/collect.md#sleep.
    #[tokio::test(start_paused = true)]
    async fn a_step_of_the_clock_claims_nothing() {
        for (step_ms, ends) in [(-3_600_000, false), (10_000, false), (11_000, true)] {
            let net = replay(config(fixtures::synthetic(1), 1, Vec::new())).await;
            let mut run = spawn(Some((&net, 0)), None);
            let open = run.open().await;
            run.clock.step(step_ms);
            net.publish(0, fixtures::synthetic_at(1, unix_s(BASE_MS)).remove(0));
            let ended = loop {
                match run.next().await {
                    Report::Copy { .. } => break false,
                    Report::SessionEnd(e) if e.session == open.session => {
                        assert_eq!(e.cause.as_deref(), Some("machine_slept"));
                        assert!(e.ended_ms - open.started_ms < 1_000);
                        break true;
                    }
                    _ => {}
                }
            };
            assert_eq!(ended, ends, "{step_ms} ms");
        }
    }

    /// Property: the recovery `REQ` carries `limit` = the relay's page (docs/spec/collect.md#live, "The session of a
    /// recovery"). A relay that returns 100 events for a filter with no `limit` and takes a `limit` up to 1,000
    /// (NIP-11) sends the 300 events of the gap. Restricted: on a relay with a `max_limit` of
    /// 200, a walk that measured that cut lowers the page, and the next recovery asks 200. Source of truth: the corpus,
    /// and the filters that the relay got.
    #[tokio::test(start_paused = true)]
    async fn recovery_has_limit() {
        let gap_limits = |net: &bigbrotr_replay::Handle| -> Vec<Option<usize>> {
            let reqs = net.counters(0).reqs.into_iter();
            reqs.filter(|r| r.sub.starts_with("gap"))
                .map(|r| r.filters[0].limit)
                .collect()
        };
        // An hour before `BASE_MS`, so inside the gap.
        let base = unix_s(BASE_MS) - 3_600;
        let corpus = fixtures::synthetic_at(300, base);
        let net = replay(config(corpus, 1, Vec::new())).await;
        let tap = Tap::play(net.addr(0), Play::stated(100, 1_000)).await;
        let mut run = spawn_at(Some(tap.addr), Some(BASE_MS - 3_600_000));
        let gap = run.open().await;
        assert_eq!(gap.method, Method::Req);
        let (reports, end) = run.until_end().await;
        assert_eq!(end.session, gap.session);
        let copies = reports.iter().filter(|r| matches!(r, Report::Copy { .. }));
        assert_eq!(copies.count(), 300);
        assert_eq!(gap_limits(&net), [Some(500)]);

        // Two whole answers of 200 show the cut.
        let corpus = fixtures::synthetic_at(500, base);
        let net = replay(config(corpus, 1, Vec::new())).await;
        let tap = Tap::play(net.addr(0), Play::stated(200, 200)).await;
        let mut run = spawn_at(Some(tap.addr), None);
        assert_eq!(run.open().await.method, Method::Live);
        let w = Window {
            t_from: base,
            t_to: base + 500,
        };
        run.actor.history(w, Class::Paged, SessionId(101), None);
        loop {
            match run.next().await {
                Report::Checkpoint { session, .. } => run.actor.check(session, Vec::new()),
                Report::SessionEnd(e) if e.session == SessionId(101) => {
                    assert_eq!((e.status, e.window), (Status::Ok, w));
                    break;
                }
                _ => {}
            }
        }
        // The socket ends, and the next one asks its gap.
        tap.reset.notify_waiters();
        while gap_limits(&net).is_empty() {
            run.next().await;
        }
        // As the actor sent it: the tap lowers no `limit` of 200.
        assert!(
            tap.log()
                .iter()
                .any(|f| f.head() == ("REQ", "gap") && f.text.ends_with(r#""limit":200}]"#))
        );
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

        // The live `REQ`, and the recovery from W − 120 s to 900 s past the request time.
        assert_eq!(read(&mut relay).await, r#"["REQ","live",{"limit":0}]"#);
        let asked = read(&mut relay).await;
        let Report::SessionOpen(first) = run.held().await else {
            panic!("want the recovery session");
        };
        assert_eq!(first.method, Method::Req);
        let asked_s = unix_s(first.started_ms);
        let until = asked_s + 900;
        let since = unix_s(w) - 120;
        assert_eq!(
            asked,
            format!(r#"["REQ","gap",{{"since":{since},"until":{until},"limit":500}}]"#)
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
        let Report::Refused { .. } = run.held().await else {
            panic!("want the refusal");
        };
        let t3 = unix_s(refused.ended_ms);
        assert!(
            t3 > asked_s,
            "the live session ended after the recovery request"
        );
        write(&mut relay, r#"["EOSE","gap"]"#).await;
        let Report::SessionEnd(first_end) = run.held().await else {
            panic!("want the end of the recovery session");
        };
        assert_eq!(first_end.session, first.session);
        assert_eq!(read(&mut relay).await, r#"["CLOSE","gap"]"#);

        // After the pause: the live `REQ` and the recovery of the refused session, the second of the socket: its own id.
        assert_eq!(read(&mut relay).await, r#"["REQ","live",{"limit":0}]"#);
        let asked = tokio::time::timeout(Duration::from_secs(30), read(&mut relay))
            .await
            .expect("no recovery REQ for the refused live session");
        let Report::SessionOpen(second) = run.held().await else {
            panic!("want the second recovery session");
        };
        assert_eq!(second.method, Method::Req);
        let asked_s = unix_s(second.started_ms);
        assert!(t3 <= asked_s);
        let until = asked_s + 900;
        assert_eq!(
            asked,
            format!(
                r#"["REQ","gap-1",{{"since":{},"until":{until},"limit":500}}]"#,
                t3 - 120
            )
        );

        // The relay reads nothing more, so it sends no pong: two missed pongs end the socket at its last frame.
        let second_end = run.end().await;
        assert_eq!(second_end.session, second.session);
        assert_eq!(second_end.status, Status::Interrupted);
        assert_eq!(second_end.ended_ms, second.started_ms);
    }

    /// The live `REQ` to a relay that is not known to ignore `limit:0`.
    const PLAIN: &str = r#"["REQ","live",{"limit":0}]"#;

    /// The reports of `run` up to `until`, on the paused clock: a full channel would hold the actor.
    async fn drain(run: &mut Run, until: Instant) -> Vec<Report> {
        let mut got = Vec::new();
        while let Ok(r) = tokio::time::timeout_at(until, run.reports.recv()).await {
            got.push(r.expect("the actor ended"));
        }
        got
    }

    /// Where the relay of `limit_zero_ignored_once` puts its `CLOSED rate-limited:`.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Refuses {
        /// In place of the `EOSE` of each answer.
        NoEose,
        /// Right after the `EOSE` of each answer.
        AfterEose,
        /// In answer to each `REQ` that asks from now.
        FromNow,
    }

    /// A relay that reads `limit:0` as its page of 500, the newest of its 600 events, and refuses the live
    /// subscription with `CLOSED rate-limited:`, in each order of frames of `Refuses`. The page comes once in 10
    /// minutes, across the pauses and a lost connection: the first live `REQ` has `limit:0` alone, each later one
    /// `since` = its own time beside it. When the relay refuses no more, the live session starts, gets a new event,
    /// and its renewal after 24 h asks from the time of that `REQ`. Source of truth: the frames at the tap, with the
    /// time of each live `REQ`.
    #[tokio::test(start_paused = true)]
    async fn limit_zero_ignored_once() {
        for order in [Refuses::NoEose, Refuses::AfterEose, Refuses::FromNow] {
            limit_zero_ignored(order).await;
        }
    }

    async fn limit_zero_ignored(order: Refuses) {
        const SLOW: &str = "rate-limited: slow down";
        let secs = Duration::from_secs;
        let store = fixtures::synthetic_at(600, unix_s(BASE_MS) - 1_800);
        let net = Arc::new(replay(config(store, 1, Vec::new())).await);
        let asked: Arc<Mutex<Vec<(Instant, String)>>> = Arc::default();
        let refuses = Arc::new(AtomicBool::new(true));
        let closed = format!(r#"["CLOSED","live","{SLOW}"]"#);
        let play = Play {
            up: Box::new({
                let (asked, refuses, closed) = (asked.clone(), refuses.clone(), closed.clone());
                move |text| {
                    if text.starts_with(r#"["REQ","live"#) {
                        let at = Instant::now();
                        asked.lock().unwrap().push((at, text.to_owned()));
                        let refused = order == Refuses::FromNow && text != PLAIN;
                        if refused && refuses.load(Ordering::SeqCst) {
                            return Up::Answer(closed.clone());
                        }
                    }
                    Up::Pass(text.replace(r#""limit":0"#, r#""limit":500"#))
                }
            }),
            down: Box::new({
                let (refuses, net) = (refuses.clone(), net.clone());
                move |text| {
                    if text == r#"["EOSE","live"]"# && refuses.load(Ordering::SeqCst) {
                        match order {
                            Refuses::NoEose => return Some(closed.clone()),
                            Refuses::AfterEose => net.closed(0, SLOW),
                            Refuses::FromNow => {}
                        }
                    }
                    Some(text.to_owned())
                }
            }),
        };
        let tap = Tap::play(net.addr(0), play).await;
        let start = Instant::now();
        let mut run = spawn_at(Some(tap.addr), None);
        let mut got = drain(&mut run, start + secs(300)).await;
        tap.reset.notify_waiters();
        got.extend(drain(&mut run, start + secs(600)).await);

        let served = || {
            tap.log()
                .iter()
                .filter(|f| !f.out && f.head() == ("EVENT", "live"))
                .count()
        };
        assert_eq!(served(), 500, "{order:?}");
        let copies: Vec<_> = got
            .iter()
            .filter_map(|r| match r {
                Report::Copy { copy, .. } => Some((copy.event().id, copy.method())),
                _ => None,
            })
            .collect();
        assert!(copies.iter().all(|(_, method)| *method == Method::Req));
        let ids: HashSet<_> = copies.iter().map(|(id, _)| *id).collect();
        assert_eq!((copies.len(), ids.len()), (500, 500), "{order:?}");
        // A live `REQ` that asks from now went out on each of the two connections; when the relay refuses only those,
        // the first one keeps its subscription.
        for conn in usize::from(order == Refuses::FromNow)..2 {
            let from_now = tap
                .log()
                .iter()
                .any(|f| f.conn == conn && f.out && f.head() == ("REQ", "live") && f.text != PLAIN);
            assert!(from_now, "{order:?}, connection {conn}");
        }

        refuses.store(false, Ordering::SeqCst);
        let live = loop {
            match run.next().await {
                Report::SessionOpen(o) if o.filter.contains("start") => break o,
                _ => {}
            }
        };
        let since = unix_s(
            run.clock
                .unix_ms_at(asked.lock().unwrap().last().unwrap().0),
        );
        assert_eq!(
            live.filter,
            format!(r#"{{"since":{since},"limit":0,"start":"since"}}"#)
        );
        let key = &fixtures::keys()[0];
        let new = fixtures::signed(key, since, Kind(1), Vec::new(), "new".to_owned());
        net.publish(0, new.clone());
        loop {
            match run.next().await {
                // The recovery of a session that the relay refused can bring the event too.
                Report::Copy { copy, .. } if copy.method() == Method::Live => {
                    assert_eq!((copy.event().id, copy.session()), (new.id, live.session));
                }
                Report::SessionEnd(e) if e.session == live.session => {
                    assert_eq!((e.status, e.found), (Status::Ok, 1), "the renewal");
                    break;
                }
                _ => {}
            }
        }
        while run.open().await.method != Method::Live {}
        assert_eq!(served(), 501, "the page and the new event");

        let asked = asked.lock().unwrap().clone();
        assert_eq!(asked[0].1, PLAIN);
        assert!(asked.len() > 3, "{asked:?}");
        for (n, (at, text)) in asked.iter().enumerate().skip(1) {
            let since = unix_s(run.clock.unix_ms_at(*at));
            let sub = if n + 1 == asked.len() {
                "live-1"
            } else {
                "live"
            };
            let want = format!(r#"["REQ","{sub}",{{"since":{since},"limit":0}}]"#);
            assert_eq!(*text, want, "{order:?}");
        }
    }

    /// How the next connection of a scripted relay is asked: its first live `REQ` gets `events` and no `EOSE`, and the
    /// socket is lost. Whether the new `REQ` asks from now; else it is `limit:0` alone.
    async fn asks_from_now(events: &[bigbrotr_core::Event]) -> bool {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut run = spawn_at(Some(listener.local_addr().unwrap()), None);
        let mut relay = accept(&listener).await;
        assert_eq!(read(&mut relay).await, PLAIN);
        for e in events {
            write(&mut relay, &event_msg("live", e)).await;
            assert_eq!(held_copy(&mut run, e).await, Method::Req);
        }
        drop(relay);
        let req = read(&mut accept(&listener).await).await;
        let now = unix_s(run.clock.unix_ms_at(Instant::now()));
        let from_now = req == format!(r#"["REQ","live",{{"since":{now},"limit":0}}]"#);
        assert!(from_now || req == PLAIN, "{req}");
        from_now
    }

    /// The method of the copy of `e`, the next one of `run`, with the clock held.
    async fn held_copy(run: &mut Run, e: &bigbrotr_core::Event) -> Method {
        loop {
            if let Report::Copy { copy, .. } = run.held().await {
                assert_eq!(copy.event().id, e.id);
                return copy.method();
            }
        }
    }

    /// A page of the store shows by 200 events more than 120 s old, with no `EOSE` too; 199 of them, with 300 new ones
    /// beside them, are what a relay that keeps to `limit:0` can pass on live (docs/spec/collect.md#live). Source of
    /// truth: the frames that a scripted relay reads on its next connection.
    #[tokio::test(start_paused = true)]
    async fn stored_page_needs_200_old_events() {
        let now = unix_s(BASE_MS);
        let old = fixtures::synthetic_at(200, now - 1_800);
        let new = fixtures::synthetic_at(300, now);
        assert!(!asks_from_now(&[&new, &old[..199]].concat()).await);
        assert!(asks_from_now(&old).await);
    }

    /// A relay that keeps to `limit:0`, never sends `EOSE` and passes on live events, old ones too: 199 before the 30 s
    /// of the answer and 200 from there on, which are copies of the live session. It gets `limit:0` alone on its next
    /// connection, so an event of an hour ago that someone publishes there still comes, as a `live` copy. Source of
    /// truth: the frames that a scripted relay reads, and the reports.
    #[tokio::test(start_paused = true)]
    async fn relay_with_no_eose_keeps_its_late_events() {
        let old = fixtures::synthetic_at(400, unix_s(BASE_MS) - 1_800);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut run = spawn_at(Some(listener.local_addr().unwrap()), None);
        let mut relay = accept(&listener).await;
        assert_eq!(read(&mut relay).await, PLAIN);
        for (n, e) in old[..399].iter().enumerate() {
            if n == 199 {
                tokio::time::advance(Duration::from_secs(30)).await;
            }
            write(&mut relay, &event_msg("live", e)).await;
            let want = if n < 199 { Method::Req } else { Method::Live };
            assert_eq!(held_copy(&mut run, e).await, want, "event {n}");
        }
        drop(relay);
        let mut relay = accept(&listener).await;
        assert_eq!(read(&mut relay).await, PLAIN);
        tokio::time::advance(Duration::from_secs(30)).await;
        write(&mut relay, &event_msg("live", &old[399])).await;
        assert_eq!(held_copy(&mut run, &old[399]).await, Method::Live);
    }

    /// Each live `REQ` of one socket has its own 30 s and its own count of old events. A relay sends 199 of them and
    /// refuses the subscription with `rate-limited:`; the `REQ` goes out again on the same socket after the pause of
    /// 60 s or more, and gets 199 others 10 s later. All are `req` copies, and the two answers do not add up to a page
    /// of the store: the next connection gets `limit:0` alone. Source of truth: the frames that a scripted relay reads,
    /// and the reports.
    #[tokio::test(start_paused = true)]
    async fn second_req_of_one_socket() {
        let old = fixtures::synthetic_at(398, unix_s(BASE_MS) - 3_600);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut run = spawn_at(Some(listener.local_addr().unwrap()), None);
        let mut relay = accept(&listener).await;
        assert_eq!(read(&mut relay).await, PLAIN);
        for e in &old[..199] {
            write(&mut relay, &event_msg("live", e)).await;
            assert_eq!(held_copy(&mut run, e).await, Method::Req);
        }
        write(&mut relay, r#"["CLOSED","live","rate-limited: slow"]"#).await;
        assert_eq!(read(&mut relay).await, PLAIN);
        tokio::time::advance(Duration::from_secs(10)).await;
        for e in &old[199..] {
            write(&mut relay, &event_msg("live", e)).await;
            assert_eq!(held_copy(&mut run, e).await, Method::Req);
        }
        drop(relay);
        assert_eq!(read(&mut accept(&listener).await).await, PLAIN);
    }

    /// A scripted relay that reads only the upgrade: its receive buffer is at the kernel minimum, so the actor's
    /// send buffer holds the rest of what the actor writes.
    async fn deaf_relay(
        gap_from_ms: Option<i64>,
    ) -> (TcpListener, Run, WebSocketStream<TcpStream>) {
        let socket =
            socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
        socket.set_recv_buffer_size(1).unwrap();
        socket.set_nonblocking(true).unwrap();
        let addr: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
        socket.bind(&addr.into()).unwrap();
        socket.listen(8).unwrap();
        let listener = TcpListener::from_std(socket.into()).unwrap();
        let run = spawn_at(Some(listener.local_addr().unwrap()), gap_from_ms);
        let (tcp, _) = listener.accept().await.unwrap();
        let relay = tokio_tungstenite::accept_async(tcp).await.unwrap();
        (listener, run, relay)
    }

    /// Fills the socket buffers and the send buffer of the actor: the WebSocket layer of the actor answers each ping
    /// with a pong of the same payload, which the relay never reads. Twice the largest send buffer the host gives a
    /// socket (the third value of `tcp_wmem`), in pings; returns their count.
    async fn fill(relay: &mut WebSocketStream<TcpStream>) -> usize {
        let wmem = std::fs::read_to_string("/proc/sys/net/ipv4/tcp_wmem").unwrap();
        let wmem_max: usize = wmem.split_whitespace().nth(2).unwrap().parse().unwrap();
        let pings = 2 * wmem_max / PING_PAYLOAD.len();
        for _ in 0..pings {
            relay
                .feed(Message::Ping(PING_PAYLOAD.to_vec().into()))
                .await
                .unwrap();
        }
        relay.flush().await.unwrap();
        pings
    }

    /// The queues of a TCP socket in bytes, from `/proc/net/tcp`: the count of the kernel, not of the actor.
    struct Queues {
        /// Sent and not acknowledged, or not sent.
        tx: usize,
        /// Received and not read.
        rx: usize,
    }

    /// The queues of the actor's socket and of the relay's.
    fn queues(relay: &WebSocketStream<TcpStream>) -> (Queues, Queues) {
        // An address as `/proc/net/tcp` prints it: the four bytes as one native integer, then the port.
        fn hex(addr: SocketAddr) -> String {
            let SocketAddr::V4(v4) = addr else {
                panic!("an IPv4 relay")
            };
            format!(
                "{:08X}:{:04X}",
                u32::from_ne_bytes(v4.ip().octets()),
                v4.port()
            )
        }
        let tcp = relay.get_ref();
        let (relay_end, actor_end) = (
            hex(tcp.local_addr().unwrap()),
            hex(tcp.peer_addr().unwrap()),
        );
        let table = std::fs::read_to_string("/proc/net/tcp").unwrap();
        let of = |local: &str, remote: &str| {
            let row = table
                .lines()
                .map(|l| l.split_whitespace().collect::<Vec<_>>())
                .find(|f| f.get(1) == Some(&local) && f.get(2) == Some(&remote))
                .unwrap();
            let (tx, rx) = row[4].split_once(':').unwrap();
            Queues {
                tx: usize::from_str_radix(tx, 16).unwrap(),
                rx: usize::from_str_radix(rx, 16).unwrap(),
            }
        };
        (of(&actor_end, &relay_end), of(&relay_end, &actor_end))
    }

    /// Waits until the actor has read and answered every ping the relay sent: the actor's socket acknowledged each
    /// (an event of the kernel, in real time, which the paused clock does not see), then no task can run. On the
    /// paused clock the time moves only then, so the actor has read all its socket holds and written every pong it
    /// could.
    async fn delivered(relay: &WebSocketStream<TcpStream>) {
        while queues(relay).1.tx > 0 {
            turn().await;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(queues(relay).0.rx, 0, "an idle actor read all it got");
    }

    /// The bytes on the way from the actor to the relay in the kernel, at most: the send queue of the actor's socket
    /// and the receive queue of the relay's. A byte the relay's socket holds but has not acknowledged yet is in
    /// both, so the sum is over by at most the receive queue, which `SO_RCVBUF` of the relay bounds.
    fn in_kernel(relay: &WebSocketStream<TcpStream>) -> usize {
        let (actor, relay) = queues(relay);
        actor.tx + relay.rx
    }

    /// `SO_RCVBUF` of the relay's socket: what its receive queue holds at most.
    fn relay_receive(relay: &WebSocketStream<TcpStream>) -> usize {
        socket2::SockRef::from(relay.get_ref())
            .recv_buffer_size()
            .unwrap()
    }

    /// Fills the socket buffers of the actor and no more: pings in batches of 64 KiB of pongs, until the kernel
    /// holds less than the pongs sent. The rest waits in the send buffer of the actor: less than one batch and two
    /// relay receive queues (the error of `in_kernel` at both counts), far below its bound. A frame of the actor so
    /// goes in, and its send waits for the kernel.
    async fn fill_kernel(relay: &mut WebSocketStream<TcpStream>) {
        const BATCH: usize = 64 * 1024 / PONG;
        let error = relay_receive(relay);
        delivered(relay).await;
        let before = in_kernel(relay);
        let mut sent = 0;
        while in_kernel(relay) + error - before >= sent {
            for _ in 0..BATCH {
                relay
                    .feed(Message::Ping(PING_PAYLOAD.to_vec().into()))
                    .await
                    .unwrap();
            }
            relay.flush().await.unwrap();
            sent += BATCH * PONG;
            delivered(relay).await;
        }
    }

    /// The socket dropped: the relay reads what reached it, then the end of the stream, and no close frame; the
    /// actor dials again.
    async fn dropped(listener: &TcpListener, mut relay: WebSocketStream<TcpStream>) {
        loop {
            match relay.next().await {
                Some(Ok(Message::Close(f))) => {
                    panic!("a broken socket sends no close frame: {f:?}")
                }
                Some(Ok(_)) => {}
                Some(Err(_)) | None => break,
            }
        }
        let again = tokio::time::timeout(Duration::from_secs(3_600), listener.accept()).await;
        assert!(again.is_ok(), "no second dial");
    }

    /// A relay that stops reading: once the socket buffers are full, a send of the actor waits for space that never
    /// comes. The keepalive ping at 60 s waits at most 10 s; then the session ends `interrupted` at the last frame of
    /// the relay, the socket drops at once, with no close frame, and the actor dials again. Without the limit the
    /// actor waits on that ping forever, and its keepalive never counts the missed pongs.
    #[tokio::test(start_paused = true)]
    async fn send_to_relay_that_stops_reading() {
        let (listener, mut run, mut relay) = deaf_relay(None).await;
        write(&mut relay, r#"["EOSE","live"]"#).await;
        let open = run.open().await;
        assert_eq!(open.method, Method::Live);
        let opened = Instant::now();
        fill_kernel(&mut relay).await;

        let end = run.end().await;
        // The ping at 60 s, then the send limit; the missed pongs would end the socket only at 180 s, and a close
        // frame would wait 1 s more.
        assert_eq!(Instant::now() - opened, Duration::from_secs(60) + SEND_WAIT);
        assert_eq!(end.session, open.session);
        assert_eq!(end.status, Status::Interrupted);
        // The session covers none of the time the send waited.
        assert!(end.ended_ms < run.clock.unix_ms_at(opened + Duration::from_secs(60)));
        dropped(&listener, relay).await;
    }

    /// A relay that floods pings and reads nothing: the actor holds at most the send buffer of unsent pongs
    /// (docs/spec/flow.md#path, step 2: 1 MiB) and drops the rest. When the relay reads again, the pongs it gets
    /// before the next keepalive ping are at most what the kernel held (its own count), plus the send buffer and the
    /// one pong held beside it. The flood is larger, so without the bound every ping gets its pong and the count is
    /// over.
    #[tokio::test(start_paused = true)]
    async fn pongs_to_relay_that_stops_reading_are_bounded() {
        const SEND_BUFFER: usize = 1024 * 1024;
        let (_listener, mut run, mut relay) = deaf_relay(None).await;
        write(&mut relay, r#"["EOSE","live"]"#).await;
        run.open().await;
        let pings = fill(&mut relay).await;
        delivered(&relay).await;
        let kernel = in_kernel(&relay);
        let held = kernel + SEND_BUFFER + PONG;
        assert!(pings * PONG > held, "the flood must pass the bound");

        let mut pongs = 0;
        loop {
            match relay.next().await.unwrap().unwrap() {
                Message::Pong(_) => pongs += 1,
                Message::Ping(_) => break,
                // The live `REQ`, sent before the flood.
                Message::Text(_) => {}
                other => panic!("want a pong or the keepalive ping, got {other:?}"),
            }
        }
        assert!(
            pongs * PONG <= held,
            "{pongs} pongs to {pings} pings: over {held} bytes"
        );
    }

    /// A send that does not fit in the send buffer fails at once and ends the socket: it does not wait for the send
    /// limit. Empty pings after the flood fill the send buffer to less than one empty frame from its bound, so the
    /// keepalive ping at 60 s (an empty frame) cannot go in.
    #[tokio::test(start_paused = true)]
    async fn send_over_the_send_buffer_fails_at_once() {
        const EMPTY_PONG: usize = 2 + 4;
        let (listener, mut run, mut relay) = deaf_relay(None).await;
        write(&mut relay, r#"["EOSE","live"]"#).await;
        let open = run.open().await;
        let opened = Instant::now();
        fill(&mut relay).await;
        // Each empty ping gets an empty pong; it goes in while the room left holds it.
        for _ in 0..PONG.div_ceil(EMPTY_PONG) {
            relay.feed(Message::Ping(Vec::new().into())).await.unwrap();
        }
        relay.flush().await.unwrap();
        delivered(&relay).await;

        let end = run.end().await;
        assert_eq!(Instant::now() - opened, Duration::from_secs(60));
        assert_eq!(
            (end.session, end.status),
            (open.session, Status::Interrupted)
        );
        dropped(&listener, relay).await;
    }

    /// The message that an `EOSE` makes, the `CLOSE` of the recovery: when the relay does not take it within the send
    /// limit, the socket ends at that limit and does not wait for the next ping time.
    #[tokio::test(start_paused = true)]
    async fn request_after_eose_to_relay_that_stops_reading() {
        let (listener, mut run, mut relay) = deaf_relay(Some(BASE_MS - 3_600_000)).await;
        let gap = run.open().await;
        assert_eq!(gap.method, Method::Req);
        write(&mut relay, r#"["EOSE","live"]"#).await;
        let live = run.open().await;
        assert_eq!(live.method, Method::Live);
        fill_kernel(&mut relay).await;
        write(&mut relay, r#"["EOSE","gap"]"#).await;
        let asked = Instant::now();
        let gap_end = run.end().await;
        assert_eq!(gap_end.session, gap.session);
        let live_end = run.end().await;
        assert_eq!(Instant::now() - asked, SEND_WAIT);
        assert_eq!(
            (live_end.session, live_end.status),
            (live.session, Status::Interrupted)
        );
        assert!(live_end.ended_ms <= run.clock.unix_ms_at(asked));
        dropped(&listener, relay).await;
    }

    /// The history socket has the same send limit. A relay that stops reading during a history request: the `CLOSE`
    /// at the end of the walk waits at most 10 s, then the session ends, the socket drops with no close frame, and the
    /// next request dials again. Without the limit the history queue waits on that `CLOSE` forever and asks nothing
    /// more.
    #[tokio::test(start_paused = true)]
    async fn history_close_to_relay_that_stops_reading() {
        let (listener, mut run, mut live) = deaf_relay(None).await;
        write(&mut live, r#"["EOSE","live"]"#).await;
        assert_eq!(run.open().await.method, Method::Live);
        let to = unix_s(BASE_MS);
        let w = Window {
            t_from: to - 3_600,
            t_to: to,
        };
        run.actor.history(w, Class::Paged, SessionId(101), None);
        let (tcp, _) = listener.accept().await.unwrap();
        let mut relay = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let open = run.open().await;
        assert_eq!(open.session, SessionId(101));
        assert!(read(&mut relay).await.starts_with(r#"["REQ","h1","#));
        fill_kernel(&mut relay).await;
        write(&mut relay, r#"["EOSE","h1"]"#).await;
        // An empty page ends the walk at its spot check; with nothing to test the check passes, then the `CLOSE`.
        let Report::Checkpoint { session, .. } = run.next().await else {
            panic!("want the checkpoint of the empty page");
        };
        run.actor.check(session, Vec::new());
        let asked = Instant::now();
        let end = run.end().await;
        assert_eq!(Instant::now() - asked, SEND_WAIT);
        assert_eq!(end.session, open.session);
        loop {
            match relay.next().await {
                Some(Ok(Message::Close(f))) => {
                    panic!("a broken socket sends no close frame: {f:?}")
                }
                Some(Ok(_)) => {}
                Some(Err(_)) | None => break,
            }
        }

        run.actor.history(w, Class::Paged, SessionId(102), None);
        let (tcp, _) = listener.accept().await.unwrap();
        let mut relay = tokio_tungstenite::accept_async(tcp).await.unwrap();
        assert!(read(&mut relay).await.starts_with(r#"["REQ","h2","#));
    }
}
