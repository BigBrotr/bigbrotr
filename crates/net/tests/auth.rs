//! NIP-42 AUTH of the actor (docs/spec/collect.md#auth): the answer to a challenge, when it goes out, and what is
//! asked after it. Sources of truth: the message sequence of docs/spec/collect.md#auth and NIP-42, written here by
//! hand; the replay relay, which checks each `AUTH` with code of its own (`Hostile::AuthorOnly`, `Hostile::AuthRead`);
//! the frames on the wire, from a tap in front of it or read by a relay that the test plays itself.

// clippy.toml allows these in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

// The tests sit in `mod auth` so that their names are `auth::<name>`, the names of the issue.
mod auth {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use bigbrotr_core::policy::{KindList, LiveLists};
    use bigbrotr_core::relay_state::CheckReason;
    use bigbrotr_core::session::Status;
    use bigbrotr_core::sign::Signer;
    use bigbrotr_core::url::canonical;
    use bigbrotr_core::verify::admit;
    use bigbrotr_core::{Access, Class, Event, Kind, KindPolicy, Level, Method, SessionId, Window};
    use bigbrotr_net::actor::status::Socket;
    use bigbrotr_net::actor::{
        LiveSub, OwnFault, Report, Retry, SessionEnd, SessionOpen, Stop, Stored,
    };
    use bigbrotr_net::auth::{CHALLENGE_MAX, Identity, OK_WAIT, event};
    use bigbrotr_replay::fixtures::{
        SYNTHETIC_BASE, keys, received, signed, synthetic, synthetic_at,
    };
    use bigbrotr_replay::{Class as Serves, Config, Hostile};
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::Message;

    use super::common::actor::{
        BASE_MS, Run, config, identity, replay, spawn_auth, spawn_history_auth,
        spawn_history_identity, spawn_listing, spawn_stored, turn, unix_s,
    };
    use super::common::log::Lines;
    use super::common::raw::{Conn, Raw, frame};
    use super::common::tap::{Play, Tap, Up};

    /// The key `[k; 32]`: a test key of `fixtures::keys`, number `k - 1`.
    const KEY: u8 = 3;

    fn signer() -> Signer {
        Signer::from_secret([KEY; 32]).unwrap()
    }

    /// The window that holds every synthetic event.
    const WINDOW: Window = Window {
        t_from: SYNTHETIC_BASE - 10,
        t_to: SYNTHETIC_BASE + 40,
    };

    /// The event of an `AUTH` frame of the actor.
    fn auth_of(text: &str) -> Event {
        let json = text
            .strip_prefix(r#"["AUTH","#)
            .and_then(|t| t.strip_suffix(']'))
            .unwrap_or_else(|| panic!("want an AUTH: {text}"));
        bigbrotr_core::parse(json.as_bytes()).unwrap().event
    }

    fn tag<'e>(e: &'e Event, name: &str) -> &'e str {
        let tags: Vec<_> = e.tags.iter().filter(|t| t[0] == name).collect();
        assert_eq!(tags.len(), 1, "one {name} tag");
        assert_eq!(tags[0].len(), 2);
        &tags[0][1]
    }

    fn ok(auth: &str, accepted: bool, message: &str) -> String {
        let id = hex::encode(auth_of(auth).id.0);
        format!(r#"["OK","{id}",{accepted},"{message}"]"#)
    }

    /// The text frames of the actor of type `kind` on connection `conn` of the tap.
    fn sent(tap: &Tap, conn: usize, kind: &str) -> Vec<String> {
        tap.log()
            .into_iter()
            .filter(|f| f.conn == conn && f.out && f.head().0 == kind)
            .map(|f| f.text)
            .collect()
    }

    /// The next text frame of the actor on a connection that the test plays; its pings are read past. `None`: the
    /// actor ended the socket.
    async fn heard(conn: &mut Conn) -> Option<String> {
        loop {
            match conn.next().await {
                Some(Message::Text(text)) => return Some(text.to_string()),
                Some(Message::Close(_)) | None => return None,
                Some(_) => {}
            }
        }
    }

    async fn hear(conn: &mut Conn) -> String {
        heard(conn).await.expect("a frame of the actor")
    }

    async fn say(conn: &mut Conn, text: &str) {
        conn.send(&frame(true, 1, text.as_bytes())).await;
    }

    async fn say_event(conn: &mut Conn, sub: &str, e: &Event) {
        let json = String::from_utf8(e.to_json()).unwrap();
        say(conn, &format!(r#"["EVENT","{sub}",{json}]"#)).await;
    }

    /// The next report is the copy of `e` by `session`.
    async fn copy(run: &mut Run, e: &Event, session: SessionId) {
        match run.next().await {
            Report::Copy { copy, .. } => {
                assert_eq!((copy.event().id, copy.session()), (e.id, session));
            }
            other => panic!("want a copy, got {other:?}"),
        }
    }

    /// A session of the live socket, as its open row says it; it retries no history session.
    fn is(o: &SessionOpen, method: Method, access: Access) {
        assert_eq!(
            (o.method, o.access, o.retries),
            (method, access, None),
            "{o:?}"
        );
    }

    /// The end of `open` with `status`, with the access of its open row.
    fn ended(e: &SessionEnd, open: &SessionOpen, status: Status) {
        assert_eq!(
            (e.session, e.access, e.method, e.status),
            (open.session, open.access, open.method, status),
            "{e:?}"
        );
    }

    /// The reports of the history session `open`, to its end: the ids of its copies. Its spot checks get no id.
    async fn walked(run: &mut Run, open: &SessionOpen) -> (Vec<[u8; 32]>, SessionEnd) {
        let mut ids = Vec::new();
        loop {
            match run.next().await {
                Report::Copy { copy, .. } => {
                    let of = (copy.session(), copy.access());
                    assert_eq!(of, (open.session, open.access));
                    ids.push(copy.event().id.0);
                }
                Report::Checkpoint { session, .. } => {
                    assert_eq!(session, open.session);
                    run.actor.check(session, Vec::new());
                }
                Report::SessionEnd(end) => return (ids, end),
                other => panic!("want a report of the walk, got {other:?}"),
            }
        }
    }

    /// NIP-42: kind 22242, the tags `relay`, the canonical URL, and `challenge`, as the relay sent it with every
    /// character that JSON escapes, an empty content, the time given. `admit` accepts the event: its id is the hash of
    /// its fields and its signature is of the signer's key. The same arguments give the same event.
    #[test]
    fn event_shape() {
        let url = canonical("WSS://Relay.Example.com:443/inbox/").unwrap();
        for challenge in ["b1d9e7", "", "a\"b\\c\n\u{0}\u{1b}[31m\u{2028}\u{1f600}"] {
            let e = event(challenge, &url, &signer(), 1_796_817_600, [9; 32]);
            assert_eq!(e.kind, Kind(22242));
            assert_eq!(e.created_at, 1_796_817_600);
            assert_eq!(e.content, "");
            assert_eq!(
                e.tags,
                [
                    ["relay", "wss://relay.example.com/inbox"],
                    ["challenge", challenge]
                ]
            );
            let key = keys()[usize::from(KEY) - 1].x_only_public_key().0;
            assert_eq!(e.pubkey.0, key.to_byte_array());
            let admitted = admit(
                &received(e.to_json()).unwrap(),
                &KindPolicy::all(Level::Full),
                512 << 10,
                |_| None,
            );
            assert_eq!(*admitted.unwrap().event(), e);
            assert_eq!(event(challenge, &url, &signer(), 1_796_817_600, [9; 32]), e);
        }
    }

    /// The message sequence of docs/spec/collect.md#auth on an `AuthorOnly` relay, which challenges each connection
    /// first: its challenge alone gets no answer in the 5 s before the `CLOSED`. Then the session ends `refused_auth`,
    /// one `AUTH` by the author's key goes out, and after its `OK` the same `REQ` opens one new session with `access =
    /// auth`, which gets the author's kind 30078.
    #[tokio::test(start_paused = true)]
    async fn answers_only_after_refusal() {
        let net = replay(config(Vec::new(), 0, vec![Hostile::AuthorOnly])).await;
        let refused = AtomicBool::new(false);
        let play = Play {
            up: Box::new(move |text| {
                if refused.swap(true, Ordering::Relaxed) {
                    return Up::Pass(text.to_owned());
                }
                let closed = r#"["CLOSED","live","auth-required: sign in"]"#;
                Up::Later(vec![(Duration::from_secs(5), closed.to_owned())])
            }),
            ..Play::pass()
        };
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_auth(tap.addr, None, Some(signer()));
        let first = run.open().await;
        is(&first, Method::Live, Access::Anon);
        ended(&run.end().await, &first, Status::RefusedAuth);
        let second = run.open().await;
        is(&second, Method::Live, Access::Auth);

        let mut log = tap.log();
        // The two sides of the tap: the first frames of the relay and of the actor cross, in either order.
        log[..2].sort_by_key(|f| f.out);
        let wire: Vec<(bool, &str)> = log.iter().map(|f| (f.out, f.head().0)).collect();
        let want = [
            (false, "AUTH"),
            (true, "REQ"),
            (false, "CLOSED"),
            (true, "AUTH"),
            (false, "OK"),
            (true, "REQ"),
            (false, "EOSE"),
        ];
        assert_eq!(wire, want);
        assert_eq!(log[5].text, log[1].text, "only the refused request");
        let auth = auth_of(&log[3].text);
        assert_eq!(auth.pubkey, signer().public_key());
        assert_eq!(tag(&auth, "relay"), run.url.as_str());
        assert_eq!(tag(&auth, "challenge"), log[0].head().1);
        let at = auth.created_at;
        let from = unix_s(BASE_MS) + 5;
        assert!((from..=unix_s(second.started_ms)).contains(&at), "{at}");

        let private = private(1);
        net.publish(0, private.clone());
        copy(&mut run, &private, second.session).await;
    }

    /// An event of kind 30078 by the signer's key, `n` seconds after the first synthetic event.
    fn private(n: u64) -> Event {
        let key = &keys()[usize::from(KEY) - 1];
        let tags = vec![vec!["d".to_owned(), n.to_string()]];
        signed(key, SYNTHETIC_BASE + n, Kind(30078), tags, String::new())
    }

    /// A relay that serves a live subscription anonymously and later refuses it: the anonymous session gets what the
    /// relay serves to everyone, never the author's event, and no `AUTH` goes out while it runs. After the `CLOSED` and
    /// the `AUTH`, the live `REQ` and the recovery of the gap both go out on the same socket with `access = auth`: the
    /// recovery brings the author's event of before.
    #[tokio::test(start_paused = true)]
    async fn refusal_of_a_session_that_runs() {
        let net = replay(config(Vec::new(), 0, vec![Hostile::AuthorOnly])).await;
        let tap = Tap::spawn(net.addr(0), None).await;
        let mut run = spawn_auth(tap.addr, None, Some(signer()));
        let first = run.open().await;
        is(&first, Method::Live, Access::Anon);
        let plain = synthetic(1).remove(0);
        net.publish(0, private(1));
        net.publish(0, plain.clone());
        copy(&mut run, &plain, first.session).await;
        assert_eq!(sent(&tap, 0, "AUTH").len(), 0);

        net.closed(0, "restricted: members only");
        ended(&run.end().await, &first, Status::RefusedAuth);
        let gap = run.open().await;
        is(&gap, Method::Req, Access::Auth);
        let live = run.open().await;
        is(&live, Method::Live, Access::Auth);
        copy(&mut run, &private(1), gap.session).await;
        copy(&mut run, &plain, gap.session).await;
        let end = run.end().await;
        ended(&end, &gap, Status::Interrupted);
        assert_eq!(end.gap_from_ms, Some(None), "the recovery got its answer");
        assert_eq!(sent(&tap, 0, "AUTH").len(), 1);
        assert_eq!(net.counters(0).upgrades.len(), 1, "on the same socket");
    }

    /// Property: live reads a relay for the readers with no key only while its socket has no login
    /// (docs/spec/collect.md#hourly-window). The same socket reads on with no gap after the `AUTH`, and its status names no
    /// time from then on. Source of truth: the replay relay, which refuses the anonymous session and takes the `AUTH`.
    #[tokio::test(start_paused = true)]
    async fn live_behind_a_login_reads_for_no_one_else() {
        let net = replay(config(Vec::new(), 0, vec![Hostile::AuthorOnly])).await;
        let mut run = spawn_auth(net.addr(0), None, Some(signer()));
        let first = run.open().await;
        is(&first, Method::Live, Access::Anon);
        net.publish(0, synthetic(1).remove(0));
        copy(&mut run, &synthetic(1)[0], first.session).await;
        assert!(run.actor.status().live_since_ms.is_some());

        net.closed(0, "restricted: members only");
        ended(&run.end().await, &first, Status::RefusedAuth);
        let gap = run.open().await;
        is(&gap, Method::Req, Access::Auth);
        let live = run.open().await;
        is(&live, Method::Live, Access::Auth);
        copy(&mut run, &synthetic(1)[0], gap.session).await;
        let end = run.end().await;
        ended(&end, &gap, Status::Interrupted);
        assert_eq!(end.gap_from_ms, Some(None), "the recovery got its answer");
        net.publish(0, private(2));
        copy(&mut run, &private(2), live.session).await;
        assert_eq!(run.actor.status().live_since_ms, None);
    }

    /// A relay for members (`AuthRead`): the window that it refused is walked once more from its top with
    /// `access = auth`, as a session that names the refused one, and covers the whole window with every event. The
    /// authenticated socket ends with the window: the next window asks anonymously again on a new connection, and a
    /// body fetch, which has no session of its own, is refused with no `AUTH`.
    #[tokio::test(start_paused = true)]
    async fn history_window_is_asked_once_more() {
        let corpus = synthetic(30);
        let mut want: Vec<[u8; 32]> = corpus.iter().map(|e| e.id.0).collect();
        want.sort_unstable();
        let net = replay(Config {
            classes: vec![Serves::Paged],
            ..config(corpus, 0, vec![Hostile::AuthRead])
        })
        .await;
        let tap = Tap::spawn(net.addr(0), None).await;
        let mut run = spawn_history_auth(tap.addr, Some(signer()));
        for (conn, asked) in [(0, SessionId(100)), (1, SessionId(101))] {
            run.actor.history(WINDOW, Class::Paged, asked, None);
            let first = run.open().await;
            assert_eq!(
                (first.session, first.access, first.retries),
                (asked, Access::Anon, None)
            );
            let (none, end) = walked(&mut run, &first).await;
            assert_eq!(none.len(), 0);
            ended(&end, &first, Status::RefusedAuth);
            assert!(end.window.is_empty());

            let second = run.open().await;
            assert_eq!(
                (second.access, second.method, second.retries),
                (Access::Auth, Method::Req, Some(asked))
            );
            assert_eq!(second.filter, first.filter);
            let (mut ids, end) = walked(&mut run, &second).await;
            ids.sort_unstable();
            assert_eq!(ids, want);
            ended(&end, &second, Status::Ok);
            assert_eq!(end.window, WINDOW);
            assert_eq!(sent(&tap, conn, "AUTH").len(), 1, "connection {conn}");
        }

        let id = bigbrotr_core::EventId(want[0]);
        run.actor.fetch(vec![id], SessionId(102));
        let Report::Fetched { missed, .. } = run.next().await else {
            panic!("want the end of the fetch");
        };
        assert_eq!(missed, [id]);
        assert_eq!(sent(&tap, 2, "REQ").len(), 1);
        assert_eq!(sent(&tap, 2, "AUTH").len(), 0);
    }

    /// Without a signer an `AuthRead` relay gets no `AUTH`: the live session and the window end `refused_auth`, and
    /// the live socket closes, as a refusal always did.
    #[tokio::test(start_paused = true)]
    async fn no_signer_never_answers() {
        let net = replay(config(Vec::new(), 0, vec![Hostile::AuthRead])).await;
        let tap = Tap::spawn(net.addr(0), None).await;
        let mut run = spawn_auth(tap.addr, None, None);
        let live = run.open().await;
        ended(&run.end().await, &live, Status::RefusedAuth);
        turn().await;
        assert_eq!(run.actor.status().socket, Socket::Probe);
        assert_eq!(net.counters(0).upgrades.len(), 1);

        let mut history = spawn_history_auth(tap.addr, None);
        history
            .actor
            .history(WINDOW, Class::Paged, SessionId(100), None);
        let window = history.open().await;
        ended(&history.end().await, &window, Status::RefusedAuth);
        assert_eq!(history.stop(Stop::Clean).await.len(), 0);
        let auths = |f: &super::common::tap::Frame| f.out && f.head().0 == "AUTH";
        assert_eq!(tap.log().iter().filter(|f| auths(f)).count(), 0);
        let challenged = |f: &super::common::tap::Frame| !f.out && f.head().0 == "AUTH";
        assert_eq!(tap.log().iter().filter(|f| challenged(f)).count(), 2);
    }

    /// What the relay answers to the `AUTH`.
    type AuthAnswer = fn(&str) -> Vec<String>;

    /// An `AUTH` that the relay does not accept re-sends nothing, on either socket: `OK false` ends the wait at once;
    /// silence, an `OK true` of another event and one that is not of its shape end it after `OK_WAIT`. The live socket
    /// closes with the reason of its refusal and no other opens; the history session stays the only one of its window.
    #[tokio::test(start_paused = true)]
    async fn refused_auth_sends_nothing_again() {
        let other = |_: &str| vec![format!(r#"["OK","{}",true,""]"#, "0".repeat(64))];
        let cases: [(AuthAnswer, Duration); 4] = [
            (
                |auth| vec![ok(auth, false, "restricted: not a member")],
                Duration::ZERO,
            ),
            (|_| Vec::new(), OK_WAIT),
            (other, OK_WAIT),
            (
                |auth| vec![ok(auth, true, "").replace("true", r#""true""#)],
                OK_WAIT,
            ),
        ];
        for (case, (answer, wait)) in cases.into_iter().enumerate() {
            let relay = || async move {
                let net = replay(config(synthetic(3), 0, vec![Hostile::AuthRead])).await;
                let play = Play {
                    up: Box::new(move |text| match text.starts_with(r#"["AUTH""#) {
                        true => Up::Later(
                            answer(text)
                                .into_iter()
                                .map(|t| (Duration::ZERO, t))
                                .collect(),
                        ),
                        false => Up::Pass(text.to_owned()),
                    }),
                    ..Play::pass()
                };
                let tap = Tap::play(net.addr(0), play).await;
                (net, tap)
            };
            let (net, tap) = relay().await;
            let mut run = spawn_auth(tap.addr, None, Some(signer()));
            let live = run.open().await;
            let end = run.end().await;
            ended(&end, &live, Status::RefusedAuth);
            // The socket closed at the end of the wait. No other connection follows before a probe
            // (docs/spec/collect.md#backoff, rule 8).
            tokio::time::sleep(wait + Duration::from_secs(1)).await;
            let s = run.actor.status();
            assert_eq!(s.socket, Socket::Probe, "case {case}");
            assert_eq!(
                s.last_error,
                Some(CheckReason::AuthRequired.into()),
                "case {case}"
            );
            assert_eq!(s.auth_required, Some(true), "case {case}");
            tokio::time::sleep(Duration::from_secs(86_400)).await;
            assert_eq!(run.metrics.connections_opened.get(), 1, "case {case}");
            assert_eq!(sent(&tap, 0, "REQ").len(), 1, "case {case}");
            assert_eq!(sent(&tap, 0, "AUTH").len(), 1, "case {case}");
            drop((run, net));

            let (_net, tap) = relay().await;
            let mut run = spawn_history_auth(tap.addr, Some(signer()));
            run.actor
                .history(WINDOW, Class::Paged, SessionId(100), None);
            let window = run.open().await;
            ended(&run.end().await, &window, Status::RefusedAuth);
            // A fetch of nothing asks nothing, and its report comes when the window is done.
            run.actor.fetch(Vec::new(), SessionId(101));
            let next = run.next().await;
            assert!(matches!(next, Report::Fetched { .. }), "{case}: {next:?}");
            assert_eq!(sent(&tap, 0, "REQ").len(), 1, "case {case}");
            assert_eq!(sent(&tap, 0, "AUTH").len(), 1, "case {case}");
        }
    }

    /// The next session that opens, past the evidence of the actor.
    async fn opened(run: &mut Run) -> SessionOpen {
        loop {
            if let Report::SessionOpen(open) = run.next().await {
                return open;
            }
        }
    }

    /// Property: while the clock of the host is off by more than 60 s, a relay that asks for AUTH gets no `AUTH`. Its
    /// live session ends `refused_auth`, with no failure of the relay and no wait for a probe: it gets no connection
    /// more until the clock is right, and then one at once. Its window says that it is asked again (`Retry::Clock`, the
    /// key `retry`). At 60 s off both are answered. A relay that sent no challenge gets no `AUTH` with any clock, so
    /// its refusal is the last word. Source of truth: the frames; `core::sign::may_sign`;
    /// docs/spec/collect.md#own-fault.
    #[tokio::test(start_paused = true)]
    async fn clock_off_signs_nothing() {
        for (offset_s, signs) in [(61, false), (-61, false), (60, true), (-60, true)] {
            let net = replay(config(synthetic(3), 0, vec![Hostile::AuthRead])).await;
            let tap = Tap::spawn(net.addr(0), None).await;
            let key = || Some(identity(signer(), Some(offset_s)));
            let (clock, offset) = tokio::sync::watch::channel(Some(offset_s));
            let live_key = Some(Identity::new(Arc::new(signer()), offset));
            let mut run = spawn_stored(Some(tap.addr), Stored::default(), live_key, None);
            let first = opened(&mut run).await;
            let end = loop {
                if let Report::SessionEnd(end) = run.next().await {
                    break end;
                }
            };
            ended(&end, &first, Status::RefusedAuth);
            let is_kept = |run: &Run| run.actor.own_fault() == Some(OwnFault::Clock);
            if !signs {
                tokio::time::sleep(Duration::from_secs(86_400)).await;
                let frames = [(0, "AUTH"), (1, "REQ")].map(|(c, verb)| sent(&tap, c, verb).len());
                assert_eq!(frames, [0, 0], "{offset_s}");
                let s = run.actor.status();
                assert_eq!((s.socket, s.attempts), (Socket::Backoff, 0));
                assert!(is_kept(&run) && run.actor.is_held(), "{offset_s}");
                clock.send_replace(Some(0));
            }
            let right = tokio::time::Instant::now();
            let next = loop {
                let open = opened(&mut run).await;
                if open.access == Access::Auth {
                    break open;
                }
            };
            is(&next, Method::Live, Access::Auth);
            assert!(right.elapsed() < Duration::from_secs(1), "{offset_s}");
            let auths: usize = (0..3).map(|c| sent(&tap, c, "AUTH").len()).sum();
            assert_eq!(auths, 1, "{offset_s}");
            assert!(!is_kept(&run), "{offset_s}");
            let s = run.actor.status();
            assert_eq!((s.attempts, s.auth_required), (0, None), "{offset_s}");
            run.stop(Stop::Clean).await;

            let tap = Tap::spawn(net.addr(0), None).await;
            let mut run = spawn_history_identity(tap.addr, key());
            let asked = SessionId(100);
            run.actor.history(WINDOW, Class::Paged, asked, None);
            let window = run.open().await;
            let (_, end) = walked(&mut run, &window).await;
            ended(&end, &window, Status::RefusedAuth);
            assert!(end.filter.contains(r#""retry":true"#), "{}", end.filter);
            if signs {
                let next = run.open().await;
                assert_eq!(end.retry, Some(Retry::Auth(next.session)));
                assert_eq!(next.retries, Some(asked));
                let (_, end) = walked(&mut run, &next).await;
                assert_eq!((end.status, end.retry), (Status::Ok, None));
            } else {
                assert_eq!(end.retry, Some(Retry::Clock));
            }
            assert_eq!(sent(&tap, 0, "AUTH").len(), usize::from(signs));
        }

        // It sends no challenge.
        let hostile = Hostile::RefuseOld { before: u64::MAX };
        let net = replay(config(synthetic(3), 0, vec![hostile])).await;
        let mut run = spawn_history_identity(net.addr(0), Some(identity(signer(), Some(61))));
        run.actor
            .history(WINDOW, Class::Paged, SessionId(100), None);
        let window = run.open().await;
        let (_, end) = walked(&mut run, &window).await;
        assert_eq!((end.status, end.retry), (Status::RefusedAuth, None));
        assert!(!end.filter.contains("retry"), "{}", end.filter);
    }

    /// Property: a live `REQ` that the relay took and closes later for AUTH waits for the clock too, and not on the failure
    /// ladder: no connection for a day while the clock is wrong, and one at once when it is right. Source of truth: the
    /// connections that the relay got; docs/spec/collect.md#own-fault.
    #[tokio::test(start_paused = true)]
    async fn a_taken_read_closed_for_auth_waits_for_the_clock() {
        let relay = Raw::bind().await;
        let (clock, offset) = tokio::sync::watch::channel(Some(61));
        let key = Some(Identity::new(Arc::new(signer()), offset));
        let run = spawn_stored(Some(relay.addr), Stored::default(), key, None);
        let mut conn = challenged(&relay, "c").await;
        let req = hear(&mut conn).await;
        let sub = req.split('"').nth(3).unwrap();
        say(&mut conn, &format!(r#"["EOSE","{sub}"]"#)).await;
        tokio::time::sleep(Duration::from_secs(60)).await;
        let closed = format!(r#"["CLOSED","{sub}","auth-required: members"]"#);
        say(&mut conn, &closed).await;
        let next = tokio::time::timeout(Duration::from_secs(86_400), relay.accept()).await;
        assert!(next.is_err(), "a connection while the clock is wrong");
        assert_eq!(run.actor.own_fault(), Some(OwnFault::Clock));
        let s = run.actor.status();
        assert_eq!((s.socket, s.attempts), (Socket::Backoff, 0));
        clock.send_replace(Some(0));
        let next = tokio::time::timeout(Duration::from_secs(1), relay.accept()).await;
        assert!(next.is_ok(), "no connection once the clock is right");
    }

    /// Property: an `OK` that nobody reads, as the credit fell to 0, is no refusal of the key: the probe gives no
    /// result, and the row of the window says that it is asked again. Source of truth: the frames of a relay that takes
    /// the key; docs/spec/collect.md#own-fault.
    #[tokio::test(start_paused = true)]
    async fn an_ok_left_unread_is_no_refusal() {
        for probes in [true, false] {
            let relay = Raw::bind().await;
            let mut run = spawn_history_identity(relay.addr, Some(identity(signer(), None)));
            let probed = probes.then(|| run.actor.probe(Vec::new()));
            if !probes {
                run.actor
                    .history(WINDOW, Class::Paged, SessionId(100), None);
            }
            let mut conn = challenged(&relay, "c").await;
            let req = hear(&mut conn).await;
            let sub = req.split('"').nth(3).unwrap();
            let closed = format!(r#"["CLOSED","{sub}","auth-required: members"]"#);
            say(&mut conn, &closed).await;
            let auth = hear(&mut conn).await;
            run.pool.credit().set(0);
            say(&mut conn, &ok(&auth, true, "")).await;
            if let Some(probed) = probed {
                assert!(probed.await.is_err());
                continue;
            }
            let window = run.open().await;
            let (_, end) = walked(&mut run, &window).await;
            let said = (end.status, end.retry);
            assert_eq!(said, (Status::RefusedAuth, Some(Retry::Unread)));
            assert!(end.filter.contains(r#""retry":true"#), "{}", end.filter);
        }
    }

    /// The next frame of the actor is a `REQ`, refused with a request to log in; the `AUTH` that answers it.
    async fn refused(conn: &mut Conn) -> String {
        let req = hear(conn).await;
        let sub = req.split('"').nth(3).unwrap();
        say(
            conn,
            &format!(r#"["CLOSED","{sub}","auth-required: members"]"#),
        )
        .await;
        hear(conn).await
    }

    /// `relay` serves one old event, on `conn` and on each connection after it, and knows no NIP-77.
    async fn serves(relay: Raw, mut conn: Conn) {
        loop {
            while let Some(text) = heard(&mut conn).await {
                let Some(sub) = text.strip_prefix(r#"["REQ",""#) else {
                    continue;
                };
                let sub = sub.split('"').next().unwrap();
                if !text.contains(r#""limit":0"#) {
                    let old = synthetic_at(1, unix_s(BASE_MS) - 7_200);
                    say_event(&mut conn, sub, &old[0]).await;
                }
                say(&mut conn, &format!(r#"["EOSE","{sub}"]"#)).await;
            }
            conn = relay.accept().await;
        }
    }

    /// Property: a probe whose login ends before its last step leaves nothing of that login behind: the next one asks on a
    /// new socket and finds the class. The first one gives no result as the credit falls to 0 before the `OK`, and as the
    /// relay closes the socket at step 1 behind the login, the class of a step that did not pass. Source of truth: the
    /// connections that the relay got; docs/spec/collect.md#own-fault, #class.
    #[tokio::test(start_paused = true)]
    async fn a_probe_leaves_no_login_behind() {
        for (unread, class) in [(true, None), (false, Some(Class::Live))] {
            let relay = Raw::bind().await;
            let run = spawn_history_identity(relay.addr, Some(identity(signer(), None)));
            let first = run.actor.probe(Vec::new());
            let mut conn = challenged(&relay, "c").await;
            let auth = refused(&mut conn).await;
            if unread {
                run.pool.credit().set(0);
            }
            say(&mut conn, &ok(&auth, true, "")).await;
            if !unread {
                hear(&mut conn).await;
            }
            drop(conn);
            let got = first.await.ok().map(|p| p.probe);
            assert_eq!(got.as_ref().map(|p| p.class), class, "unread {unread}");
            assert!(got.is_none_or(|p| p.auth_required));
            run.pool.credit().set(1 << 30);
            let next = run.actor.probe(Vec::new());
            let conn = tokio::time::timeout(Duration::from_secs(3_600), relay.accept()).await;
            let conn = conn.unwrap_or_else(|_| panic!("unread {unread}: no later connection"));
            tokio::spawn(serves(relay, conn));
            let class = next.await.map(|p| p.probe.class);
            assert_eq!(class.ok(), Some(Class::Paged), "unread {unread}");
        }
    }

    /// Property: a probe behind a login takes one new connection of the budget of its relay, whether the relay takes the key
    /// or answers `OK false`, and one `AUTH`. At its end it gives the place of its socket back, and the next window asks
    /// anonymously first on a new one, with an `AUTH` of its own. Source of truth: the connections and the frames of the
    /// tap; the table that every dial goes through; docs/spec/collect.md#auth, #limits.
    #[tokio::test(start_paused = true)]
    async fn a_probe_behind_a_login_takes_one_connection() {
        for taken in [true, false] {
            let old = synthetic_at(1, unix_s(BASE_MS) - 7_200);
            let net = replay(config(old, 0, vec![Hostile::AuthRead])).await;
            let play = Play {
                up: Box::new(move |text| match text.starts_with(r#"["AUTH""#) {
                    true if !taken => {
                        let no = ok(text, false, "restricted: not a member");
                        Up::Later(vec![(Duration::ZERO, no)])
                    }
                    _ => Up::Pass(text.to_owned()),
                }),
                ..Play::pass()
            };
            let tap = Tap::play(net.addr(0), play).await;
            let mut run = spawn_history_identity(tap.addr, Some(identity(signer(), None)));
            let counted = run.table.new_connections();
            let got = run.actor.probe(Vec::new()).await.unwrap().probe;
            // The relay asks no login for NIP-77, and only a probe that the login lets in leaves that step out.
            let class = if taken { Class::Paged } else { Class::Nip77 };
            assert_eq!((got.class, got.auth_required), (class, true));
            assert_eq!(run.metrics.connections_opened.get(), 1, "taken {taken}");
            assert_eq!(counted.len(), 1, "taken {taken}");
            assert_eq!(sent(&tap, 0, "AUTH").len(), 1, "taken {taken}");

            // A fetch of nothing asks nothing, and its report comes when the probe is done with its socket.
            run.actor.fetch(Vec::new(), SessionId(99));
            let next = run.next().await;
            assert!(matches!(next, Report::Fetched { .. }), "{taken}: {next:?}");
            assert_eq!(run.table.host_sockets(&run.url), 0, "taken {taken}");

            run.actor
                .history(WINDOW, Class::Paged, SessionId(100), None);
            let window = run.open().await;
            assert_eq!(window.access, Access::Anon, "taken {taken}");
            let end = run.end().await;
            ended(&end, &window, Status::RefusedAuth);
            assert_eq!(end.retry.is_some(), taken, "{:?}", end.retry);
            assert_eq!(run.metrics.connections_opened.get(), 2, "taken {taken}");
            assert_eq!(sent(&tap, 1, "AUTH").len(), 1, "taken {taken}");
        }
    }

    /// Property: a login that the relay does not take once ends the window that asked for it and no other. A range of
    /// several months gets `OK false`; the single month after it goes out on a new socket with an `AUTH` of its own, and the
    /// relay, which takes that one, gives the month. Source of truth: the corpus, all in that month; the frames of the
    /// tap; docs/spec/collect.md#auth.
    #[tokio::test(start_paused = true)]
    async fn a_login_refused_once_is_tried_by_the_next_window() {
        // November 2023, which holds every synthetic event, and the range that starts three months before it.
        let month = Window {
            t_from: 1_698_796_800,
            t_to: 1_701_388_800,
        };
        let range = Window {
            t_from: 1_690_848_000,
            ..month
        };
        let corpus = synthetic(3);
        let mut want: Vec<[u8; 32]> = corpus.iter().map(|e| e.id.0).collect();
        want.sort_unstable();
        let net = replay(Config {
            classes: vec![Serves::Paged],
            ..config(corpus, 0, vec![Hostile::AuthRead])
        })
        .await;
        let refused = AtomicBool::new(false);
        let play = Play {
            up: Box::new(move |text| {
                if text.starts_with(r#"["AUTH""#) && !refused.swap(true, Ordering::Relaxed) {
                    let no = ok(text, false, "error: try again later");
                    return Up::Later(vec![(Duration::ZERO, no)]);
                }
                Up::Pass(text.to_owned())
            }),
            ..Play::pass()
        };
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_history_auth(tap.addr, Some(signer()));

        run.actor.history(range, Class::Paged, SessionId(100), None);
        let several = run.open().await;
        let end = run.end().await;
        ended(&end, &several, Status::RefusedAuth);
        assert_eq!(end.retry, None);

        run.actor.history(month, Class::Paged, SessionId(101), None);
        let first = run.open().await;
        is(&first, Method::Req, Access::Anon);
        let end = run.end().await;
        ended(&end, &first, Status::RefusedAuth);
        assert_eq!(sent(&tap, 1, "AUTH").len(), 1, "a login of its own");
        let second = run.open().await;
        assert_eq!(end.retry, Some(Retry::Auth(second.session)));
        assert_eq!(
            (second.access, second.method, second.retries),
            (Access::Auth, Method::Req, Some(first.session))
        );
        let (mut ids, end) = walked(&mut run, &second).await;
        ids.sort_unstable();
        assert_eq!(ids, want);
        ended(&end, &second, Status::Ok);
        assert_eq!(end.window, month);
        assert_eq!(sent(&tap, 0, "AUTH").len(), 1);
    }

    /// Property: what the relay serves to the key only is never an anonymous copy, also after a probe that ended with no
    /// result behind its login (a `CLOSED` with `rate-limited:`): the next window reads anonymously on a socket that sent
    /// no `AUTH`. Source of truth: the frames of each connection; docs/spec/collect.md#auth.
    #[tokio::test(start_paused = true)]
    async fn a_login_of_a_probe_is_not_read_as_anonymous() {
        let relay = Raw::bind().await;
        let mut run = spawn_history_identity(relay.addr, Some(identity(signer(), None)));
        let probe = run.actor.probe(Vec::new());
        let mut conn = challenged(&relay, "c").await;
        let auth = refused(&mut conn).await;
        say(&mut conn, &ok(&auth, true, "")).await;
        // Step 1 behind the login passes, step 3 is too much for the relay.
        for answer in [
            r#"["EOSE","{}"]"#,
            r#"["CLOSED","{}","rate-limited: slow down"]"#,
        ] {
            let req = loop {
                let text = hear(&mut conn).await;
                if text.starts_with(r#"["REQ""#) {
                    break text;
                }
            };
            let sub = req.split('"').nth(3).unwrap();
            say(&mut conn, &answer.replace("{}", sub)).await;
        }
        assert!(probe.await.is_err());
        while run.table.paused(&run.url).is_some() {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        run.actor
            .history(WINDOW, Class::Paged, SessionId(100), None);
        let on_the_login = tokio::time::timeout(Duration::from_secs(5), heard(&mut conn)).await;
        if let Ok(Some(text)) = on_the_login {
            let access = loop {
                if let Report::SessionOpen(open) = run.next().await {
                    break open.access;
                }
            };
            panic!("on the socket of the login, as {access:?}: {text}");
        }
    }

    /// With `auth = "on"` a list of kinds that the relay closes with `auth-required:` goes out once more after an
    /// accepted `AUTH`, and gives way to the next filter on the same socket when the relay does not accept it: by an
    /// `OK false` at once, by silence after `OK_WAIT`. Then the live session is anonymous. Source of truth: the frames;
    /// docs/spec/collect.md#live-filter, #auth.
    #[tokio::test(start_paused = true)]
    async fn unaccepted_auth_gets_the_next_filter() {
        let lists = LiveLists::of(&KindPolicy::new(&[], Level::Full).unwrap(), []).unwrap();
        let asked = |list: &KindList| {
            let kinds: Vec<String> = list.kinds().iter().map(|k| k.0.to_string()).collect();
            format!(
                r#"["REQ","live",{{"kinds":[{}],"limit":0}}]"#,
                kinds.join(",")
            )
        };
        let cases: [(Option<bool>, &KindList, Access); 3] = [
            (Some(true), &lists.known, Access::Auth),
            (Some(false), &lists.public, Access::Anon),
            (None, &lists.public, Access::Anon),
        ];
        for (accepted, next, access) in cases {
            let relay = Raw::bind().await;
            let (_tx, rx) = tokio::sync::watch::channel(Arc::new(lists.clone()));
            let mut run = spawn_listing(relay.addr, Some(signer()), rx);
            let mut conn = challenged(&relay, "c").await;
            assert_eq!(hear(&mut conn).await, asked(&lists.known));
            say(&mut conn, r#"["CLOSED","live","auth-required: kind 4"]"#).await;
            let auth = hear(&mut conn).await;
            if let Some(accepted) = accepted {
                say(&mut conn, &ok(&auth, accepted, "")).await;
            }
            assert_eq!(hear(&mut conn).await, asked(next), "{accepted:?}");
            say(&mut conn, r#"["EOSE","live"]"#).await;
            let open = loop {
                if let Report::SessionOpen(o) = run.next().await
                    && o.filter.contains(r#""start""#)
                {
                    break o;
                }
            };
            assert_eq!(open.access, access, "{accepted:?}");
            assert!(open.filter.contains(next.name()), "{accepted:?}");
        }
    }

    /// A relay that the test plays, with a connection that challenged with `challenge`.
    async fn challenged(relay: &Raw, challenge: &str) -> Conn {
        let mut conn = relay.accept().await;
        say(&mut conn, &format!(r#"["AUTH","{challenge}"]"#)).await;
        conn
    }

    /// The relay serves the live subscription anonymously and refuses the recovery. The `AUTH` holds for the whole
    /// socket, so at its `OK` the anonymous live session ends `ok` and the next one starts at the same instant with
    /// `access = auth`: a copy before it is anonymous, a copy after it is not, and no gap opens. The recovery goes out
    /// once more.
    #[tokio::test(start_paused = true)]
    async fn live_session_changes_access_at_the_ok() {
        let events = synthetic(4);
        let gap_from = BASE_MS - 3_600_000;
        let relay = Raw::bind().await;
        let mut run = spawn_auth(relay.addr, Some(gap_from), Some(signer()));
        let mut conn = challenged(&relay, "c-1").await;
        assert!(hear(&mut conn).await.starts_with(r#"["REQ","live","#));
        let asked = hear(&mut conn).await;
        assert!(asked.starts_with(r#"["REQ","gap","#), "{asked}");
        let gap = run.open().await;
        is(&gap, Method::Req, Access::Anon);
        say(&mut conn, r#"["EOSE","live"]"#).await;
        let live = run.open().await;
        is(&live, Method::Live, Access::Anon);

        say(&mut conn, r#"["CLOSED","gap","auth-required: sign in"]"#).await;
        ended(&run.end().await, &gap, Status::RefusedAuth);
        let auth = hear(&mut conn).await;
        assert_eq!(tag(&auth_of(&auth), "challenge"), "c-1");
        say_event(&mut conn, "live", &events[0]).await;
        copy(&mut run, &events[0], live.session).await;
        say(&mut conn, &ok(&auth, true, "")).await;
        say_event(&mut conn, "live", &events[1]).await;

        let end = run.end().await;
        ended(&end, &live, Status::Ok);
        assert_eq!(
            end.gap_from_ms,
            Some(Some(gap_from)),
            "only the gap of before"
        );
        let next = run.open().await;
        is(&next, Method::Live, Access::Auth);
        assert_eq!(next.started_ms, end.ended_ms);
        let again = hear(&mut conn).await;
        assert!(again.starts_with(r#"["REQ","gap-1","#), "{again}");
        let gap = run.open().await;
        is(&gap, Method::Req, Access::Auth);
        copy(&mut run, &events[1], next.session).await;
        say_event(&mut conn, "gap-1", &events[2]).await;
        copy(&mut run, &events[2], gap.session).await;
        say(&mut conn, r#"["EOSE","gap-1"]"#).await;
        let end = run.end().await;
        ended(&end, &gap, Status::Interrupted);
        assert_eq!(end.gap_from_ms, Some(None));
        assert_eq!(hear(&mut conn).await, r#"["CLOSE","gap-1"]"#);
        let rest = run.stop(Stop::Clean).await;
        let [Report::SessionEnd(end)] = &rest[..] else {
            panic!("want the end of the live session: {rest:?}");
        };
        ended(end, &next, Status::Ok);
    }

    /// The `OK` comes after `OK_WAIT`, on a live socket whose recovery alone was refused: the socket reads on
    /// anonymously until then and sends nothing. A late `OK true` authenticates the connection as one in time does
    /// (NIP-42), so an event after it comes in a live session with `access = auth`, and the recovery is asked once more.
    /// A late `OK false` changes nothing.
    #[tokio::test(start_paused = true)]
    async fn late_ok_authenticates_the_live_socket() {
        let plain = synthetic(1).remove(0);
        for accepted in [true, false] {
            let relay = Raw::bind().await;
            let mut run = spawn_auth(relay.addr, Some(BASE_MS - 3_600_000), Some(signer()));
            let mut conn = challenged(&relay, "c-1").await;
            hear(&mut conn).await;
            hear(&mut conn).await;
            let gap = run.open().await;
            say(&mut conn, r#"["EOSE","live"]"#).await;
            let live = run.open().await;
            is(&live, Method::Live, Access::Anon);
            say(&mut conn, r#"["CLOSED","gap","auth-required: sign in"]"#).await;
            ended(&run.end().await, &gap, Status::RefusedAuth);
            let auth = hear(&mut conn).await;
            let quiet = tokio::time::timeout(OK_WAIT * 2, hear(&mut conn)).await;
            assert!(quiet.is_err(), "{accepted}: {quiet:?}");
            say_event(&mut conn, "live", &plain).await;
            copy(&mut run, &plain, live.session).await;

            say(&mut conn, &ok(&auth, accepted, "")).await;
            say_event(&mut conn, "live", &private(1)).await;
            if !accepted {
                copy(&mut run, &private(1), live.session).await;
                continue;
            }
            ended(&run.end().await, &live, Status::Ok);
            let next = run.open().await;
            is(&next, Method::Live, Access::Auth);
            is(&run.open().await, Method::Req, Access::Auth);
            copy(&mut run, &private(1), next.session).await;
            let again = hear(&mut conn).await;
            assert!(again.starts_with(r#"["REQ","gap-1","#), "{again}");
        }
    }

    /// The relay refuses the live `REQ` and serves the recovery anonymously, still without its `EOSE` when the `OK`
    /// comes: the anonymous recovery ends there, with its `CLOSE`, and the whole gap is asked again with the live `REQ`.
    /// Two refusals on one socket give one `AUTH`: with both refused, both go out once more after it.
    #[tokio::test(start_paused = true)]
    async fn recovery_is_asked_again_at_the_ok() {
        let events = synthetic(2);
        for both in [false, true] {
            let relay = Raw::bind().await;
            let mut run = spawn_auth(relay.addr, Some(BASE_MS - 3_600_000), Some(signer()));
            let mut conn = challenged(&relay, "c-1").await;
            let live_req = hear(&mut conn).await;
            let gap_req = hear(&mut conn).await;
            let gap = run.open().await;
            say(&mut conn, r#"["CLOSED","live","auth-required: sign in"]"#).await;
            let live = run.open().await;
            is(&live, Method::Live, Access::Anon);
            ended(&run.end().await, &live, Status::RefusedAuth);
            let auth = hear(&mut conn).await;
            if both {
                say(&mut conn, r#"["CLOSED","gap","auth-required: sign in"]"#).await;
                ended(&run.end().await, &gap, Status::RefusedAuth);
            } else {
                say_event(&mut conn, "gap", &events[0]).await;
                copy(&mut run, &events[0], gap.session).await;
            }
            say(&mut conn, &ok(&auth, true, "")).await;
            if !both {
                ended(&run.end().await, &gap, Status::Interrupted);
                assert_eq!(hear(&mut conn).await, r#"["CLOSE","gap"]"#);
            }
            assert_eq!(hear(&mut conn).await, live_req);
            let again = hear(&mut conn).await;
            assert!(again.starts_with(r#"["REQ","gap-1","#), "{again}");
            let since = |req: &str| req.split("\"since\":").nth(1).unwrap()[..10].to_owned();
            assert_eq!(since(&again), since(&gap_req), "the whole gap");
            is(&run.open().await, Method::Req, Access::Auth);
            say(&mut conn, r#"["EOSE","live"]"#).await;
            is(&run.open().await, Method::Live, Access::Auth);
        }
    }

    /// The pause limit ended the live session, and the next one waits for the 60 s restart when the recovery is refused:
    /// the copies before the `OK` came to everyone and those after it to the key, so they carry two ids. The first gets
    /// an anonymous row that covers nothing and counts its copy and the `OK`; the second one opens, with
    /// `access = auth`.
    #[tokio::test(start_paused = true)]
    async fn waiting_live_session_gets_a_new_id_at_the_ok() {
        let events = synthetic(2);
        let relay = Raw::bind().await;
        let mut run = spawn_auth(relay.addr, Some(BASE_MS - 3_600_000), Some(signer()));
        let mut conn = challenged(&relay, "c-1").await;
        hear(&mut conn).await;
        hear(&mut conn).await;
        let gap = run.open().await;
        say(&mut conn, r#"["EOSE","live"]"#).await;
        let live = run.open().await;
        run.actor.hold_reads(true);
        ended(&run.end().await, &live, Status::Interrupted);
        run.actor.hold_reads(false);
        say(&mut conn, r#"["CLOSED","gap","auth-required: sign in"]"#).await;
        ended(&run.end().await, &gap, Status::RefusedAuth);
        let auth = hear(&mut conn).await;
        say_event(&mut conn, "live", &events[0]).await;
        say(&mut conn, &ok(&auth, true, "")).await;
        say_event(&mut conn, "live", &events[1]).await;
        let (mut ids, mut accesses) = (Vec::new(), Vec::new());
        let mut waited = Vec::new();
        let opened = loop {
            match run.next().await {
                Report::Copy { copy, .. } => {
                    ids.push((copy.event().id, copy.session()));
                    accesses.push(copy.access());
                }
                Report::SessionOpen(open) if open.access == Access::Anon => waited.push(open),
                Report::SessionEnd(end) if end.access == Access::Anon => {
                    ended(&end, &waited[0], Status::Ok);
                    assert_eq!((end.found, end.messages), (1, 2));
                    assert_eq!(end.started_ms, end.ended_ms);
                }
                Report::SessionOpen(open) if open.method == Method::Live => break open,
                Report::SessionOpen(open) => is(&open, Method::Req, Access::Auth),
                Report::SessionEnd(_) => {}
                other => panic!("{other:?}"),
            }
        };
        let [waited] = waited.as_slice() else {
            panic!("want one row of the session that waited: {waited:?}");
        };
        is(waited, Method::Live, Access::Anon);
        assert_eq!(ids[0].1, waited.session);
        is(&opened, Method::Live, Access::Auth);
        assert_eq!(ids.len(), 2);
        assert_eq!((ids[0].0, ids[1].0), (events[0].id, events[1].id));
        assert_ne!(ids[0].1, opened.session);
        assert_eq!(ids[1].1, opened.session);
        assert_eq!(accesses, [Access::Anon, Access::Auth]);
    }

    /// The authenticated history socket is lost between two pages: the session with `access = auth` ends there and asks
    /// nothing on a new connection, which would read anonymously. The next window does, from its own top.
    #[tokio::test(start_paused = true)]
    async fn lost_authenticated_socket_ends_the_walk() {
        let sub = |text: &str| text.split('"').nth(3).unwrap().to_owned();
        let refuse = r#""auth-required: sign in"]"#;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut run = spawn_history_auth(listener.local_addr().unwrap(), Some(signer()));
        run.actor
            .history(WINDOW, Class::Paged, SessionId(100), None);
        let mut ws = accept(&listener).await;
        ws.send(Message::text(r#"["AUTH","c-1"]"#)).await.unwrap();
        let req = text(&mut ws).await;
        let closed = format!(r#"["CLOSED","{}",{refuse}"#, sub(&req));
        ws.send(Message::text(closed)).await.unwrap();
        let first = run.open().await;
        // The row of the refused session names the next one, so it waits for the `OK`.
        let auth = text(&mut ws).await;
        ws.send(Message::text(ok(&auth, true, ""))).await.unwrap();
        ended(&run.end().await, &first, Status::RefusedAuth);
        let req = sub(&text(&mut ws).await);
        let second = run.open().await;
        assert_eq!(second.access, Access::Auth);
        for e in synthetic(3) {
            let json = String::from_utf8(e.to_json()).unwrap();
            let event = format!(r#"["EVENT","{req}",{json}]"#);
            ws.send(Message::text(event)).await.unwrap();
            copy(&mut run, &e, second.session).await;
        }
        let eose = format!(r#"["EOSE","{req}"]"#);
        ws.send(Message::text(eose)).await.unwrap();
        // The next page would close the subscription first: the send meets the reset of the connection.
        ws.get_ref().set_zero_linger().unwrap();
        drop(ws);
        let end = loop {
            match run.next().await {
                Report::Checkpoint { session, .. } => run.actor.check(session, Vec::new()),
                Report::SessionEnd(end) => break end,
                other => panic!("{other:?}"),
            }
        };
        ended(&end, &second, Status::Interrupted);

        let later = Window {
            t_from: WINDOW.t_from + 1,
            ..WINDOW
        };
        run.actor.history(later, Class::Paged, SessionId(101), None);
        let mut ws = accept(&listener).await;
        let req = text(&mut ws).await;
        assert!(
            req.contains(&format!("\"since\":{},", later.t_from)),
            "{req}"
        );
        assert_eq!(run.open().await.access, Access::Anon);
    }

    async fn accept(listener: &tokio::net::TcpListener) -> WebSocketStream<tokio::net::TcpStream> {
        let (tcp, _) = listener.accept().await.unwrap();
        tcp.set_nodelay(true).unwrap();
        tokio_tungstenite::accept_async(tcp).await.unwrap()
    }

    /// The next text frame of the actor on `ws`.
    async fn text(ws: &mut WebSocketStream<tokio::net::TcpStream>) -> String {
        loop {
            if let Message::Text(text) = ws.next().await.unwrap().unwrap() {
                return text.to_string();
            }
        }
    }

    /// One `AUTH` a socket, never a loop: a relay that takes the `AUTH` and refuses the `REQ` again, with a new
    /// challenge, gets no other one; that session ends `refused_auth` with `access = auth`, and the socket closes. So
    /// does the socket of a relay that refuses with no challenge at all, or with one above `CHALLENGE_MAX`; a challenge
    /// of exactly `CHALLENGE_MAX` bytes is answered, and of two challenges the newest.
    #[tokio::test(start_paused = true)]
    async fn one_auth_a_socket() {
        const REFUSED: &str = r#"["CLOSED","live","restricted: members only"]"#;
        let relay = Raw::bind().await;
        let mut run = spawn_auth(relay.addr, None, Some(signer()));
        let mut conn = challenged(&relay, "old").await;
        say(&mut conn, r#"["AUTH","new"]"#).await;
        let req = hear(&mut conn).await;
        say(&mut conn, REFUSED).await;
        let first = run.open().await;
        ended(&run.end().await, &first, Status::RefusedAuth);
        let auth = hear(&mut conn).await;
        assert_eq!(tag(&auth_of(&auth), "challenge"), "new");
        say(&mut conn, &ok(&auth, true, "")).await;
        assert_eq!(hear(&mut conn).await, req);
        say(&mut conn, r#"["AUTH","third"]"#).await;
        say(&mut conn, REFUSED).await;
        let second = run.open().await;
        is(&second, Method::Live, Access::Auth);
        ended(&run.end().await, &second, Status::RefusedAuth);
        assert_eq!(heard(&mut conn).await, None);
        drop(run);

        let most = "x".repeat(CHALLENGE_MAX);
        let above = "x".repeat(CHALLENGE_MAX + 1);
        for (challenges, answered) in [
            (Vec::new(), None),
            (vec![above.as_str()], None),
            (vec!["short", above.as_str()], None),
            (vec![most.as_str()], Some(most.as_str())),
        ] {
            let relay = Raw::bind().await;
            let mut run = spawn_auth(relay.addr, None, Some(signer()));
            let mut conn = relay.accept().await;
            for challenge in &challenges {
                say(&mut conn, &format!(r#"["AUTH","{challenge}"]"#)).await;
            }
            hear(&mut conn).await;
            say(&mut conn, REFUSED).await;
            let session = run.open().await;
            ended(&run.end().await, &session, Status::RefusedAuth);
            let next = heard(&mut conn).await.map(|text| auth_of(&text));
            assert_eq!(next.as_ref().map(|e| tag(e, "challenge")), answered);
        }
    }

    /// A relay that answers `limit:0` with a page of its store and then refuses the live `REQ` for AUTH: the `REQ` that goes out
    /// once more after `OK true` asks from its own time, so the store does not come again behind AUTH.
    #[tokio::test(start_paused = true)]
    async fn stored_answer_before_the_refusal_comes_once() {
        let relay = Raw::bind().await;
        let mut run = spawn_auth(relay.addr, None, Some(signer()));
        let mut conn = challenged(&relay, "c-1").await;
        assert_eq!(hear(&mut conn).await, r#"["REQ","live",{"limit":0}]"#);
        let page = synthetic_at(200, unix_s(BASE_MS) - 3_600);
        say_event(&mut conn, "live", &page[0]).await;
        let early = run.open().await;
        is(&early, Method::Req, Access::Anon);
        copy(&mut run, &page[0], early.session).await;
        for e in &page[1..] {
            say_event(&mut conn, "live", e).await;
            copy(&mut run, e, early.session).await;
        }
        say(&mut conn, r#"["CLOSED","live","auth-required: sign in"]"#).await;
        let auth = hear(&mut conn).await;
        say(&mut conn, &ok(&auth, true, "")).await;
        let req = hear(&mut conn).await;
        let since = unix_s(run.clock.unix_ms_at(tokio::time::Instant::now()));
        assert_eq!(
            req,
            format!(r#"["REQ","live",{{"since":{since},"limit":0}}]"#)
        );
        say(&mut conn, r#"["EOSE","live"]"#).await;
        loop {
            if let Report::SessionOpen(o) = run.next().await
                && o.filter.contains("start")
            {
                is(&o, Method::Live, Access::Auth);
                break;
            }
        }
    }

    /// Races of the wait for the `OK`. Collect holds the reads (`Handle::hold_reads`): the time in which the socket is
    /// not read is not the relay's, so an `OK` that waited unread for longer than `OK_WAIT` still counts. Collect
    /// closes the live subscription: nothing goes out at the `OK`, and the `REQ` follows when it opens again. A clean
    /// stop ends the actor with no session more.
    #[tokio::test(start_paused = true)]
    async fn collect_acts_while_the_auth_waits() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Act {
            Hold,
            Close,
            Stop,
        }
        for act in [Act::Hold, Act::Close, Act::Stop] {
            let relay = Raw::bind().await;
            let mut run = spawn_auth(relay.addr, None, Some(signer()));
            let mut conn = challenged(&relay, "c-1").await;
            let req = hear(&mut conn).await;
            say(&mut conn, r#"["CLOSED","live","auth-required: sign in"]"#).await;
            let first = run.open().await;
            ended(&run.end().await, &first, Status::RefusedAuth);
            let auth = hear(&mut conn).await;
            match act {
                Act::Hold => run.actor.hold_reads(true),
                Act::Close => run.actor.live(LiveSub::Close),
                Act::Stop => {
                    assert_eq!(run.stop(Stop::Clean).await.len(), 0);
                    continue;
                }
            }
            // The actor sees the wish before the `OK` is on the wire.
            for _ in 0..100 {
                turn().await;
            }
            say(&mut conn, &ok(&auth, true, "")).await;
            let held = OK_WAIT * 3;
            let quiet = tokio::time::timeout(held, hear(&mut conn)).await;
            assert!(quiet.is_err(), "{act:?}: {quiet:?}");
            match act {
                Act::Hold => run.actor.hold_reads(false),
                _ => run.actor.live(LiveSub::Open),
            }
            assert_eq!(hear(&mut conn).await, req, "{act:?}");
            say(&mut conn, r#"["EOSE","live"]"#).await;
            is(&run.open().await, Method::Live, Access::Auth);
        }
    }

    /// No byte of the relay's challenge, of its `CLOSED` or of its `OK`, and no byte of the key, is in an event or a
    /// span of any level, on the live and on the history socket, whether the `AUTH` is accepted or not
    /// (docs/spec/code.md#logs). The markers are made here.
    #[tokio::test(start_paused = true)]
    async fn logs_hold_no_relay_bytes() {
        let lines = Lines::everything();
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        for (accepted, history) in [(true, false), (true, true), (false, false), (false, true)] {
            let play = Play {
                // Every `REQ` is refused after a challenge, and the `AUTH` gets the answer of the case.
                up: Box::new(move |text| {
                    let sub = text.split('"').nth(3).unwrap();
                    let answers = if text.starts_with(r#"["AUTH""#) {
                        vec![ok(text, accepted, "restricted: markok")]
                    } else {
                        vec![
                            r#"["AUTH","markchallenge"]"#.to_owned(),
                            format!(r#"["CLOSED","{sub}","auth-required: markclosed"]"#),
                        ]
                    };
                    Up::Later(answers.into_iter().map(|t| (Duration::ZERO, t)).collect())
                }),
                ..Play::pass()
            };
            let tap = Tap::play(net.addr(0), play).await;
            let mut run = if history {
                let run = spawn_history_auth(tap.addr, Some(signer()));
                run.actor
                    .history(WINDOW, Class::Paged, SessionId(100), None);
                run
            } else {
                spawn_auth(tap.addr, None, Some(signer()))
            };
            for _ in 0..if accepted { 2 } else { 1 } {
                let open = run.open().await;
                ended(&run.end().await, &open, Status::RefusedAuth);
            }
            // What comes after the work of the socket: a fetch of nothing, the wait for a probe.
            if history {
                run.actor.fetch(Vec::new(), SessionId(101));
                run.next().await;
            } else {
                while run.actor.status().socket != Socket::Probe {
                    turn().await;
                }
            }
            assert_eq!(sent(&tap, 0, "AUTH").len(), 1, "{accepted} {history}");
        }
        let text = lines.text();
        assert!(text.contains("session end"), "the text has every level");
        for marker in ["mark", &hex::encode([KEY; 32]), &format!("{:?}", [KEY; 32])] {
            assert!(!text.contains(marker), "{marker}: {text}");
        }
    }
}
