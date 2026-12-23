//! The NIP-11 GET through the dial guard (docs/spec/census.md#dial-guard, step 5; docs/spec/census.md#checks, row
//! `nip11`; docs/spec/security.md#input-limits). Sources of truth: the replay server, which records each HTTP request
//! it reads with its own parser and plays `Rebind`; for an answer that replay does not give (a chunked body, a 3xx
//! with no `Location`, a relay that stops in the middle), a loopback server here whose bytes are written by hand.
//! The redirect rows with `Guard::strict()` are the `dial::vector_nip11_` tests of tests/dial.rs.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

// The tests sit in `mod fetch` so that their names are `fetch::<name>`, the names of the issue.
mod fetch {
    use std::collections::HashMap;
    use std::net::{IpAddr, SocketAddr};
    use std::sync::{Arc, Mutex};

    use bigbrotr_core::refusal::Pause;
    use bigbrotr_core::relay_state::CheckReason;
    use bigbrotr_core::url::{RelayUrl, Special, UrlError, blocked, canonical};
    use bigbrotr_net::USER_AGENT;
    use bigbrotr_net::addr::{NewConnection, Table, TokioClock};
    use bigbrotr_net::dial::{DialError, Dns, Guard, Resolve, Why};
    use bigbrotr_net::fetch::{
        DOCUMENT_MAX, Fail, Fetch, Fetched, HttpUrl, NIP11, NotFollowed, Step, TIMEOUT, TOR_TIMEOUT,
    };
    use bigbrotr_net::metrics::NetMetrics;
    use bigbrotr_net::socks::Proxy as Tor;
    use bigbrotr_replay::{Hostile, Redirect};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc::UnboundedReceiver;
    use tokio::task::JoinHandle;
    use tokio::time::Instant;

    use crate::common::actor::{config, replay};
    use crate::common::socks::Proxy;
    use crate::common::tls::{Front, LEAF, roots};
    use crate::common::{At, LOOPBACK};

    /// A table of answers per host name, in process: query `n` of a host gets its `n`-th answer (the last one again
    /// after the end). It counts the queries.
    #[derive(Default)]
    struct Names {
        answers: HashMap<String, Vec<Vec<IpAddr>>>,
        asked: Mutex<HashMap<String, usize>>,
    }

    impl Names {
        /// Adds the answer of the next query of `host`.
        fn then(mut self, host: &str, answer: &str) -> Self {
            let ip = answer.parse().unwrap();
            self.answers
                .entry(host.to_owned())
                .or_default()
                .push(vec![ip]);
            self
        }

        fn asked(&self, host: &str) -> usize {
            self.asked.lock().unwrap().get(host).copied().unwrap_or(0)
        }
    }

    impl Resolve for Names {
        async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
            let n = {
                let mut asked = self.asked.lock().unwrap();
                let n = asked.entry(host.to_owned()).or_default();
                *n += 1;
                *n
            };
            let answers = self.answers.get(host).ok_or(Dns::NoName)?;
            Ok(answers[(n - 1).min(answers.len() - 1)].clone())
        }
    }

    /// A table of its own, and the new connections that it lets through.
    fn budget() -> (Table, UnboundedReceiver<NewConnection>) {
        let table = Table::new(Arc::new(TokioClock::default()), &NetMetrics::default());
        let counted = table.new_connections();
        (table, counted)
    }

    /// The relays of the new connections that the table let through so far.
    fn counted(rx: &mut UnboundedReceiver<NewConnection>) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(c) = rx.try_recv() {
            out.push(c.relay.as_str().to_owned());
        }
        out
    }

    fn relay(s: &str) -> RelayUrl {
        canonical(s).unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    /// The NIP-11 GET of `relay` with `guard`, `resolver` and `table`, at the limit of a NIP-11 document, with every
    /// redirect that it may follow.
    async fn nip11(
        relay: &RelayUrl,
        guard: &Guard,
        resolver: &impl Resolve,
        table: &Table,
    ) -> Result<Fetched, Fail> {
        let mut get = Fetch::new(HttpUrl::nip11(relay), NIP11, DOCUMENT_MAX);
        loop {
            match get.step(guard, resolver, table).await? {
                Step::Done(got) => return Ok(got),
                Step::Redirect { to, .. } => get = to,
            }
        }
    }

    /// A NIP-11 document whose compact JSON is exactly `len` bytes.
    fn document_of(len: usize) -> String {
        let doc = format!(
            r#"{{"name":"{}"}}"#,
            "x".repeat(len - r#"{"name":""}"#.len())
        );
        assert_eq!(doc.len(), len);
        doc
    }

    /// What the server of a test writes to a request.
    enum Reply {
        /// These bytes, then the socket closes.
        Close(Vec<u8>),
        /// These bytes, then the socket stays open and silent.
        Hold(Vec<u8>),
    }

    /// A plain HTTP server on 127.0.0.1 whose answers are written by hand: each connection reads one request head,
    /// records its target and gets `reply(target)`. It stops when dropped.
    struct Script {
        addr: SocketAddr,
        targets: Arc<Mutex<Vec<String>>>,
        task: JoinHandle<()>,
    }

    impl Drop for Script {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    impl Script {
        async fn spawn(reply: impl Fn(&str) -> Reply + Send + Sync + 'static) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let targets = Arc::new(Mutex::new(Vec::new()));
            let seen = Arc::clone(&targets);
            let task = tokio::spawn(async move {
                let mut held = Vec::new();
                while let Ok((mut socket, _)) = listener.accept().await {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n")
                        && socket.read(&mut byte).await.unwrap_or(0) == 1
                    {
                        head.push(byte[0]);
                    }
                    let head = String::from_utf8(head).unwrap();
                    let target = head.split(' ').nth(1).unwrap_or_default().to_owned();
                    seen.lock().unwrap().push(target.clone());
                    match reply(&target) {
                        Reply::Close(bytes) => {
                            let _ = socket.write_all(&bytes).await;
                        }
                        Reply::Hold(bytes) => {
                            let _ = socket.write_all(&bytes).await;
                            held.push(socket);
                        }
                    }
                }
            });
            Self {
                addr,
                targets,
                task,
            }
        }

        fn targets(&self) -> Vec<String> {
            self.targets.lock().unwrap().clone()
        }
    }

    fn redirect_to(status: u16, location: &str) -> Reply {
        Reply::Close(
            format!("HTTP/1.1 {status} R\r\nlocation: {location}\r\ncontent-length: 0\r\n\r\n")
                .into_bytes(),
        )
    }

    fn ok(body: &str) -> Reply {
        Reply::Close(
            format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            )
            .into_bytes(),
        )
    }

    /// Property: the GET of a relay's NIP-11 goes to its path with `http` for `ws`, carries `Accept`, `Host` and the
    /// `User-Agent` and no other header, gets the document and the headers of the answer, and counts one new
    /// connection of that relay. Source of truth: the request that replay read, and the document that it serves.
    #[tokio::test(start_paused = true)]
    async fn nip11_document_of_a_relay() {
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let doc = r#"{"name":"replay","supported_nips":[1,11]}"#;
        net.set_nip11(0, Some(doc.parse().unwrap()));
        let port = net.addr(0).port();
        let url = relay(&format!("ws://replay.test:{port}/nostr"));
        let (table, mut rx) = budget();

        let got = nip11(&url, &Guard::default(), &At(LOOPBACK), &table)
            .await
            .unwrap();
        assert_eq!(String::from_utf8(got.body).unwrap(), doc);
        assert_eq!(got.headers.get("access-control-allow-origin").unwrap(), "*");
        assert!(got.ms <= u32::try_from(TIMEOUT.as_millis()).unwrap());
        let served = net.counters(0).http;
        assert_eq!(served.len(), 1);
        let get = &served[0];
        assert_eq!((get.method.as_str(), get.path.as_str()), ("GET", "/nostr"));
        assert_eq!(get.header("accept"), Some(NIP11));
        assert_eq!(get.header("user-agent"), Some(USER_AGENT));
        assert_eq!(
            get.header("host"),
            Some(format!("replay.test:{port}").as_str())
        );
        let mut names: Vec<&str> = get.headers.iter().map(|(n, _)| n.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["accept", "host", "user-agent"]);
        assert_eq!(counted(&mut rx), [url.as_str()]);
    }

    /// Property: an empty body and a body of exactly the limit are kept whole; one byte more is `fail`, with no
    /// `Fetched` and so no byte past the limit, whether the answer announces its length or sends chunks with none.
    /// Source of truth: the document lengths, counted here; replay sends `Content-Length`, the server here
    /// `Content-Length: 0` and chunks of 64 KiB.
    #[tokio::test(start_paused = true)]
    async fn body_limit() {
        let net = replay(config(Vec::new(), 2, Vec::new())).await;
        net.set_nip11(0, Some(document_of(DOCUMENT_MAX).parse().unwrap()));
        net.set_nip11(1, Some(document_of(DOCUMENT_MAX + 1).parse().unwrap()));
        let (table, _rx) = budget();
        let at = |i: usize| relay(&format!("ws://replay.test:{}", net.addr(i).port()));

        let whole = nip11(&at(0), &Guard::default(), &At(LOOPBACK), &table)
            .await
            .unwrap();
        assert_eq!(whole.body, document_of(DOCUMENT_MAX).into_bytes());
        let over = nip11(&at(1), &Guard::default(), &At(LOOPBACK), &table).await;
        assert_eq!(over.as_ref().unwrap_err(), &Fail::TooLarge);
        assert_eq!(over.unwrap_err().reason(), CheckReason::Protocol);

        let chunked = |len: usize| {
            let body = document_of(len).into_bytes();
            let mut out = b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n".to_vec();
            for chunk in body.chunks(64 << 10) {
                out.extend(format!("{:x}\r\n", chunk.len()).into_bytes());
                out.extend(chunk);
                out.extend(b"\r\n");
            }
            out.extend(b"0\r\n\r\n");
            out
        };
        let server = Script::spawn(move |target| match target {
            "/empty" => Reply::Close(
                b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nx-mark: empty\r\n\r\n".to_vec(),
            ),
            "/whole" => Reply::Close(chunked(DOCUMENT_MAX)),
            _ => Reply::Close(chunked(DOCUMENT_MAX + 1)),
        })
        .await;
        let port = server.addr.port();
        // The lower end: a 200 with no body is a fetch with an empty body, its headers kept.
        let empty = nip11(
            &relay(&format!("ws://chunks.test:{port}/empty")),
            &Guard::default(),
            &At(LOOPBACK),
            &table,
        )
        .await
        .unwrap();
        assert!(empty.body.is_empty());
        assert_eq!(empty.headers.get("x-mark").unwrap(), "empty");
        let whole = nip11(
            &relay(&format!("ws://chunks.test:{port}/whole")),
            &Guard::default(),
            &At(LOOPBACK),
            &table,
        )
        .await
        .unwrap();
        assert_eq!(whole.body.len(), DOCUMENT_MAX);
        let over = nip11(
            &relay(&format!("ws://chunks.test:{port}/over")),
            &Guard::default(),
            &At(LOOPBACK),
            &table,
        )
        .await;
        assert_eq!(over.unwrap_err(), Fail::TooLarge);
    }

    /// Property: replay mode `Rebind`: a 302 to a private address gives `blocked-address` and no connection to it,
    /// for an address in the `Location` and for a name that resolves there. Source of truth: the requests that replay
    /// read, the lookups of the resolver, and the new connections that the table let through.
    #[tokio::test(start_paused = true)]
    async fn rebind_to_a_private_address() {
        let net = replay(config(
            Vec::new(),
            0,
            vec![
                Hostile::Rebind(Redirect::To("http://10.0.0.5/".into())),
                Hostile::Rebind(Redirect::To("http://inside.test/".into())),
            ],
        ))
        .await;
        let names = Names::default()
            .then("replay.test", "127.0.0.1")
            .then("inside.test", "10.0.0.5");
        let block = blocked("10.0.0.5".parse().unwrap()).unwrap();

        let (table, mut rx) = budget();
        let first = relay(&format!("ws://replay.test:{}", net.addr(0).port()));
        let got = nip11(&first, &Guard::default(), &names, &table).await;
        assert_eq!(
            got.as_ref().unwrap_err(),
            &Fail::Redirect {
                status: 302,
                why: NotFollowed::Url(UrlError::Special(Special::Address(block)))
            }
        );
        assert_eq!(got.unwrap_err().reason(), CheckReason::BlockedAddress);
        assert_eq!(net.counters(0).http.len(), 1);
        assert_eq!(
            counted(&mut rx),
            [first.as_str()],
            "a connection to the target"
        );

        let second = relay(&format!("ws://replay.test:{}", net.addr(1).port()));
        let got = nip11(&second, &Guard::default(), &names, &table).await;
        assert_eq!(
            got.as_ref().unwrap_err(),
            &Fail::Dial(DialError::Blocked {
                addr: "10.0.0.5:80".parse().unwrap(),
                why: Why::Table(block),
            })
        );
        assert_eq!(got.unwrap_err().reason(), CheckReason::BlockedAddress);
        assert_eq!(names.asked("inside.test"), 1);
        assert_eq!(net.counters(1).http.len(), 1);
        assert_eq!(
            counted(&mut rx),
            [second.as_str()],
            "a connection to the target"
        );
    }

    /// Property: up to three redirects are followed, to another path, another host and with a query, each a new
    /// connection that counts in the budget of its own relay and host; the fourth is refused after its request, with
    /// `http` and its status. Source of truth: the targets that the servers read, and the table's new connections.
    #[tokio::test(start_paused = true)]
    async fn redirects_followed_up_to_three() {
        // The redirect to another host names the listener's own port, known once it listens.
        let port_of = Arc::new(Mutex::new(0u16));
        let port = Arc::clone(&port_of);
        let server = Script::spawn(move |target| {
            let p = *port.lock().unwrap();
            match target {
                "/" => redirect_to(302, "/1"),
                "/1" => redirect_to(301, &format!("http://other.test:{p}/2")),
                "/2" => redirect_to(307, "3?k=v"),
                "/3?k=v" => ok(r#"{"name":"third"}"#),
                _ => panic!("{target}"),
            }
        })
        .await;
        let p = server.addr.port();
        *port_of.lock().unwrap() = p;
        let (table, mut rx) = budget();
        let start = relay(&format!("ws://relay.test:{p}"));

        let got = nip11(&start, &Guard::default(), &At(LOOPBACK), &table)
            .await
            .unwrap();
        assert_eq!(got.body, br#"{"name":"third"}"#);
        assert_eq!(server.targets(), ["/", "/1", "/2", "/3?k=v"]);
        assert_eq!(
            counted(&mut rx),
            [
                format!("ws://relay.test:{p}"),
                format!("ws://relay.test:{p}/1"),
                format!("ws://other.test:{p}/2"),
                format!("ws://other.test:{p}/3"),
            ]
        );

        // Replay answers every GET with a 302 to `/next`: the fourth redirect is not followed.
        let net = replay(config(
            Vec::new(),
            0,
            vec![Hostile::Rebind(Redirect::To("/next".into()))],
        ))
        .await;
        let loop_relay = relay(&format!("ws://replay.test:{}", net.addr(0).port()));
        let got = nip11(&loop_relay, &Guard::default(), &At(LOOPBACK), &table).await;
        assert_eq!(
            got.as_ref().unwrap_err(),
            &Fail::Redirect {
                status: 302,
                why: NotFollowed::TooMany
            }
        );
        assert_eq!(got.unwrap_err().http_status(), Some(302));
        let paths: Vec<String> = net.counters(0).http.into_iter().map(|r| r.path).collect();
        assert_eq!(paths, ["/", "/next", "/next", "/next"]);
    }

    /// Property: over `https` the GET runs on the TLS session of the guard's roots; a redirect from it to `http` is
    /// not followed and its target is never looked up or reached. Source of truth: the requests that replay read
    /// behind the TLS front, and the lookups of the resolver.
    #[tokio::test]
    async fn https_to_http_refused() {
        let net = replay(config(
            Vec::new(),
            1,
            vec![Hostile::Rebind(Redirect::To("http://plain.test/".into()))],
        ))
        .await;
        net.set_nip11(0, Some(r#"{"name":"tls"}"#.parse().unwrap()));
        let secure = Front::spawn(LEAF, net.addr(0)).await.unwrap();
        let downgrade = Front::spawn(LEAF, net.addr(1)).await.unwrap();
        let names = Names::default()
            .then("relay.test", "127.0.0.1")
            .then("plain.test", "127.0.0.1");
        let guard = Guard::default().with_roots(roots());
        let (table, _rx) = budget();

        let doc = nip11(
            &relay(&format!("wss://relay.test:{}", secure.addr.port())),
            &guard,
            &names,
            &table,
        )
        .await
        .unwrap();
        assert_eq!(doc.body, br#"{"name":"tls"}"#);

        let got = nip11(
            &relay(&format!("wss://relay.test:{}", downgrade.addr.port())),
            &guard,
            &names,
            &table,
        )
        .await;
        assert_eq!(
            got.unwrap_err(),
            Fail::Redirect {
                status: 302,
                why: NotFollowed::Downgrade
            }
        );
        assert_eq!(net.counters(1).http.len(), 1);
        assert_eq!(names.asked("plain.test"), 0);
        // The guard of a build trusts no test CA: the same GET fails its TLS handshake.
        let untrusted = nip11(
            &relay(&format!("wss://relay.test:{}", secure.addr.port())),
            &Guard::default(),
            &names,
            &table,
        )
        .await;
        assert_eq!(untrusted.unwrap_err().reason(), CheckReason::Tls);
    }

    /// Property: a relay that answers late or never ends at `TIMEOUT` with `timeout`, and the redirects of one fetch
    /// share that one timeout. Source of truth: the paused tokio clock, which moves only by the timers.
    #[tokio::test(start_paused = true)]
    async fn slow_relay_times_out() {
        let server = Script::spawn(|target| match target {
            "/silent" => Reply::Hold(Vec::new()),
            "/trickle" => {
                Reply::Hold(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{\"na".to_vec())
            }
            "/hop" => redirect_to(302, "/silent"),
            _ => panic!("{target}"),
        })
        .await;
        let port = server.addr.port();
        let (table, _rx) = budget();
        for path in ["/silent", "/trickle", "/hop"] {
            let start = Instant::now();
            let got = nip11(
                &relay(&format!("ws://slow.test:{port}{path}")),
                &Guard::default(),
                &At(LOOPBACK),
                &table,
            )
            .await;
            assert_eq!(got.unwrap_err(), Fail::Dial(DialError::Timeout), "{path}");
            assert_eq!(start.elapsed().as_secs(), TIMEOUT.as_secs(), "{path}");
        }
        assert_eq!(server.targets(), ["/silent", "/trickle", "/hop", "/silent"]);
    }

    /// Property: a GET of a Tor relay ends at `TOR_TIMEOUT`, and its document comes through the proxy, with a time that
    /// counts from the start. Source of truth: the row `nip11` of docs/spec/census.md#checks (tor 30 s) on the paused
    /// tokio clock.
    #[tokio::test(start_paused = true)]
    async fn slow_tor_relay_times_out() {
        let server = Script::spawn(|target| match target {
            "/silent" => Reply::Hold(Vec::new()),
            _ => ok("{}"),
        })
        .await;
        let proxy = Proxy::to(server.addr).await;
        let guard = Guard::default().with_tor(Tor::parse(&proxy.url()).unwrap());
        let (table, _rx) = budget();
        let of = |path: &str| relay(&format!("ws://{}d.onion{path}", "a".repeat(55)));
        let start = Instant::now();
        let got = nip11(&of("/silent"), &guard, &Names::default(), &table).await;
        assert_eq!(got.unwrap_err(), Fail::Dial(DialError::Timeout));
        assert_eq!((start.elapsed(), TOR_TIMEOUT.as_secs()), (TOR_TIMEOUT, 30));
        let got = nip11(&of("/"), &guard, &Names::default(), &table).await;
        let got = got.unwrap();
        assert_eq!((got.body.as_slice(), got.ms), (&b"{}"[..], 0));
    }

    /// Property: an answer other than 200 is `fail` with `http` and its status, a 3xx with no `Location` too, and a
    /// relay that closes in the middle of the body is `protocol`; none keeps a byte. Source of truth: the status that
    /// replay and the server here send.
    #[tokio::test(start_paused = true)]
    async fn answers_that_are_no_document() {
        // A relay with no document: replay answers 404.
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let (table, _rx) = budget();
        let got = nip11(
            &relay(&format!("ws://replay.test:{}", net.addr(0).port())),
            &Guard::default(),
            &At(LOOPBACK),
            &table,
        )
        .await
        .unwrap_err();
        assert_eq!(
            (got.reason(), got.http_status()),
            (CheckReason::Http, Some(404))
        );

        let server = Script::spawn(|target| match target {
            "/moved" => Reply::Close(b"HTTP/1.1 302 Found\r\ncontent-length: 0\r\n\r\n".to_vec()),
            "/cut" => {
                Reply::Close(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{\"name\"".to_vec())
            }
            "/garbage" => Reply::Close(b"SSH-2.0-OpenSSH_9.6\r\n\r\n".to_vec()),
            _ => panic!("{target}"),
        })
        .await;
        let port = server.addr.port();
        for (path, reason, status) in [
            ("/moved", CheckReason::Http, Some(302)),
            ("/cut", CheckReason::Protocol, None),
            ("/garbage", CheckReason::Protocol, None),
        ] {
            let got = nip11(
                &relay(&format!("ws://odd.test:{port}{path}")),
                &Guard::default(),
                &At(LOOPBACK),
                &table,
            )
            .await
            .unwrap_err();
            assert_eq!(
                (got.reason(), got.http_status()),
                (reason, status),
                "{path}"
            );
        }
    }

    /// Property: a host in its refusal pause gets no GET: `paused`, no request, no new connection
    /// (docs/spec/collect.md#backoff, rule 3). Source of truth: the requests that replay read.
    #[tokio::test]
    async fn paused_host_gets_no_request() {
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        net.set_nip11(0, Some(r#"{"name":"paused"}"#.parse().unwrap()));
        let url = relay(&format!("ws://replay.test:{}", net.addr(0).port()));
        let (table, mut rx) = budget();
        let until_ms = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap()
            + 3_600_000;
        let pause = Pause {
            until_ms,
            wait_s: 3_600,
        };
        table.pause(&url, pause);

        let got = nip11(&url, &Guard::default(), &At(LOOPBACK), &table).await;
        assert_eq!(got.unwrap_err(), Fail::Dial(DialError::Paused(pause)));
        assert!(net.counters(0).http.is_empty());
        assert!(counted(&mut rx).is_empty());
    }

    /// Property: each connection of a fetch resolves its host again, once (docs/spec/census.md#dial-guard, step 6):
    /// a name that answers a public address for the first request and a private one at the redirect to itself is
    /// refused at that second connection, which never opens. Source of truth: the lookups of the resolver and the
    /// targets that the server read.
    #[tokio::test(start_paused = true)]
    async fn each_connection_resolves_again() {
        let server = Script::spawn(|target| match target {
            "/" => redirect_to(302, "/again"),
            _ => panic!("{target}"),
        })
        .await;
        let names = Names::default()
            .then("rebind.test", "127.0.0.1")
            .then("rebind.test", "10.0.0.5");
        let (table, mut rx) = budget();
        let url = relay(&format!("ws://rebind.test:{}", server.addr.port()));

        let got = nip11(&url, &Guard::default(), &names, &table).await;
        assert_eq!(got.unwrap_err().reason(), CheckReason::BlockedAddress);
        assert_eq!(names.asked("rebind.test"), 2);
        assert_eq!(server.targets(), ["/"]);
        assert_eq!(counted(&mut rx), [url.as_str()]);
    }
}
