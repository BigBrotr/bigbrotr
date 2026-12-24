//! Steps 1 to 3 of the validation of a candidate. Sources of truth: the steps of docs/spec/census.md#candidates and
//! the timeouts of docs/spec/census.md#checks, written down here by hand; replay relays and loopback listeners whose
//! every byte the test chooses; the request counts of the replay relay; the signatures of the test keys
//! (`fixtures`), and one byte changed in a signature for a forged event.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

// The tests sit in `mod validate` so that their names are `validate::<name>`, the names of the issue.
mod validate {
    use std::net::{IpAddr, SocketAddr};
    use std::sync::Arc;
    use std::time::Duration;

    use bigbrotr_core::refusal::{Pause, RateWord, Refusal};
    use bigbrotr_core::relay_state::CheckReason;
    use bigbrotr_core::url::{RelayUrl, canonical};
    use bigbrotr_net::addr::{Kind, OTHER_SOCKETS, Table, TokioClock};
    use bigbrotr_net::dial::{Dns, Guard, Resolve};
    use bigbrotr_net::metrics::NetMetrics;
    use bigbrotr_net::validate::{Failure, READ_TIMEOUT, SUB, Validation, attempt};
    use bigbrotr_replay::{Config, Hostile, Rate, fixtures};
    use futures_util::{SinkExt, StreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::time::Instant;
    use tokio_tungstenite::tungstenite::Message;

    use super::common;
    use super::common::raw::{Raw, frame};
    use super::common::{At, LOOPBACK};

    fn table() -> Table {
        Table::new(Arc::new(TokioClock::default()), &NetMetrics::default())
    }

    fn url(s: &str) -> RelayUrl {
        canonical(s).unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    fn on(at: SocketAddr) -> RelayUrl {
        url(&format!("ws://relay.test:{}", at.port()))
    }

    async fn validate(at: SocketAddr) -> Validation {
        attempt(&on(at), &Guard::default(), &At(LOOPBACK), &table()).await
    }

    fn fail(reason: CheckReason) -> Validation {
        Validation::Fail(Failure {
            reason,
            http_status: None,
        })
    }

    fn http(status: u16) -> Validation {
        Validation::Fail(Failure {
            reason: CheckReason::Http,
            http_status: Some(status),
        })
    }

    async fn replay(
        corpus: Vec<bigbrotr_core::Event>,
        hostile: Vec<Hostile>,
    ) -> bigbrotr_replay::Handle {
        bigbrotr_replay::Server::spawn(Config {
            corpus,
            relays: 1,
            rate: Rate::off(),
            hostile,
            classes: Vec::new(),
            served_log: None,
        })
        .await
        .unwrap()
    }

    /// The `REQ` of step 2, as the relay must read it.
    const REQ: &str = r#"["REQ","validate",{"kinds":[0,1,3,10002],"limit":1}]"#;

    /// A loopback relay that reads the `REQ` of step 2 and answers it with `frames`, then holds the socket open
    /// until the client closes it.
    async fn answers(raw: &Raw, frames: &[String]) {
        let mut conn = raw.accept().await;
        let Some(Message::Text(req)) = conn.next().await else {
            panic!("want the REQ of step 2");
        };
        assert_eq!(req.as_str(), REQ);
        for f in frames {
            conn.send(&frame(true, 1, f.as_bytes())).await;
        }
        while conn.next().await.is_some() {}
    }

    /// Validates against a loopback relay that answers `frames`.
    async fn against(frames: &[String]) -> Validation {
        let raw = Raw::bind().await;
        let (got, ()) = tokio::join!(validate(raw.addr), answers(&raw, frames));
        got
    }

    /// `["EVENT","<sub>",<event>]` of a signed event of the test keys, with its signature cut in one byte when
    /// `forged`.
    fn event(sub: &str, forged: bool) -> String {
        let mut e = fixtures::synthetic(1).remove(0);
        if forged {
            e.sig[0] ^= 1;
        }
        format!(
            r#"["EVENT","{sub}",{}]"#,
            String::from_utf8(e.to_json()).unwrap()
        )
    }

    fn texts(frames: &[&str]) -> Vec<String> {
        frames.iter().map(|f| (*f).to_owned()).collect()
    }

    /// Property: the answers of step 2 that prove a relay pass, the ones that do not fail with the reason of
    /// docs/spec/census.md#check-result, and a refusal is neither (docs/spec/census.md#candidates):
    /// - a replay relay that holds events (a matching `EVENT`, then `EOSE`), one that holds none (`EOSE` alone),
    ///   `CLOSED auth-required:` and an `AUTH` challenge pass;
    /// - a `NOTICE` alone fails `protocol` at the end of the read timeout; one forged `EVENT` fails `protocol`, also
    ///   after a valid copy of it; 101 with no answer fails `timeout` at the read timeout;
    /// - HTTP 429 with `Retry-After: 120` is `Refused` with 120, and pauses the host; `CLOSED rate-limited:` and a
    ///   `NOTICE` about the rate are `Refused` too.
    #[tokio::test(start_paused = true)]
    async fn steps() {
        let corpus = fixtures::synthetic(3);
        let net = replay(
            corpus.clone(),
            vec![
                Hostile::EmptyAnswer,
                Hostile::ForgedCopy,
                Hostile::Refuse(bigbrotr_replay::Refusal::Upgrade {
                    status: 429,
                    retry_after_s: Some(120),
                    headers: Vec::new(),
                }),
                Hostile::Refuse(bigbrotr_replay::Refusal::RateLimited { per_minute: 0 }),
                Hostile::Refuse(bigbrotr_replay::Refusal::Notice(
                    bigbrotr_replay::RATE_NOTICE,
                )),
            ],
        )
        .await;
        // A relay with events: one `EVENT` of the subscription, the newest, then `EOSE`.
        assert_eq!(validate(net.addr(0)).await, Validation::Pass);
        let reqs = net.counters(0).reqs;
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].sub, SUB);
        assert_eq!(reqs[0].filters.len(), 1);
        assert_eq!(reqs[0].filters[0].limit, Some(1));
        assert_eq!(validate(net.addr(1)).await, Validation::Pass, "EOSE alone");
        assert_eq!(
            validate(net.addr(2)).await,
            fail(CheckReason::Protocol),
            "a valid copy, then a forged one"
        );

        // 429 with Retry-After: refused with the relay's own wait, and the host pauses for it.
        let refusing = on(net.addr(3));
        let table = table();
        assert_eq!(
            attempt(&refusing, &Guard::default(), &At(LOOPBACK), &table).await,
            Validation::Refused(Refusal::Http(429), Some(120))
        );
        assert_eq!(table.paused(&refusing).map(|p| p.wait_s), Some(120));
        assert_eq!(
            net.counters(3).reqs.len(),
            0,
            "no REQ after a refused upgrade"
        );
        assert_eq!(
            validate(net.addr(4)).await,
            Validation::Refused(Refusal::ClosedRateLimited, None)
        );
        assert_eq!(
            validate(net.addr(5)).await,
            Validation::Refused(Refusal::Notice(RateWord::Rate), None)
        );

        assert_eq!(
            against(&texts(&[
                r#"["CLOSED","validate","auth-required: members only"]"#
            ]))
            .await,
            Validation::Pass
        );
        assert_eq!(
            against(&texts(&[r#"["AUTH","challenge-1"]"#])).await,
            Validation::Pass
        );
        assert_eq!(
            against(&[event(SUB, true)]).await,
            fail(CheckReason::Protocol)
        );
        // A forged event of another subscription is a forged event received too.
        assert_eq!(
            against(&[event("other", true), r#"["EOSE","validate"]"#.to_owned()]).await,
            fail(CheckReason::Protocol)
        );

        // The two that wait for the read timeout: it is 10 s from the REQ (docs/spec/census.md#checks).
        assert_eq!(READ_TIMEOUT, Duration::from_secs(10));
        let start = Instant::now();
        assert_eq!(
            against(&texts(&[r#"["NOTICE","welcome"]"#])).await,
            fail(CheckReason::Protocol)
        );
        assert_eq!(start.elapsed(), READ_TIMEOUT);
        let start = Instant::now();
        assert_eq!(against(&[]).await, fail(CheckReason::Timeout));
        assert_eq!(start.elapsed(), READ_TIMEOUT);
    }

    /// Property: a resolver that never answers is a fault of this host and says nothing of the name: the attempt ends
    /// at the open timeout with `monitor`, which the caller does not count. Source of truth:
    /// docs/spec/census.md#validation ("When the resolver of this host gives no answer"), #checks (clearnet 10 s), on
    /// the paused clock.
    #[tokio::test(start_paused = true)]
    async fn silent_resolver_is_no_failure() {
        struct Silent;
        impl Resolve for Silent {
            async fn lookup(&self, _host: &str) -> Result<Vec<IpAddr>, Dns> {
                std::future::pending().await
            }
        }
        let start = Instant::now();
        let relay = url("wss://relay.example.com");
        let got = attempt(&relay, &Guard::default(), &Silent, &table()).await;
        assert_eq!(got, fail(CheckReason::Monitor));
        assert_eq!(start.elapsed(), Duration::from_secs(10));
    }

    /// Property: an answer that only looks like one of a relay never passes:
    /// - an HTTP server that answers the upgrade with 200 and a NIP-11 document fails `http` 200;
    /// - a redirect to a private address fails `http` 301 and is not followed; a name whose address is private
    ///   fails `blocked-address` before any connection;
    /// - a WebSocket echo, which sends back the `REQ`, fails `timeout`; `EOSE` and `CLOSED` of another subscription
    ///   are no answer either; a frame that is no NIP-01 message, a `CLOSED` with no message, and a socket that ends
    ///   with no answer fail `protocol`; a `CLOSED` with no message after a valid `EVENT` or an `AUTH` challenge
    ///   passes, as docs/spec/census.md#candidates asks only one answer and no forged event;
    /// - a relay that answers with messages of every reject reason fails `protocol`;
    /// - an `EVENT` over the message limit is read past: with its `EOSE` after it the relay passes;
    /// - an upgrade answer with a head of 1 MiB fails `protocol`; an overlay URL is `not-applicable`, never dialled.
    #[tokio::test(start_paused = true)]
    async fn hostile_answers() {
        let nip11 = r#"{"name":"relay","supported_nips":[1,11,42,77]}"#;
        assert_eq!(
            http_answer(format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/nostr+json\r\nContent-Length: {}\r\n\r\n{nip11}",
                nip11.len()
            ))
            .await,
            http(200)
        );
        assert_eq!(
            http_answer(
                "HTTP/1.1 301 Moved Permanently\r\nLocation: ws://10.0.0.1/\r\nContent-Length: 0\r\n\r\n"
                    .to_owned()
            )
            .await,
            http(301)
        );
        // A head of 1 MiB: tungstenite refuses a head that long, and the read stops there.
        let long = format!(
            "HTTP/1.1 101 Switching Protocols\r\nX-Pad: {}\r\n\r\n",
            "a".repeat(1 << 20)
        );
        assert_eq!(http_answer(long).await, fail(CheckReason::Protocol));
        let private = attempt(
            &url("ws://private.test:7777"),
            &Guard::default(),
            &At("10.0.0.1".parse().unwrap()),
            &table(),
        )
        .await;
        assert_eq!(private, fail(CheckReason::BlockedAddress));
        let onion = "ws://oxtrdevav64z64yb7x6rjg4ntzqjhedm5b5zjqulugknhzr46ny2qbad.onion";
        assert_eq!(
            attempt(&url(onion), &Guard::default(), &At(LOOPBACK), &table()).await,
            fail(CheckReason::NotApplicable)
        );

        // The echo: start and end on the paused clock are one read timeout apart.
        let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = echo.local_addr().unwrap();
        let echoing = async {
            let (tcp, _) = echo.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            while let Some(Ok(m)) = ws.next().await {
                if m.is_text() && ws.send(m).await.is_err() {
                    break;
                }
            }
        };
        let start = Instant::now();
        let (got, ()) = tokio::join!(validate(at), echoing);
        assert_eq!(got, fail(CheckReason::Timeout));
        assert_eq!(start.elapsed(), READ_TIMEOUT);

        assert_eq!(
            against(&texts(&[
                r#"["EOSE","other"]"#,
                r#"["CLOSED","other","error: no"]"#
            ]))
            .await,
            fail(CheckReason::Timeout)
        );
        assert_eq!(
            against(&texts(&["hello"])).await,
            fail(CheckReason::Protocol)
        );
        assert_eq!(
            against(&texts(&[r#"["CLOSED","validate",""]"#])).await,
            fail(CheckReason::Protocol)
        );
        // After an answer, a CLOSED of the subscription ends the read, with a message or none.
        let closed = r#"["CLOSED","validate",""]"#.to_owned();
        let auth = r#"["AUTH","c"]"#.to_owned();
        assert_eq!(
            against(&[event(SUB, false), closed.clone()]).await,
            Validation::Pass
        );
        assert_eq!(against(&[auth, closed]).await, Validation::Pass);
        assert_eq!(
            against(&[
                event(SUB, false),
                r#"["CLOSED","validate","error: shutting down"]"#.to_owned()
            ])
            .await,
            Validation::Pass
        );
        // A socket that ends after the REQ, with no answer.
        let raw = Raw::bind().await;
        let hang_up = async {
            let mut conn = raw.accept().await;
            assert!(matches!(conn.next().await, Some(Message::Text(_))));
        };
        let (got, ()) = tokio::join!(validate(raw.addr), hang_up);
        assert_eq!(got, fail(CheckReason::Protocol));

        let net = replay(
            fixtures::synthetic(2),
            vec![Hostile::Malformed, Hostile::Huge { bytes: 1 << 20 }],
        )
        .await;
        assert_eq!(validate(net.addr(1)).await, fail(CheckReason::Protocol));
        assert_eq!(validate(net.addr(2)).await, Validation::Pass);
    }

    /// A loopback server that reads one request head and writes `answer`.
    async fn http_answer(answer: String) -> Validation {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let serve = async {
            let (mut tcp, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(tcp.read_u8().await.unwrap());
            }
            // The client may close before it read the whole answer.
            let _ = tcp.write_all(answer.as_bytes()).await;
            let _ = tcp.shutdown().await;
        };
        let (got, ()) = tokio::join!(validate(at), serve);
        got
    }

    /// Property: on `wss` the steps run over TLS with the roots of the guard: a relay behind a trusted certificate
    /// passes, one behind an expired certificate fails `tls`. Source of truth: the test certificates of
    /// tests/data/tls.
    #[tokio::test]
    async fn over_tls() {
        let net = replay(fixtures::synthetic(1), Vec::new()).await;
        let guard = Guard::default().with_roots(common::tls::roots());
        for (cert, want) in [
            (common::tls::LEAF, Validation::Pass),
            (common::tls::EXPIRED, fail(CheckReason::Tls)),
        ] {
            let front = common::tls::Front::spawn(cert, net.addr(0)).await.unwrap();
            let relay = url(&format!("wss://relay.test:{}", front.addr.port()));
            assert_eq!(attempt(&relay, &guard, &At(LOOPBACK), &table()).await, want);
        }
    }

    /// Property: two validations of one relay at once are two connections, each with its own `REQ`, and both pass;
    /// two at once that are both refused make one pause of the host, not a doubled one (the second refusal answers a
    /// request sent before the pause, `Table::refused`). Source of truth: the upgrade and `REQ` counts of the replay
    /// relay, and the wait of docs/spec/collect.md#backoff: `Retry-After: 120` gives a pause of 120 s, the next
    /// refusal of a run 240 s.
    #[tokio::test]
    async fn two_at_once() {
        let net = replay(
            fixtures::synthetic(2),
            vec![Hostile::Refuse(bigbrotr_replay::Refusal::Upgrade {
                status: 429,
                retry_after_s: Some(120),
                headers: Vec::new(),
            })],
        )
        .await;
        let table = table();
        let (guard, at) = (Guard::default(), At(LOOPBACK));
        let relay = on(net.addr(0));
        let (a, b) = tokio::join!(
            attempt(&relay, &guard, &at, &table),
            attempt(&relay, &guard, &at, &table)
        );
        assert_eq!((a, b), (Validation::Pass, Validation::Pass));
        let counters = net.counters(0);
        assert_eq!(counters.upgrades.len(), 2);
        assert_eq!(counters.reqs.len(), 2);

        let refusing = on(net.addr(1));
        let (a, b) = tokio::join!(
            attempt(&refusing, &guard, &at, &table),
            attempt(&refusing, &guard, &at, &table)
        );
        let refused = Validation::Refused(Refusal::Http(429), Some(120));
        assert_eq!((a, b), (refused, refused));
        assert_eq!(table.paused(&refusing).map(|p| p.wait_s), Some(120));
        // While the pause runs, a third attempt dials nothing.
        let Validation::Paused(Pause { wait_s, .. }) =
            attempt(&refusing, &guard, &at, &table).await
        else {
            panic!("want the pause of the host");
        };
        assert_eq!(wait_s, 120);
        assert_eq!(net.counters(1).upgrades.len(), 2);
    }

    /// Property: a pause of the host that begins while the dial of an attempt waits for a place of its full address
    /// ends the attempt with that pause, at once and with no connection, as a pause that ran at its start does: the
    /// attempt does not count. Source of truth: the pause that the test sets, the places that it holds
    /// (`OTHER_SOCKETS`), and the upgrade count of the replay relay. The deadline is a hang guard on the paused clock,
    /// shorter than the pause: an attempt that waited for the end of the pause would meet it
    /// (docs/spec/code.md#tests).
    #[tokio::test(start_paused = true)]
    async fn pause_during_the_wait() {
        let net = replay(fixtures::synthetic(1), Vec::new()).await;
        let table = table();
        let places: Vec<_> = (0..OTHER_SOCKETS)
            .map(|_| table.socket(LOOPBACK, Kind::Other).unwrap())
            .collect();
        let relay = on(net.addr(0));
        let waiting = tokio::spawn({
            let (table, relay) = (table.clone(), relay.clone());
            async move { attempt(&relay, &Guard::default(), &At(LOOPBACK), &table).await }
        });
        // On this one-thread runtime each yield runs the attempt once more: it reaches its wait for a place.
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert!(!waiting.is_finished());
        let pause = table.refused(&relay, Refusal::Http(429), Some(120), 0);
        let got = tokio::time::timeout(Duration::from_secs(60), waiting).await;
        assert_eq!(got.unwrap().unwrap(), Validation::Paused(pause));
        assert!(net.counters(0).upgrades.is_empty());
        drop(places);
    }

    /// Property: an attempt dropped in the middle of step 2, its `REQ` sent, before an answer or after a valid
    /// `EVENT` while it reads on, closes its socket and gives back its socket place. Sources of truth: the relay side,
    /// which reads the end of the connection, and the cap of `Kind::Other` places on the address, `OTHER_SOCKETS`,
    /// which all return.
    #[tokio::test]
    async fn cancel_during_read() {
        cancel_after(&[]).await;
        cancel_after(&[event(SUB, false)]).await;
    }

    /// Drops an attempt after the relay read its `REQ` and sent `frames`, with no end of the read.
    async fn cancel_after(frames: &[String]) {
        let raw = Raw::bind().await;
        let table = table();
        let relay = on(raw.addr);
        let (heard, asked) = tokio::sync::oneshot::channel();
        let relay_side = async {
            let mut conn = raw.accept().await;
            let Some(Message::Text(req)) = conn.next().await else {
                panic!("want the REQ of step 2");
            };
            assert_eq!(req.as_str(), REQ);
            for f in frames {
                conn.send(&frame(true, 1, f.as_bytes())).await;
            }
            heard.send(()).unwrap();
            // Returns at the end of the socket: the dropped attempt closed it.
            while conn.next().await.is_some() {}
        };
        let (guard, resolver) = (Guard::default(), At(LOOPBACK));
        let validating = async {
            tokio::select! {
                got = attempt(&relay, &guard, &resolver, &table) => {
                    panic!("the read ended: {got:?}")
                }
                _ = asked => {}
            }
        };
        tokio::join!(validating, relay_side);
        let places: Vec<_> = (0..OTHER_SOCKETS)
            .map(|_| table.socket(LOOPBACK, Kind::Other))
            .collect();
        assert!(places.iter().all(Option::is_some), "a place did not return");
    }
}
