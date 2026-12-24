//! `net::publish`: one signed event to one relay, and its one retry after AUTH. Sources of truth: NIP-01 (`EVENT`,
//! `OK`) and NIP-42, written here by hand; the replay relays that refuse a write (`Hostile::WriteAuth`) or take it
//! only after AUTH (`Hostile::NoReadChallenge`), with their own check of each event; the frames on the wire, from a
//! tap in front of the relay or read by a relay that the test plays itself.

// clippy.toml allows these in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

// The tests sit in `mod publish` so that their names are `publish::<name>`, the names of the issue.
mod publish {
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::time::Duration;

    use bigbrotr_core::Event;
    use bigbrotr_core::refusal::{RateWord, Refusal};
    use bigbrotr_core::relay_state::CheckReason;
    use bigbrotr_core::sign::Signer;
    use bigbrotr_core::url::{RelayUrl, canonical};
    use bigbrotr_net::addr::{Kind, Table, TokioClock};
    use bigbrotr_net::auth::OK_WAIT;
    use bigbrotr_net::dial::Guard;
    use bigbrotr_net::metrics::NetMetrics;
    use bigbrotr_net::publish::{self, ACK_WAIT, Ack, Answer, Outgoing, publish};
    use bigbrotr_net::validate::Failure;
    use bigbrotr_replay::{Config, Handle, Hostile, Rate, Server, WriteGate, fixtures};
    use tokio::time::Instant;
    use tokio_tungstenite::tungstenite::Message;

    use super::common::raw::{Conn, Raw, frame};
    use super::common::tap::Tap;
    use super::common::{At, LOOPBACK};

    /// The key of the `AUTH`, not the key of the event: the relay checks each by itself.
    fn signer() -> Signer {
        Signer::from_secret([5; 32]).unwrap()
    }

    fn table() -> Table {
        Table::new(Arc::new(TokioClock::default()), &NetMetrics::default())
    }

    fn on(at: SocketAddr) -> RelayUrl {
        canonical(&format!("ws://relay.test:{}", at.port())).unwrap()
    }

    async fn send(at: SocketAddr, bytes: &[u8], auth: Option<&Signer>, table: &Table) -> Ack {
        let guard = Guard::default();
        publish(&on(at), bytes, auth, &guard, &At(LOOPBACK), table).await
    }

    /// One relay, which plays `mode`.
    async fn replay(mode: Hostile) -> Handle {
        Server::spawn(Config {
            corpus: Vec::new(),
            relays: 0,
            rate: Rate::off(),
            hostile: vec![mode],
            classes: Vec::new(),
            served_log: None,
        })
        .await
        .unwrap()
    }

    fn note() -> Event {
        fixtures::synthetic(1).remove(0)
    }

    fn accepted() -> Answer {
        Answer::Ok {
            accepted: true,
            message: String::new(),
        }
    }

    fn failed(reason: CheckReason) -> Answer {
        Answer::Failed(Failure {
            reason,
            http_status: None,
        })
    }

    fn only(first: Answer) -> Ack {
        Ack {
            first,
            after_auth: None,
        }
    }

    /// Whether `answer` is an `OK false` whose text starts with `auth-required:`.
    fn wants_auth(answer: &Answer) -> bool {
        matches!(answer, Answer::Ok { accepted: false, message } if message.starts_with("auth-required:"))
    }

    /// The types of the text frames that crossed the tap, `true` for those of the client.
    fn wire(tap: &Tap) -> Vec<(bool, String)> {
        let log = tap.log();
        log.iter().map(|f| (f.out, f.head().0.to_owned())).collect()
    }

    fn count(tap: &Tap, kind: &str) -> usize {
        let want = (true, kind.to_owned());
        wire(tap).into_iter().filter(|f| *f == want).count()
    }

    /// A relay that refuses every write with `auth-required:`, after AUTH too (`WriteAuth`): with a signer and a
    /// challenge one `AUTH` and one retry go out, the event the same bytes both times, and `Ack` holds both answers.
    /// Without a signer, and with one on a relay that never challenged, the event goes out once and nothing else does.
    #[tokio::test(start_paused = true)]
    async fn one_retry_after_auth() {
        let json = note().to_json();
        for (challenge, auth, tries) in [
            (true, Some(signer()), 2),
            (true, None, 1),
            (false, Some(signer()), 1),
        ] {
            let net = replay(Hostile::WriteAuth { challenge }).await;
            let tap = Tap::spawn(net.addr(0), None).await;
            let ack = send(tap.addr, &json, auth.as_ref(), &table()).await;
            assert!(wants_auth(&ack.first), "{ack:?}");
            assert_eq!(ack.after_auth.is_some(), tries == 2, "{ack:?}");
            assert!(ack.after_auth.iter().all(wants_auth), "{ack:?}");
            assert_eq!(count(&tap, "EVENT"), tries);
            assert_eq!(count(&tap, "AUTH"), tries - 1);
            let events: Vec<String> = tap
                .log()
                .into_iter()
                .filter(|f| f.out && f.head().0 == "EVENT")
                .map(|f| f.text)
                .collect();
            let want = format!(r#"["EVENT",{}]"#, String::from_utf8(json.clone()).unwrap());
            assert!(events.iter().all(|e| *e == want), "{events:?}");
            assert_eq!(net.counters(0).upgrades.len(), 1, "one connection");
        }
    }

    /// A relay that challenges with the first write and takes the event after AUTH: the retry is accepted, and the
    /// relay serves the event. A relay with open writes takes it at once, with no `AUTH` for a signer that is there.
    #[tokio::test(start_paused = true)]
    async fn relay_takes_the_event() {
        for (write, frames) in [
            (
                WriteGate::AfterAuth,
                &[
                    (true, "EVENT"),
                    (false, "AUTH"),
                    (false, "OK"),
                    (true, "AUTH"),
                    (false, "OK"),
                    (true, "EVENT"),
                    (false, "OK"),
                ][..],
            ),
            (WriteGate::Open, &[(true, "EVENT"), (false, "OK")][..]),
        ] {
            let net = replay(Hostile::NoReadChallenge { write, serve: true }).await;
            let tap = Tap::spawn(net.addr(0), None).await;
            let ack = send(tap.addr, &note().to_json(), Some(&signer()), &table()).await;
            let last = match write {
                WriteGate::AfterAuth => {
                    assert!(wants_auth(&ack.first), "{ack:?}");
                    ack.after_auth.unwrap()
                }
                WriteGate::Open => {
                    assert_eq!(ack.after_auth, None);
                    ack.first
                }
            };
            assert_eq!(last, accepted());
            let got = wire(&tap);
            let got: Vec<(bool, &str)> = got.iter().map(|(o, k)| (*o, k.as_str())).collect();
            assert_eq!(got, frames);
        }
    }

    async fn hear(conn: &mut Conn) -> String {
        loop {
            match conn.next().await.expect("a frame of the client") {
                Message::Text(text) => return text.to_string(),
                Message::Close(_) => panic!("the client closed"),
                _ => {}
            }
        }
    }

    async fn say(conn: &mut Conn, text: &str) {
        conn.send(&frame(true, 1, text.as_bytes())).await;
    }

    /// The `OK` of the event with the id of `e`.
    fn ok(e: &Event, accepted: bool, message: &str) -> String {
        let id = hex::encode(e.id.0);
        format!(r#"["OK","{id}",{accepted},"{message}"]"#)
    }

    /// The event of an `AUTH` frame.
    fn auth_of(text: &str) -> Event {
        let json = text
            .strip_prefix(r#"["AUTH","#)
            .and_then(|t| t.strip_suffix(']'))
            .unwrap_or_else(|| panic!("want an AUTH: {text}"));
        bigbrotr_core::parse(json.as_bytes()).unwrap().event
    }

    /// `publish` of `bytes` to `relay` with a signer, in a task of its own, and the time it took.
    fn start(relay: &Raw, bytes: Vec<u8>) -> tokio::task::JoinHandle<(Ack, Duration)> {
        let at = relay.addr;
        tokio::spawn(async move {
            let from = Instant::now();
            let ack = send(at, &bytes, Some(&signer()), &table()).await;
            (ack, from.elapsed())
        })
    }

    /// The bytes of the caller go out as they are, whitespace and key order too. Only the `OK` of the event is its
    /// answer: an `OK` of another id, a frame of no known shape and a binary message are read past. A refusal that is
    /// not `auth-required:` gets no `AUTH`, with a challenge there: `restricted:` says that the key does not help.
    #[tokio::test(start_paused = true)]
    async fn only_the_ok_of_the_event_answers() {
        let e = note();
        let json = String::from_utf8(e.to_json()).unwrap();
        let spaced = json.replacen('{', "{ ", 1);
        for (accepted, message) in [
            (true, "duplicate: have it"),
            (false, "restricted: members only"),
            (false, "blocked: not here"),
            (false, ""),
        ] {
            let relay = Raw::bind().await;
            let sent = start(&relay, spaced.clone().into_bytes());
            let mut conn = relay.accept().await;
            say(&mut conn, r#"["AUTH","c-1"]"#).await;
            assert_eq!(hear(&mut conn).await, format!(r#"["EVENT",{spaced}]"#));
            let mut other = e.clone();
            other.id.0[31] ^= 1;
            say(&mut conn, &ok(&other, !accepted, "auth-required: other")).await;
            say(&mut conn, r#"["OK"]"#).await;
            conn.send(&frame(true, 2, b"\x00\x01")).await;
            say(&mut conn, &ok(&e, accepted, message)).await;
            let answer = Answer::Ok {
                accepted,
                message: message.to_owned(),
            };
            assert!(matches!(conn.next().await, Some(Message::Close(_))));
            drop(conn);
            assert_eq!(sent.await.unwrap().0, only(answer));
        }
    }

    /// Every way in which the relay leaves an exchange: silence ends the first answer, the `AUTH` and the retry after
    /// their own times; an ended socket ends each at once. `AUTH` not accepted: no retry, and `first` alone.
    #[tokio::test(start_paused = true)]
    async fn relay_goes_silent_or_away() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Step {
            First,
            Auth,
            Retry,
        }
        let e = note();
        for (step, away) in [
            (Step::First, false),
            (Step::First, true),
            (Step::Auth, false),
            (Step::Auth, true),
            (Step::Retry, false),
            (Step::Retry, true),
        ] {
            let case = format!("{step:?} {away}");
            let relay = Raw::bind().await;
            let sent = start(&relay, e.to_json());
            let mut conn = relay.accept().await;
            say(&mut conn, r#"["AUTH","c-1"]"#).await;
            hear(&mut conn).await;
            if step != Step::First {
                say(&mut conn, &ok(&e, false, "auth-required: sign in")).await;
                let auth = auth_of(&hear(&mut conn).await);
                if step == Step::Retry {
                    say(&mut conn, &ok(&auth, true, "")).await;
                    hear(&mut conn).await;
                }
            }
            // A relay that stays reads on, so that the client's close gets its answer.
            if away {
                drop(conn);
            } else {
                tokio::spawn(async move { while conn.next().await.is_some() {} });
            }
            let (ack, took) = sent.await.unwrap();
            let end = failed(if away {
                CheckReason::Protocol
            } else {
                CheckReason::Timeout
            });
            let refused = Answer::Ok {
                accepted: false,
                message: "auth-required: sign in".to_owned(),
            };
            let (want, wait) = match step {
                Step::First => (only(end), ACK_WAIT),
                Step::Auth => (only(refused), OK_WAIT),
                Step::Retry => (
                    Ack {
                        first: refused,
                        after_auth: Some(end),
                    },
                    ACK_WAIT,
                ),
            };
            assert_eq!(ack, want, "{case}");
            assert_eq!(took >= wait, !away, "{case}: {took:?}");
        }
    }

    /// An `OK false` to the `AUTH` ends the exchange: no retry.
    #[tokio::test(start_paused = true)]
    async fn refused_auth_sends_no_retry() {
        let e = note();
        let relay = Raw::bind().await;
        let sent = start(&relay, e.to_json());
        let mut conn = relay.accept().await;
        say(&mut conn, r#"["AUTH","c-1"]"#).await;
        hear(&mut conn).await;
        say(&mut conn, &ok(&e, false, "auth-required: sign in")).await;
        let auth = auth_of(&hear(&mut conn).await);
        assert_eq!(auth.pubkey, signer().public_key());
        say(&mut conn, &ok(&auth, false, "restricted: not a member")).await;
        assert!(matches!(conn.next().await, Some(Message::Close(_))));
        drop(conn);
        assert_eq!(sent.await.unwrap().0.after_auth, None);
    }

    /// Nothing is dialled for what cannot go out: bytes that are no event, an overlay URL, a host whose pause runs. A
    /// refused upgrade and a `NOTICE` of the refused class before the `OK` pause the host as in `validate`, so the
    /// next event of the same table stays here.
    #[tokio::test(start_paused = true)]
    async fn refusals_and_what_stays_here() {
        let json = note().to_json();
        let net = replay(Hostile::Refuse(bigbrotr_replay::Refusal::Upgrade {
            status: 429,
            retry_after_s: Some(120),
            headers: Vec::new(),
        }))
        .await;
        let table = table();
        for bytes in [&b""[..], b"{}", b"[1]", &json[..json.len() - 1], b"\xff"] {
            let ack = send(net.addr(0), bytes, Some(&signer()), &table).await;
            assert_eq!(ack, only(failed(CheckReason::Invalid)));
        }
        let onion = "ws://oxtrdevav64z64yb7x6rjg4ntzqjhedm5b5zjqulugknhzr46ny2qbad.onion";
        let onion = canonical(onion).unwrap();
        let guard = Guard::default();
        let ack = publish(&onion, &json, None, &guard, &At(LOOPBACK), &table).await;
        assert_eq!(ack, only(failed(CheckReason::NotApplicable)));
        assert_eq!(net.counters(0).upgrades.len(), 0, "nothing dialled");

        let ack = send(net.addr(0), &json, Some(&signer()), &table).await;
        assert_eq!(ack, only(Answer::Refused(Refusal::Http(429), Some(120))));
        let pause = table.paused(&on(net.addr(0))).unwrap();
        assert_eq!(pause.wait_s, 120);
        let ack = send(net.addr(0), &json, Some(&signer()), &table).await;
        assert_eq!(ack, only(Answer::Paused(pause)));
        assert_eq!(net.counters(0).upgrades.len(), 1);

        let relay = Raw::bind().await;
        let other = canonical(&format!("ws://other.test:{}", relay.addr.port())).unwrap();
        let sent = {
            let (table, other, json) = (table.clone(), other.clone(), json.clone());
            let guard = Guard::default();
            tokio::spawn(async move {
                publish(&other, &json, None, &guard, &At(LOOPBACK), &table).await
            })
        };
        let mut conn = relay.accept().await;
        hear(&mut conn).await;
        say(&mut conn, r#"["NOTICE","rate limit exceeded"]"#).await;
        assert!(matches!(conn.next().await, Some(Message::Close(_))));
        drop(conn);
        assert_eq!(
            sent.await.unwrap(),
            only(Answer::Refused(Refusal::Notice(RateWord::Rate), None))
        );
        assert!(table.paused(&other).is_some());
    }

    /// Between two events of a batch in these tests.
    const GAP: Duration = Duration::from_millis(100);

    /// Each answer with the place of its event, whether the connection stays, and the time that it took.
    type Sent = (Vec<(usize, Answer)>, bool, Duration);

    /// `Opened::send_all` of `events` to `relay` in a task of its own.
    fn batch(relay: &Raw, events: &[Event], table: Table) -> tokio::task::JoinHandle<Sent> {
        let url = on(relay.addr);
        let events: Vec<Outgoing> = events
            .iter()
            .map(|e| Outgoing::of(&e.to_json()).unwrap())
            .collect();
        tokio::spawn(async move {
            let guard = Guard::default();
            let opened = publish::open(&url, Kind::Live, &guard, &At(LOOPBACK), &table);
            let mut opened = opened.await.unwrap();
            let from = Instant::now();
            let mut answers = Vec::new();
            let mut batch = opened.send_all(&events, GAP, &url, &table);
            while let Some(answer) = batch.next().await {
                answers.push(answer);
            }
            (answers, batch.stays(), from.elapsed())
        })
    }

    /// Property: the events of a batch go out in their order on one connection, one each `GAP` whether the relay has
    /// answered or not, each once; an `OK` counts for the event of its id in any order, and one with no `OK` ends with
    /// its own `timeout`. The connection stays open. Source of truth: NIP-01 (`OK` names the id); the frames that the
    /// relay of the test reads; docs/spec/nip66.md#own-events (at most 10 a second to one relay).
    #[tokio::test(start_paused = true)]
    async fn batch_answers_by_id() {
        let events = fixtures::synthetic(4);
        let relay = Raw::bind().await;
        let sent = batch(&relay, &events, table());
        let mut conn = relay.accept().await;
        for e in &events {
            let json = String::from_utf8(e.to_json()).unwrap();
            assert_eq!(hear(&mut conn).await, format!(r#"["EVENT",{json}]"#));
        }
        say(&mut conn, &ok(&events[2], false, "blocked: not here")).await;
        say(&mut conn, r#"["AUTH","c-1"]"#).await;
        say(&mut conn, &ok(&events[0], true, "")).await;
        say(&mut conn, &ok(&events[3], true, "")).await;
        let (answers, more, took) = sent.await.unwrap();
        let refused = Answer::Ok {
            accepted: false,
            message: "blocked: not here".to_owned(),
        };
        let silent = failed(CheckReason::Timeout);
        let want = [(2, refused), (0, accepted()), (3, accepted()), (1, silent)];
        assert_eq!(answers, want);
        assert!(more);
        assert!(took >= 2 * GAP + ACK_WAIT, "{took:?}");
    }

    /// Property: a relay that asks to slow down gets no more of the batch: after an `OK false` with `rate-limited:` the
    /// events that are out still get their answer and the connection stays; a `NOTICE` of the refused class and an
    /// ended socket answer every event that is out and end the connection, and the `NOTICE` pauses the host. The
    /// events that did not go out have no answer. Source of truth: docs/spec/nip66.md#own-events,
    /// docs/spec/census.md#refused, and the frames read here.
    #[tokio::test(start_paused = true)]
    async fn batch_ends_with_the_relay() {
        let events = fixtures::synthetic(4);
        for how in ["OK", "NOTICE", "gone"] {
            let relay = Raw::bind().await;
            let table = table();
            let sent = batch(&relay, &events, table.clone());
            let mut conn = relay.accept().await;
            for _ in 0..2 {
                hear(&mut conn).await;
            }
            match how {
                "OK" => {
                    say(&mut conn, &ok(&events[1], false, "rate-limited: slow down")).await;
                    say(&mut conn, &ok(&events[0], true, "")).await;
                }
                "NOTICE" => say(&mut conn, r#"["NOTICE","rate limited: slow down"]"#).await,
                _ => drop(conn),
            }
            let (answers, more, _) = sent.await.unwrap();
            let places: Vec<usize> = answers.iter().map(|(i, _)| *i).collect();
            let (want, last) = match how {
                "OK" => ([1, 0], accepted()),
                "NOTICE" => (
                    [0, 1],
                    Answer::Refused(Refusal::Notice(RateWord::Rate), None),
                ),
                _ => ([0, 1], failed(CheckReason::Protocol)),
            };
            assert_eq!(places, want, "{how}");
            assert_eq!(answers[1].1, last, "{how}");
            assert_eq!(more, how == "OK");
            assert_eq!(table.paused(&on(relay.addr)).is_some(), how == "NOTICE");
        }
    }

    /// Property: `ended` answers the pings of the relay while it waits, and ends with the connection, not before.
    #[tokio::test(start_paused = true)]
    async fn waits_for_the_end() {
        let relay = Raw::bind().await;
        let (url, table) = (on(relay.addr), table());
        let line = tokio::spawn(async move {
            let guard = Guard::default();
            let opened = publish::open(&url, Kind::Live, &guard, &At(LOOPBACK), &table);
            opened.await.unwrap().ended().await;
        });
        let mut conn = relay.accept().await;
        conn.send(&frame(true, 9, b"a")).await;
        let pong = conn.next().await;
        assert!(
            matches!(&pong, Some(Message::Pong(p)) if p[..] == *b"a"),
            "{pong:?}"
        );
        assert!(!line.is_finished());
        drop(conn);
        line.await.unwrap();
    }
}
