//! `net::read_back`: whether a relay still serves one event of this installation. Sources of truth: NIP-01 (`REQ`,
//! `EOSE`, `CLOSED`, addressable events) and NIP-42, written here by hand; docs/spec/census.md#write-probe (the second
//! request 2 s later, the wait for a challenge); the replay relays that serve an event to its author only or send no
//! challenge; the frames on the wire, from a tap in front of the relay or read by a relay that the test plays itself.

// clippy.toml allows these in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

mod read_back {
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::time::Duration;

    use bigbrotr_core::refusal::Refusal;
    use bigbrotr_core::relay_state::CheckReason;
    use bigbrotr_core::sign::{Signer, Template};
    use bigbrotr_core::url::canonical;
    use bigbrotr_core::{Event, EventId, Kind};
    use bigbrotr_net::addr::{self, Table, TokioClock};
    use bigbrotr_net::dial::Guard;
    use bigbrotr_net::metrics::NetMetrics;
    use bigbrotr_net::publish;
    use bigbrotr_net::read_back::{AGAIN, Again, Ask, Found, READ_WAIT, ReadBack};
    use bigbrotr_net::validate::Failure;
    use bigbrotr_replay::{Config, Handle, Hostile, Rate, Server, WriteGate};
    use tokio::time::{Instant, sleep};
    use tokio_tungstenite::tungstenite::Message;

    use super::common::raw::{Conn, Raw, frame};
    use super::common::tap::Tap;
    use super::common::{At, LOOPBACK};

    const SLOT: &str = "nip66-probe:h";

    fn signer() -> Signer {
        Signer::from_secret([5; 32]).unwrap()
    }

    /// The event of `SLOT` at the second `created_at`, signed with the key `secret`.
    fn event(secret: u8, created_at: u64) -> Event {
        let template = Template {
            created_at,
            kind: Kind(30078),
            tags: vec![vec!["d".to_owned(), SLOT.to_owned()]],
            content: "probe".to_owned(),
        };
        let signer = Signer::from_secret([secret; 32]).unwrap();
        signer.sign(template, [0; 32])
    }

    fn probe() -> Event {
        event(5, 1_796_853_600)
    }

    fn failed(reason: CheckReason) -> Found {
        Found::Failed(Failure {
            reason,
            http_status: None,
        })
    }

    /// Reads `id` back from the relay at `at`; the time that the read took, on the clock of the runtime.
    async fn read(
        at: SocketAddr,
        id: EventId,
        again: Again,
        challenge: bool,
    ) -> (ReadBack, Duration) {
        let url = canonical(&format!("ws://relay.test:{}", at.port())).unwrap();
        let table = Table::new(Arc::new(TokioClock::default()), &NetMetrics::default());
        let opened = publish::open(
            &url,
            addr::Kind::Other,
            &Guard::default(),
            &At(LOOPBACK),
            &table,
        )
        .await;
        let ask = Ask {
            id,
            kind: Kind(30078),
            author: signer().public_key(),
            d: SLOT,
            again,
            challenge,
        };
        let from = Instant::now();
        let back = opened
            .unwrap()
            .read_back(&ask, &signer(), &url, &table)
            .await;
        (back, from.elapsed())
    }

    /// One relay that plays `mode` and holds `stored`.
    async fn replay(mode: Option<Hostile>, stored: Option<Event>) -> Handle {
        let relays = usize::from(mode.is_none());
        let net = Server::spawn(Config {
            corpus: Vec::new(),
            relays,
            rate: Rate::off(),
            hostile: mode.into_iter().collect(),
            classes: Vec::new(),
            served_log: None,
        });
        let net = net.await.unwrap();
        if let Some(e) = stored {
            net.publish(0, e);
        }
        net
    }

    /// The types of the frames of the client that crossed the tap.
    fn sent(tap: &Tap) -> Vec<String> {
        let log = tap.log();
        let out = log.iter().filter(|f| f.out);
        out.map(|f| f.head().0.to_owned()).collect()
    }

    // Property: an event that is there is found by its id with one anonymous request. One that is not is asked once
    // more: the id 2 s later, the address at once. Where the relay may answer its author only the address waits for a
    // challenge, 2 s at most: an `AUTH` goes out only after one, and the event is then found. An event that another one
    // replaced is `Other` by its address.
    #[tokio::test(start_paused = true)]
    async fn asks_twice_and_waits_two_seconds() {
        let e = probe();
        let silent = |serve| Hostile::NoReadChallenge {
            write: WriteGate::Open,
            serve,
        };
        let none = Duration::ZERO;
        let (id, address) = (Again::Id, Again::Address);
        for (mode, stored, again, challenge, found, frames, waited) in [
            (None, true, id, false, Found::Event, "REQ", none),
            (None, false, id, false, Found::Nothing, "REQ REQ", AGAIN),
            (None, false, address, false, Found::Nothing, "REQ REQ", none),
            (
                Some(silent(true)),
                true,
                address,
                true,
                Found::Event,
                "REQ",
                none,
            ),
            (
                Some(silent(false)),
                true,
                id,
                true,
                Found::Nothing,
                "REQ REQ",
                AGAIN,
            ),
            (
                Some(silent(false)),
                true,
                address,
                true,
                Found::Nothing,
                "REQ REQ",
                AGAIN,
            ),
            (
                Some(Hostile::AuthorOnly),
                true,
                id,
                true,
                Found::Event,
                "REQ AUTH REQ",
                AGAIN,
            ),
            (
                Some(Hostile::AuthorOnly),
                true,
                address,
                true,
                Found::Event,
                "REQ AUTH REQ",
                none,
            ),
            // A challenge that came is answered on a relay that does not list NIP-42 too.
            (
                Some(Hostile::AuthorOnly),
                true,
                address,
                false,
                Found::Event,
                "REQ AUTH REQ",
                none,
            ),
        ] {
            let case = format!("{mode:?} {again:?} {challenge}");
            let net = replay(mode, stored.then(|| e.clone())).await;
            let tap = Tap::spawn(net.addr(0), None).await;
            let (back, took) = read(tap.addr, e.id, again, challenge).await;
            assert_eq!(back.found, found, "{case}");
            let mut out = sent(&tap);
            out.retain(|kind| kind != "CLOSE");
            assert_eq!(out.join(" "), frames, "{case}");
            let requests = out.iter().filter(|kind| *kind == "REQ").count();
            assert_eq!(usize::try_from(back.requests).unwrap(), requests, "{case}");
            assert!(back.ms.is_some(), "{case}");
            // The answers of a relay on loopback take no time of this clock.
            assert!(
                (waited..waited + Duration::from_millis(500)).contains(&took),
                "{case}: {took:?}"
            );
        }
        let net = replay(None, Some(event(5, 1_796_853_700))).await;
        let (back, _) = read(net.addr(0), e.id, address, false).await;
        assert_eq!(back.found, Found::Other);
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

    async fn serve(conn: &mut Conn, sub: &str, e: &Event) {
        let json = String::from_utf8(e.to_json()).unwrap();
        say(conn, &format!(r#"["EVENT","{sub}",{json}]"#)).await;
    }

    /// Answers the requests of one read-back of `probe()` with `play`, which gets the connection after the first
    /// request.
    async fn against<F: Future<Output = ()> + Send + 'static>(
        again: Again,
        challenge: bool,
        play: impl FnOnce(Conn) -> F,
    ) -> (ReadBack, Duration) {
        let relay = Raw::bind().await;
        let at = relay.addr;
        let reads = tokio::spawn(async move { read(at, probe().id, again, challenge).await });
        let mut conn = relay.accept().await;
        let id = hex::encode(probe().id.0);
        assert_eq!(
            hear(&mut conn).await,
            format!(r#"["REQ","probe-1",{{"ids":["{id}"],"limit":1}}]"#)
        );
        let relay = tokio::spawn(play(conn));
        let back = reads.await.unwrap();
        relay.abort();
        back
    }

    /// The rest of a connection: a relay that stays reads on, so that the client's close gets its answer.
    async fn stay(mut conn: Conn) {
        while conn.next().await.is_some() {}
    }

    const EOSE_1: &str = r#"["EOSE","probe-1"]"#;
    const EOSE_2: &str = r#"["EOSE","probe-2"]"#;

    // Property: only the event itself is an answer. An event of another key, of another `d`, one whose id is not its
    // hash, and one of another subscription count as nothing, and the address asks with the kind, the key and the `d`.
    #[tokio::test(start_paused = true)]
    async fn only_the_event_answers() {
        let (back, _) = against(Again::Address, false, |mut conn| async move {
            let mut forged = event(5, 1_796_853_700);
            forged.id = probe().id;
            forged.id.0[0] ^= 1;
            let mut elsewhere = probe();
            elsewhere.tags[0][1] = "nip66-probe:d".to_owned();
            elsewhere.id = elsewhere.computed_id();
            for e in [event(6, 1_796_853_600), forged.clone(), elsewhere.clone()] {
                serve(&mut conn, "probe-1", &e).await;
            }
            serve(&mut conn, "other", &probe()).await;
            say(&mut conn, r#"["EVENT","probe-1",{"id":1}]"#).await;
            say(&mut conn, EOSE_1).await;
            let want = format!(
                r##"["REQ","probe-2",{{"kinds":[30078],"authors":["{}"],"#d":["{SLOT}"]}}]"##,
                hex::encode(signer().public_key().0)
            );
            let second = loop {
                let text = hear(&mut conn).await;
                if !text.starts_with(r#"["CLOSE""#) {
                    break text;
                }
            };
            assert_eq!(second, want);
            for e in [forged, elsewhere] {
                serve(&mut conn, "probe-2", &e).await;
            }
            say(&mut conn, EOSE_2).await;
            stay(conn).await;
        })
        .await;
        assert_eq!((back.found, back.requests), (Found::Nothing, 2));
    }

    // Property: a relay that gives no answer to a request ends the read with its reason: `CLOSED`, silence after 10 s,
    // an ended socket, and a rate limit, which pauses the host. `CLOSED auth-required:` with no challenge is a failure
    // too: nothing can be signed. An answer that is late, but inside its 10 s, is one.
    #[tokio::test(start_paused = true)]
    async fn a_read_that_fails() {
        for (says, found) in [
            (Some("error: shutting down"), failed(CheckReason::Error)),
            (Some("blocked: go away"), failed(CheckReason::Blocked)),
            (
                Some("auth-required: sign in"),
                failed(CheckReason::AuthRequired),
            ),
            (
                Some("rate-limited: slow down"),
                Found::Refused(Refusal::ClosedRateLimited, None),
            ),
            (None, failed(CheckReason::Protocol)),
        ] {
            let (back, took) = against(Again::Address, false, move |mut conn| async move {
                if let Some(text) = says {
                    say(&mut conn, &format!(r#"["CLOSED","probe-1","{text}"]"#)).await;
                    stay(conn).await;
                }
            })
            .await;
            assert_eq!(back.found, found, "{says:?}");
            assert_eq!(back.requests, 1);
            assert!(took < Duration::from_secs(1), "{says:?}: {took:?}");
        }
        let (back, took) = against(Again::Id, false, stay).await;
        assert_eq!((back.found, back.ms), (failed(CheckReason::Timeout), None));
        assert!(took >= READ_WAIT);

        let (back, _) = against(Again::Id, false, |mut conn| async move {
            sleep(READ_WAIT - Duration::from_secs(1)).await;
            serve(&mut conn, "probe-1", &probe()).await;
            stay(conn).await;
        })
        .await;
        assert_eq!(back.found, Found::Event);
    }

    // Property: a challenge counts up to 2 s after the answer without the event: one after 1 s gets its `AUTH`, and one
    // after 3 s none. An `AUTH` that the relay refuses ends the read with `auth-required`: no second request goes out.
    #[tokio::test(start_paused = true)]
    async fn a_late_challenge() {
        for (after_s, accepted) in [(1, true), (1, false), (3, true)] {
            let (back, took) = against(Again::Address, true, move |mut conn| async move {
                say(&mut conn, EOSE_1).await;
                sleep(Duration::from_secs(after_s)).await;
                say(&mut conn, r#"["AUTH","c-1"]"#).await;
                loop {
                    let text = hear(&mut conn).await;
                    if let Some(json) = text.strip_prefix(r#"["AUTH","#) {
                        let json = json.strip_suffix(']').unwrap();
                        let auth = bigbrotr_core::parse(json.as_bytes()).unwrap().event;
                        assert_eq!(auth.pubkey, signer().public_key());
                        assert_eq!(after_s, 1, "an AUTH after the wait");
                        let id = hex::encode(auth.id.0);
                        say(&mut conn, &format!(r#"["OK","{id}",{accepted},""]"#)).await;
                    } else if text.starts_with(r#"["REQ","probe-2""#) {
                        assert!(accepted);
                        if after_s == 1 {
                            serve(&mut conn, "probe-2", &probe()).await;
                        }
                        say(&mut conn, EOSE_2).await;
                        break;
                    }
                }
                stay(conn).await;
            })
            .await;
            let (found, requests, waited) = match (after_s, accepted) {
                (1, true) => (Found::Event, 2, Duration::from_secs(1)),
                (1, false) => (failed(CheckReason::AuthRequired), 1, Duration::from_secs(1)),
                _ => (Found::Nothing, 2, AGAIN),
            };
            assert_eq!((back.found, back.requests), (found, requests));
            assert!(
                took >= waited && took < waited + Duration::from_millis(1_500),
                "{took:?}"
            );
        }
    }
}
