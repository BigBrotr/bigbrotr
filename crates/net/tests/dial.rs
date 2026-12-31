//! The dial guard. Sources of truth: the vector tables of docs/spec/census.md#dial-guard and
//! docs/spec/collect.md#dial-guard (one test per v0.1 row and per NIP-11 redirect row of v0.5), the address table of
//! `core::url` for the blocks, RFC 8305 for the race, and real sockets on loopback (`test-dial` builds) for what
//! reaches the wire.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

// The tests sit in `mod dial` so that their names are `dial::<name>`, the names of the issue and of the filter
// `cargo test -p bigbrotr-net dial::`.
mod dial {
    use std::collections::HashMap;
    use std::io::ErrorKind;
    use std::net::{IpAddr, SocketAddr};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use bigbrotr_core::relay_state::CheckReason;
    use bigbrotr_core::url::{Block, HostError, RelayUrl, Special, UrlError, blocked, canonical};
    use bigbrotr_net::addr::{Kind, TokioClock};
    use bigbrotr_net::dial::{
        ATTEMPT_DELAY, Action, DialError, Dns, Event, Family, Guard, HostResolver, KEPT_CHARS,
        Kept, Outcomes, Race, Resolve, Tcp, Why, dial,
    };
    use bigbrotr_net::fetch::{Fail, HttpUrl, NotFollowed};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    use super::common;

    /// The WebSocket message limit at the start value of `max_event_size`.
    const MESSAGE_MAX: usize = 513 * 1024;
    /// A per-address table of its own, so no test waits on the opens of another.
    fn budget() -> bigbrotr_net::addr::Table {
        bigbrotr_net::addr::Table::new(
            std::sync::Arc::new(TokioClock::default()),
            &bigbrotr_net::metrics::NetMetrics::default(),
        )
    }

    const ONION: &str = "oxtrdevav64z64yb7x6rjg4ntzqjhedm5b5zjqulugknhzr46ny2qbad.onion";

    /// A fixed table of answers per host name, in process, with no DNS server: query `n` of a host gets its `n`-th
    /// answer (the last one again after the end). It counts the queries.
    #[derive(Default)]
    struct Table {
        answers: HashMap<String, Vec<Vec<IpAddr>>>,
        asked: Mutex<HashMap<String, usize>>,
    }

    impl Table {
        fn new(rows: &[(&str, &[&str])]) -> Self {
            let mut table = Self::default();
            for (host, answer) in rows {
                table = table.then(host, answer);
            }
            table
        }

        /// Adds the answer of the next query of `host`.
        fn then(mut self, host: &str, answer: &[&str]) -> Self {
            self.answers
                .entry(host.to_owned())
                .or_default()
                .push(answer.iter().map(|a| a.parse().unwrap()).collect());
            self
        }

        fn asked(&self, host: &str) -> usize {
            self.asked.lock().unwrap().get(host).copied().unwrap_or(0)
        }
    }

    impl Resolve for Table {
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

    fn url(s: &str) -> RelayUrl {
        canonical(s).unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    fn block_of(ip: &str) -> Block {
        blocked(ip.parse().unwrap()).unwrap()
    }

    async fn resolve(guard: &Guard, s: &str, table: &Table) -> Result<Vec<SocketAddr>, DialError> {
        guard.resolve(&url(s), table).await
    }

    /// A host name whose answers hold `ips` is refused with the block of `want` (the first blocked answer).
    async fn refused(ips: &[&str], want: &str) {
        let table = Table::new(&[("relay.example.com", ips)]);
        let got = resolve(&Guard::strict(), "wss://relay.example.com", &table).await;
        let want_addr = SocketAddr::new(want.parse().unwrap(), 443);
        assert_eq!(
            got,
            Err(DialError::Blocked {
                addr: want_addr,
                why: Why::Table(block_of(want)),
            }),
            "{ips:?}"
        );
        assert_eq!(got.unwrap_err().to_string(), "blocked-address");
        assert_eq!(table.asked("relay.example.com"), 1);
    }

    /// A literal address that URL rule R10 refuses before the registry, and that the guard refuses again.
    fn literal_refused(input: &str, ip: &str, what: &str) {
        let block = block_of(ip);
        assert_eq!(block.what, what);
        assert_eq!(
            canonical(input),
            Err(UrlError::Special(Special::Address(block))),
            "{input}"
        );
        let target = SocketAddr::new(ip.parse().unwrap(), 443);
        assert_eq!(
            Guard::strict().check(target),
            Err(DialError::Blocked {
                addr: target,
                why: Why::Table(block),
            })
        );
    }

    // The vector table of census.md#dial-guard, one test per v0.1 row.

    #[tokio::test]
    async fn vector_public_ipv4_allowed() {
        let table = Table::new(&[("relay.example.com", &["93.184.215.14"])]);
        let got = resolve(&Guard::strict(), "wss://relay.example.com", &table).await;
        assert_eq!(got, Ok(vec![addr("93.184.215.14:443")]));
    }

    #[tokio::test]
    async fn vector_public_ipv6_allowed() {
        let table = Table::new(&[("relay.example.com", &["2a01:4f8::1"])]);
        let got = resolve(&Guard::strict(), "wss://relay.example.com", &table).await;
        assert_eq!(got, Ok(vec![addr("[2a01:4f8::1]:443")]));
    }

    #[tokio::test]
    async fn vector_private_ipv4_blocked() {
        refused(&["10.1.2.3"], "10.1.2.3").await;
    }

    #[tokio::test]
    async fn vector_one_blocked_answer_blocks_all() {
        refused(&["93.184.215.14", "127.0.0.1"], "127.0.0.1").await;
    }

    #[tokio::test]
    async fn vector_mapped_private_blocked() {
        refused(&["::ffff:192.168.1.1"], "::ffff:192.168.1.1").await;
        assert_eq!(block_of("::ffff:192.168.1.1"), block_of("192.168.1.1"));
    }

    #[tokio::test]
    async fn vector_nat64_of_private_blocked() {
        refused(&["64:ff9b::a00:1"], "64:ff9b::a00:1").await;
        assert_eq!(block_of("64:ff9b::a00:1"), block_of("10.0.0.1"));
    }

    #[tokio::test]
    async fn vector_link_local_blocked() {
        refused(&["fe80::1"], "fe80::1").await;
    }

    #[tokio::test]
    async fn vector_site_local_blocked() {
        refused(&["fec0::1"], "fec0::1").await;
    }

    #[tokio::test]
    async fn vector_documentation_3fff_blocked() {
        refused(&["3fff::1"], "3fff::1").await;
    }

    #[tokio::test]
    async fn vector_6to4_blocked() {
        refused(&["2002:c0a8:101::1"], "2002:c0a8:101::1").await;
    }

    #[tokio::test]
    async fn vector_shared_address_space_blocked() {
        refused(&["100.64.1.1"], "100.64.1.1").await;
    }

    #[test]
    fn vector_numeric_host_forms_blocked() {
        // Each is 127.0.0.1 by the WHATWG rules: refused before the registry, and by the guard as an answer.
        for input in [
            "wss://2130706433",
            "wss://0x7f.0.0.1",
            "wss://0177.0.0.1",
            "wss://127.1",
        ] {
            literal_refused(input, "127.0.0.1", "loopback");
        }
    }

    #[test]
    fn vector_zone_id_rejected() {
        assert_eq!(
            canonical("wss://[fe80::1%25eth0]"),
            Err(UrlError::Host(HostError::ZoneId))
        );
    }

    #[tokio::test]
    async fn vector_engine_endpoint_blocked() {
        // A public engine address: the address table lets it pass, the engine rule does not.
        let engine: IpAddr = "93.184.215.14".parse().unwrap();
        let guard = Guard::strict().with_engines([engine]);
        let table = Table::new(&[
            ("relay.example.com", &["93.184.215.14"]),
            ("other.example.com", &["93.184.215.15"]),
        ]);
        // The rule is the whole address, not the configured port: every other port of the engine host is refused
        // (ClickHouse native 9000, MySQL 9004, PostgreSQL wire 9005, HTTPS 8443, native TLS 9440, and 443).
        for port in [8123, 9000, 9004, 9005, 8443, 9440, 443] {
            let got = resolve(&guard, &format!("wss://relay.example.com:{port}"), &table).await;
            assert_eq!(
                got,
                Err(DialError::Blocked {
                    addr: SocketAddr::new(engine, port),
                    why: Why::Engine,
                }),
                "{port}"
            );
        }
        // The next address is not the engine: the refusal above is the engine rule.
        let other = resolve(&guard, "wss://other.example.com:9000", &table).await;
        assert_eq!(other, Ok(vec![addr("93.184.215.15:9000")]));
        // A mapped or NAT64 answer reaches the same engine, on any port.
        for form in [
            "[::ffff:93.184.215.14]:8123",
            "[64:ff9b::5db8:d70e]:8123",
            "[::ffff:93.184.215.14]:9005",
            "[64:ff9b::5db8:d70e]:9000",
        ] {
            let got = guard.check(addr(form));
            assert_eq!(
                got,
                Err(DialError::Blocked {
                    addr: addr(form),
                    why: Why::Engine,
                }),
                "{form}"
            );
        }
    }

    #[tokio::test]
    async fn vector_documentation_block_blocked() {
        refused(&["203.0.113.45"], "203.0.113.45").await;
    }

    #[tokio::test]
    async fn vector_overlay_never_resolved() {
        // The guard gives an overlay name no address, and its name never reaches a resolver.
        let table = Table::new(&[(ONION, &["93.184.215.14"])]);
        for scheme in ["ws", "wss"] {
            let got = resolve(&Guard::strict(), &format!("{scheme}://{ONION}"), &table).await;
            assert_eq!(got, Err(DialError::NotApplicable));
        }
        assert_eq!(table.asked(ONION), 0);
    }

    /// The archive relay of the installation gets no lookup and no connection (docs/spec/collect.md#relays, "Never
    /// connected"); another path of its host is another relay.
    #[tokio::test]
    async fn own_relay_is_not_dialled() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let table = Table::new(&[("own.test", &["127.0.0.1"])]);
        let own = url(&format!("ws://own.test:{port}/relay"));
        let guard = Guard::default().with_own(Some(own.clone()));
        let dialled = dial(&own, &guard, &table, &budget(), Kind::Live, MESSAGE_MAX).await;
        assert_eq!(dialled.unwrap_err().reason, DialError::NotApplicable);
        assert_eq!(table.asked("own.test"), 0);
        let other = url(&format!("ws://own.test:{port}/"));
        assert!(guard.resolve(&other, &table).await.is_ok());
    }

    /// The row "`x.onion` with Tor off" of census.md#dial-guard: not dialled. The resolver would answer with the
    /// address of a listener, which gets no connection, and the budget counts none.
    #[tokio::test]
    async fn onion_with_tor_off() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (table, budget) = (Table::new(&[(ONION, &["127.0.0.1"])]), budget());
        let mut counted = budget.new_connections();
        for scheme in ["ws", "wss"] {
            let relay = url(&format!("{scheme}://{ONION}:{port}"));
            for kind in [Kind::Live, Kind::Other] {
                let failed = dial(
                    &relay,
                    &Guard::default(),
                    &table,
                    &budget,
                    kind,
                    MESSAGE_MAX,
                )
                .await
                .unwrap_err();
                assert_eq!(failed.reason, DialError::NotApplicable);
                assert_eq!(failed.reason.reason(), CheckReason::NotApplicable);
                assert_eq!((failed.phases, failed.at_ms), (Default::default(), None));
            }
        }
        assert_eq!(table.asked(ONION), 0);
        assert!(counted.try_recv().is_err(), "a connection was counted");
        no_more_connections(listener);
    }

    // The three NIP-11 redirect rows (v0.5). Between two requests `fetch` runs `HttpUrl::redirect` on the answer,
    // then the next connection resolves the target through the guard; each test runs those two steps with
    // `Guard::strict()` and the table resolver. The same rows on sockets are the `fetch::` tests of tests/nip11.rs.

    /// A 302 of `from` to `location`, after `followed` redirects.
    fn redirect(from: &HttpUrl, location: &str, followed: u8) -> Result<HttpUrl, Fail> {
        from.redirect(302, Some(location.as_bytes()), followed)
    }

    #[tokio::test]
    async fn vector_nip11_redirect_https_to_http_blocked() {
        let table = Table::new(&[("a.example", &["93.184.215.14"])]);
        let start = HttpUrl::parse("https://a.example").unwrap();
        let got = redirect(&start, "http://a.example", 0);
        assert_eq!(
            got,
            Err(Fail::Redirect {
                status: 302,
                why: NotFollowed::Downgrade
            })
        );
        assert_eq!(got.unwrap_err().reason(), CheckReason::Http);
        // The same host over `https` is followed, and its connection gets the checked answer.
        let next = redirect(&start, "https://a.example/nostr", 0).unwrap();
        let addrs = Guard::strict().resolve(next.relay(), &table).await;
        assert_eq!(addrs, Ok(vec![addr("93.184.215.14:443")]));
        assert_eq!(
            table.asked("a.example"),
            1,
            "the downgrade was never looked up"
        );
    }

    #[tokio::test]
    async fn vector_nip11_redirect_chain_of_4_blocked() {
        let table = Table::new(&[("a.example", &["93.184.215.14"])]);
        let guard = Guard::strict();
        let mut at = HttpUrl::parse("https://a.example").unwrap();
        for followed in 0..3 {
            at = redirect(&at, &format!("/hop/{}", followed + 1), followed).unwrap();
            assert_eq!(
                guard.resolve(at.relay(), &table).await,
                Ok(vec![addr("93.184.215.14:443")])
            );
        }
        assert_eq!(at.target(), "/hop/3");
        let got = redirect(&at, "/hop/4", 3);
        assert_eq!(
            got,
            Err(Fail::Redirect {
                status: 302,
                why: NotFollowed::TooMany
            })
        );
        assert_eq!(got.unwrap_err().http_status(), Some(302));
        assert_eq!(
            table.asked("a.example"),
            3,
            "the fourth target was never looked up"
        );
    }

    #[tokio::test]
    async fn vector_nip11_redirect_to_private_blocked() {
        let start = HttpUrl::parse("https://a.example").unwrap();
        let got = redirect(&start, "https://10.0.0.5/", 0).unwrap_err();
        assert_eq!(
            got,
            Fail::Redirect {
                status: 302,
                why: NotFollowed::Url(UrlError::Special(Special::Address(block_of("10.0.0.5"))))
            }
        );
        assert_eq!(got.reason(), CheckReason::BlockedAddress);
        // A name of the target that resolves there is refused by the guard of its connection.
        let table = Table::new(&[("inside.example", &["10.0.0.5"])]);
        let next = redirect(&start, "https://inside.example/", 0).unwrap();
        assert_eq!(
            Guard::strict().resolve(next.relay(), &table).await,
            Err(DialError::Blocked {
                addr: addr("10.0.0.5:443"),
                why: Why::Table(block_of("10.0.0.5")),
            })
        );
    }

    // The vector table of collect.md#dial-guard: the v0.1 rows that the table above does not hold. The rows of
    // the second lookup and of the 301 answer are `rebind_resolves_once` and `no_upgrade_after_3xx`.

    #[tokio::test]
    async fn vector_relay_connects_to_checked_answer() {
        let table = Table::new(&[("relay.example.com", &["93.184.215.14"])]);
        let addrs = resolve(&Guard::strict(), "wss://relay.example.com", &table)
            .await
            .unwrap();
        let mut race = Race::new(&addrs);
        assert_eq!(
            race.on(Duration::ZERO, Event::Tick),
            vec![Action::Connect(0, addr("93.184.215.14:443"))]
        );
        // SNI with the host name: `sni_is_the_host_name`, on a socket.
    }

    #[tokio::test]
    async fn vector_rebind_name_blocked() {
        refused(&["127.0.0.1"], "127.0.0.1").await;
    }

    #[tokio::test]
    async fn vector_mixed_answers_blocked() {
        refused(&["10.0.0.5", "93.184.215.14"], "10.0.0.5").await;
    }

    #[test]
    fn vector_literal_mapped_private_refused() {
        literal_refused(
            "wss://[::ffff:192.168.1.1]",
            "::ffff:192.168.1.1",
            "private",
        );
    }

    #[test]
    fn vector_literal_nat64_refused() {
        literal_refused("wss://[64:ff9b::a00:1]", "64:ff9b::a00:1", "private");
    }

    #[test]
    fn vector_literal_6to4_refused() {
        literal_refused("wss://[2002:c0a8:101::1]", "2002:c0a8:101::1", "6to4");
    }

    #[test]
    fn vector_literal_link_local_refused() {
        literal_refused("wss://[fe80::1]", "fe80::1", "link-local");
    }

    #[test]
    fn vector_literal_shared_refused() {
        literal_refused("wss://100.64.1.1", "100.64.1.1", "shared");
    }

    #[tokio::test]
    async fn vector_ipv4_starts_after_250ms_and_wins() {
        // AAAA 2a01:4f8::1 does not answer, A 93.184.215.14 does.
        let table = Table::new(&[("relay.example.com", &["93.184.215.14", "2a01:4f8::1"])]);
        let addrs = resolve(&Guard::strict(), "wss://relay.example.com", &table)
            .await
            .unwrap();
        let (v6, v4) = (addr("[2a01:4f8::1]:443"), addr("93.184.215.14:443"));
        let mut race = Race::new(&addrs);
        assert_eq!(
            race.on(Duration::ZERO, Event::Tick),
            vec![Action::Connect(0, v6)]
        );
        assert_eq!(race.wake(), Some(ATTEMPT_DELAY));
        assert_eq!(
            race.on(ATTEMPT_DELAY, Event::Tick),
            vec![Action::Connect(1, v4)]
        );
        assert_eq!(
            race.on(ms(300), Event::Connected(1)),
            vec![Action::Use(1), Action::Close(0)]
        );
    }

    #[tokio::test]
    async fn literal_is_the_answer() {
        let table = Table::new(&[("93.184.215.14", &["127.0.0.1"])]);
        let got = resolve(&Guard::strict(), "wss://93.184.215.14:7777", &table).await;
        assert_eq!(got, Ok(vec![addr("93.184.215.14:7777")]));
        assert_eq!(table.asked("93.184.215.14"), 0);
    }

    #[tokio::test]
    async fn rebind_resolves_once() {
        let table = Table::default()
            .then("relay.example.com", &["93.184.215.14"])
            .then("relay.example.com", &["127.0.0.1"]);
        let addrs = resolve(&Guard::strict(), "wss://relay.example.com", &table)
            .await
            .unwrap();
        assert_eq!(table.asked("relay.example.com"), 1);
        // The race gets only the checked answers: one attempt, to the public address, and no other when it fails.
        let public = addr("93.184.215.14:443");
        let mut race = Race::new(&addrs);
        assert_eq!(
            race.on(Duration::ZERO, Event::Tick),
            vec![Action::Connect(0, public)]
        );
        assert_eq!(race.wake(), None);
        assert_eq!(
            race.on(ms(10), Event::Failed(0, Tcp::Timeout)),
            vec![Action::Fail]
        );
        assert_eq!(table.asked("relay.example.com"), 1);
    }

    /// Accepts one connection, reads the request head and writes `answer`; returns the bytes read.
    async fn answer_once(listener: &TcpListener, answer: &[u8]) -> Vec<u8> {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut head = Vec::new();
        let mut buf = [0u8; 4096];
        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = socket.read(&mut buf).await.unwrap();
            assert!(n > 0, "the client closed before the end of its request");
            head.extend_from_slice(&buf[..n]);
        }
        socket.write_all(answer).await.unwrap();
        socket.shutdown().await.unwrap();
        head
    }

    /// No connection waits in the accept queue. The dial has returned, so a second connection of it would already
    /// be there: the kernel completes the TCP handshake before `connect` returns.
    fn no_more_connections(listener: TcpListener) {
        let listener = listener.into_std().unwrap();
        listener.set_nonblocking(true).unwrap();
        assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    }

    #[tokio::test]
    async fn rebind_dials_the_first_answer() {
        // On real sockets: the name answers 127.0.0.1 first and 127.0.0.2 on a second query; both listen.
        let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = first.local_addr().unwrap().port();
        let second = TcpListener::bind(("127.0.0.2", port)).await.unwrap();
        let table = Table::default()
            .then("relay.test", &["127.0.0.1"])
            .then("relay.test", &["127.0.0.2"]);
        let relay = url(&format!("ws://relay.test:{port}"));
        let guard = Guard::default();
        let budget = budget();
        let (got, _) = tokio::join!(
            dial(&relay, &guard, &table, &budget, Kind::Live, MESSAGE_MAX),
            answer_once(
                &first,
                b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n"
            ),
        );
        assert_eq!(got.unwrap_err().reason, DialError::Http(404));
        assert_eq!(table.asked("relay.test"), 1);
        no_more_connections(first);
        no_more_connections(second);
    }

    #[tokio::test]
    async fn no_upgrade_after_3xx() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let table = Table::new(&[("relay.test", &["127.0.0.1"])]);
        let relay = url(&format!("ws://relay.test:{port}"));
        let guard = Guard::default();
        let budget = budget();
        let (got, head) = tokio::join!(
            dial(&relay, &guard, &table, &budget, Kind::Live, MESSAGE_MAX),
            answer_once(
                &listener,
                b"HTTP/1.1 301 Moved Permanently\r\nLocation: ws://127.0.0.1/\r\ncontent-length: 0\r\n\r\n"
            ),
        );
        let err = got.unwrap_err();
        assert_eq!(err.reason, DialError::Http(301));
        assert_eq!(err.to_string(), "http 301");
        // The Host header keeps the name of the URL.
        let head = String::from_utf8(head).unwrap().to_ascii_lowercase();
        assert!(
            head.contains(&format!("host: relay.test:{port}\r\n")),
            "{head}"
        );
        no_more_connections(listener);
        assert_eq!(table.asked("relay.test"), 1);
    }

    /// The ClickHouse endpoint of the gate (`BB_TEST_CLICKHOUSE`, tools/gate), as the binary resolves it.
    fn clickhouse() -> SocketAddr {
        let configured = std::env::var("BB_TEST_CLICKHOUSE")
            .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
        let authority = configured
            .split("://")
            .nth(1)
            .and_then(|rest| rest.split('/').next())
            .unwrap();
        authority.rsplit('@').next().unwrap().parse().unwrap()
    }

    #[tokio::test]
    async fn engine_endpoints_refused() {
        let engine = clickhouse();
        let guard = Guard::default().with_engines([engine.ip()]);
        let ip = engine.ip().to_string();
        let table = Table::new(&[("clickhouse.test", &[ip.as_str()])]);
        let relay = url(&format!("ws://clickhouse.test:{}", engine.port()));
        let err = dial(&relay, &guard, &table, &budget(), Kind::Live, MESSAGE_MAX)
            .await
            .unwrap_err();
        assert_eq!(
            err.reason,
            DialError::Blocked {
                addr: engine,
                why: Why::Engine,
            }
        );
        assert_eq!(err.to_string(), "blocked-address");
        // Every other port of the engine host is refused too.
        let other_port = SocketAddr::new(engine.ip(), engine.port().wrapping_add(1));
        let relay = url(&format!("ws://clickhouse.test:{}", other_port.port()));
        assert_eq!(
            dial(&relay, &guard, &table, &budget(), Kind::Live, MESSAGE_MAX)
                .await
                .unwrap_err()
                .reason,
            DialError::Blocked {
                addr: other_port,
                why: Why::Engine,
            }
        );
        // With no engine, a test-dial build allows the loopback address itself: the refusals above are the engine rule.
        assert_eq!(
            Guard::default().check(other_port).is_ok(),
            engine.ip().is_loopback()
        );
    }

    #[test]
    fn strict_ignores_test_dial() {
        let loopback = addr("127.0.0.1:7777");
        assert!(Guard::strict().check(loopback).is_err());
        assert!(Guard::default().check(loopback).is_ok());
        // The allow list of test-dial is loopback and the Compose network, nothing else.
        for other in [
            "10.0.0.5:7777",
            "192.168.1.1:7777",
            "[fe80::1]:7777",
            "100.64.1.1:7777",
        ] {
            assert!(Guard::default().check(addr(other)).is_err(), "{other}");
        }
        assert!(Guard::default().check(addr("172.18.0.3:7777")).is_ok());
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// One case of the race: the answers, then (time, event) inputs with the actions each must give.
    struct Case {
        name: &'static str,
        answers: &'static [&'static str],
        steps: &'static [(u64, Event, &'static [Action])],
    }

    const V6: &str = "[2a01:4f8::1]:443";
    const V4: &str = "93.184.215.14:443";

    #[test]
    fn race_rfc8305() {
        // `Connect` holds an address, which a const cannot build: the steps name the attempt, the check adds it.
        let cases = [
            Case {
                name: "IPv6 connects first",
                answers: &[V4, V6],
                steps: &[
                    (0, Event::Tick, &[Action::Connect(0, PLACEHOLDER)]),
                    (40, Event::Connected(0), &[Action::Use(0)]),
                    (250, Event::Tick, &[]),
                ],
            },
            Case {
                name: "IPv6 silent, IPv4 starts at 250 ms",
                answers: &[V6, V4],
                steps: &[
                    (0, Event::Tick, &[Action::Connect(0, PLACEHOLDER)]),
                    (249, Event::Tick, &[]),
                    (250, Event::Tick, &[Action::Connect(1, PLACEHOLDER)]),
                    (
                        290,
                        Event::Connected(1),
                        &[Action::Use(1), Action::Close(0)],
                    ),
                ],
            },
            Case {
                name: "IPv6 fails at 10 ms, IPv4 starts at 10 ms",
                answers: &[V6, V4],
                steps: &[
                    (0, Event::Tick, &[Action::Connect(0, PLACEHOLDER)]),
                    (
                        10,
                        Event::Failed(0, Tcp::PortClosed),
                        &[Action::Connect(1, PLACEHOLDER)],
                    ),
                    (60, Event::Connected(1), &[Action::Use(1)]),
                    (250, Event::Tick, &[]),
                ],
            },
            Case {
                name: "both fail",
                answers: &[V6, V4],
                steps: &[
                    (0, Event::Tick, &[Action::Connect(0, PLACEHOLDER)]),
                    (250, Event::Tick, &[Action::Connect(1, PLACEHOLDER)]),
                    (300, Event::Failed(1, Tcp::PortClosed), &[]),
                    (400, Event::Failed(0, Tcp::Timeout), &[Action::Fail]),
                ],
            },
            Case {
                name: "a late loser is closed with no TLS handshake",
                answers: &[V6, V4],
                steps: &[
                    (0, Event::Tick, &[Action::Connect(0, PLACEHOLDER)]),
                    (250, Event::Tick, &[Action::Connect(1, PLACEHOLDER)]),
                    (
                        280,
                        Event::Connected(1),
                        &[Action::Use(1), Action::Close(0)],
                    ),
                    (300, Event::Connected(0), &[Action::Close(0)]),
                    (310, Event::Failed(0, Tcp::Unreachable), &[]),
                ],
            },
            Case {
                name: "one family: one attempt at once, no wait",
                answers: &[V4],
                steps: &[
                    (0, Event::Tick, &[Action::Connect(0, PLACEHOLDER)]),
                    (250, Event::Tick, &[]),
                    (10_000, Event::Failed(0, Tcp::Timeout), &[Action::Fail]),
                ],
            },
            Case {
                name: "only the first answer of each family",
                answers: &[
                    "[2a01:4f8::1]:443",
                    "[2a01:4f8::2]:443",
                    V4,
                    "93.184.215.15:443",
                ],
                steps: &[
                    (0, Event::Tick, &[Action::Connect(0, PLACEHOLDER)]),
                    (
                        5,
                        Event::Failed(0, Tcp::Unreachable),
                        &[Action::Connect(1, PLACEHOLDER)],
                    ),
                    (9, Event::Failed(1, Tcp::Unreachable), &[Action::Fail]),
                ],
            },
        ];
        for case in cases {
            let answers: Vec<SocketAddr> = case.answers.iter().map(|a| addr(a)).collect();
            let order = [
                answers.iter().find(|a| a.is_ipv6()).copied(),
                answers.iter().find(|a| a.is_ipv4()).copied(),
            ];
            let order: Vec<SocketAddr> = order.into_iter().flatten().collect();
            let mut race = Race::new(&answers);
            for (at, event, want) in case.steps {
                let want: Vec<Action> = want
                    .iter()
                    .map(|a| match a {
                        Action::Connect(id, _) => Action::Connect(*id, order[*id]),
                        other => *other,
                    })
                    .collect();
                let got = race.on(ms(*at), *event);
                // No Use ever follows a Close of the same attempt: a loser never gets a TLS handshake.
                assert_eq!(got, want, "{}: {event:?} at {at} ms", case.name);
            }
        }
    }

    const PLACEHOLDER: SocketAddr = SocketAddr::new(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED), 0);

    #[tokio::test]
    async fn sni_is_the_host_name() {
        // A plain listener reads the TLS ClientHello and closes: the server name it carries is the URL's host.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let table = Table::new(&[("relay.example.test", &["127.0.0.1"])]);
        let relay = url(&format!("wss://relay.example.test:{port}"));
        let guard = Guard::default();
        let hello = async {
            let (mut socket, _): (TcpStream, _) = listener.accept().await.unwrap();
            // One TLS record: a 5-byte header whose last two bytes are the length of the body.
            let mut record = vec![0u8; 5];
            socket.read_exact(&mut record).await.unwrap();
            let len = usize::from(u16::from_be_bytes([record[3], record[4]]));
            record.resize(5 + len, 0);
            socket.read_exact(&mut record[5..]).await.unwrap();
            record
        };
        let budget = budget();
        let (got, hello) = tokio::join!(
            dial(&relay, &guard, &table, &budget, Kind::Live, MESSAGE_MAX),
            hello
        );
        assert_eq!(hello.first(), Some(&0x16), "not a TLS handshake record");
        assert!(
            hello.windows(18).any(|w| w == b"relay.example.test"),
            "no SNI with the host name"
        );
        let reason = got.unwrap_err().reason;
        assert!(
            matches!(reason, DialError::Closed | DialError::Tls(_)),
            "{reason:?}"
        );
    }

    /// A replay relay with an empty corpus, and a socket that is dialled to it.
    async fn dialled() -> (bigbrotr_replay::Handle, bigbrotr_net::dial::Socket) {
        let net = bigbrotr_replay::Server::spawn(bigbrotr_replay::Config {
            corpus: Vec::new(),
            relays: 1,
            rate: bigbrotr_replay::Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        })
        .await
        .unwrap();
        let at = net.addr(0);
        let ip = at.ip().to_string();
        let table = Table::new(&[("replay.test", &[ip.as_str()])]);
        let relay = url(&format!("ws://replay.test:{}", at.port()));
        let socket = dial(
            &relay,
            &Guard::default(),
            &table,
            &budget(),
            Kind::Live,
            MESSAGE_MAX,
        )
        .await
        .unwrap()
        .socket;
        (net, socket)
    }

    #[tokio::test]
    async fn upgrades_on_a_replay_relay() {
        let (net, mut socket) = dialled().await;
        assert_eq!(socket.peer, Some(net.addr(0)));
        // The send buffer of docs/spec/flow.md#path, step 2: 1 MiB, never the unbounded library default.
        assert_eq!(socket.ws.get_config().max_write_buffer_size, 1024 * 1024);
        socket.ws.close(None).await.unwrap();
    }

    /// Property: a dialled socket reads into the 16 KiB of its reserve. Source of truth: docs/spec/flow.md#permits, R.
    /// That they hold a chunk of the layer below is checked where both are written.
    #[tokio::test]
    async fn read_buffer_holds_a_chunk() {
        let (_net, socket) = dialled().await;
        assert_eq!(socket.ws.get_config().read_buffer_size, 16 * 1024);
    }

    /// Property: a frame that the relay writes at once after its `101` answer is the first message read from the
    /// dialled socket, and the socket then writes and reads in turn. Source of truth: the frame encoding of replay,
    /// its own code and not tungstenite; an `AuthorOnly` relay challenges each connection first with
    /// `["AUTH","replay-<relay>-<connection>"]`, and answers a `REQ` on its empty corpus with one `EOSE`.
    #[tokio::test]
    async fn first_frame_after_upgrade_arrives() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;

        let net = bigbrotr_replay::Server::spawn(bigbrotr_replay::Config {
            corpus: Vec::new(),
            relays: 0,
            rate: bigbrotr_replay::Rate::off(),
            hostile: vec![bigbrotr_replay::Hostile::AuthorOnly],
            classes: Vec::new(),
            served_log: None,
        })
        .await
        .unwrap();
        let at = net.addr(0);
        let ip = at.ip().to_string();
        let table = Table::new(&[("replay.test", &[ip.as_str()])]);
        let relay = url(&format!("ws://replay.test:{}", at.port()));
        let mut socket = dial(
            &relay,
            &Guard::default(),
            &table,
            &budget(),
            Kind::Live,
            MESSAGE_MAX,
        )
        .await
        .unwrap()
        .socket;
        // Relay 0, its first connection.
        assert_eq!(
            socket.ws.next().await.unwrap().unwrap(),
            Message::text(r#"["AUTH","replay-0-0"]"#)
        );
        socket
            .ws
            .send(Message::text(r#"["REQ","s",{"kinds":[1]}]"#))
            .await
            .unwrap();
        assert_eq!(
            socket.ws.next().await.unwrap().unwrap(),
            Message::text(r#"["EOSE","s"]"#)
        );
        socket.ws.close(None).await.unwrap();
    }

    #[tokio::test]
    async fn host_resolver_answers() {
        // The resolver of the binary on this host: `localhost` is in /etc/hosts and RFC 6761 makes it loopback,
        // so the answer is known with no DNS server; the guard refuses it.
        let resolver = HostResolver::from_host().unwrap();
        let ips = resolver.lookup("localhost").await.unwrap();
        assert!(
            !ips.is_empty() && ips.iter().all(IpAddr::is_loopback),
            "{ips:?}"
        );
        for ip in ips {
            assert!(Guard::strict().check(SocketAddr::new(ip, 443)).is_err());
        }
    }

    // The scanner: only `dial.rs` opens a socket (docs/spec/census.md#dial-guard, "one function").

    const OPENERS: [&str; 3] = ["connect_async", "TcpStream::connect", "TcpSocket"];
    /// The one file that may open a socket to a relay; `replay` serves and never dials a relay.
    const ALLOWED: &str = "crates/net/src/dial.rs";
    const EXCEPT: &str = "crates/replay/";

    fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                rust_files(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }

    /// Every `path:line` under `<root>/crates/*/src` that names a socket opener, but the allowed file and replay.
    fn openers(root: &Path) -> Vec<String> {
        let mut files = Vec::new();
        for krate in std::fs::read_dir(root.join("crates")).unwrap() {
            let src = krate.unwrap().path().join("src");
            if src.is_dir() {
                rust_files(&src, &mut files);
            }
        }
        let mut found = Vec::new();
        for file in files {
            let rel = file
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if rel == ALLOWED || rel.starts_with(EXCEPT) {
                continue;
            }
            let text = std::fs::read_to_string(&file).unwrap();
            for (n, line) in text.lines().enumerate() {
                if OPENERS.iter().any(|o| line.contains(o)) {
                    found.push(format!("{rel}:{}", n + 1));
                }
            }
        }
        found.sort();
        found
    }

    #[test]
    fn only_dial_opens_sockets() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        assert_eq!(openers(&root), Vec::<String>::new());
        assert!(
            std::fs::read_to_string(root.join(ALLOWED))
                .unwrap()
                .contains("TcpSocket::from_std_stream"),
            "the scanner looks for the opener that dial.rs uses"
        );

        // A planted call in every form, in a copy of the layout: only the files outside dial.rs and replay are found.
        let planted =
            Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("planted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&planted);
        let files = [
            ("crates/net/src/dial.rs", "TcpSocket::new_v4()"),
            ("crates/replay/src/lib.rs", "TcpStream::connect(addr)"),
            (
                "crates/net/src/actor.rs",
                "tokio::net::TcpStream::connect(addr)",
            ),
            (
                "crates/bigbrotr/src/cmd/probe.rs",
                "tokio_tungstenite::connect_async(url)",
            ),
            ("crates/store/src/x.rs", "let s = TcpSocket::new_v6()?;"),
        ];
        for (path, line) in files {
            let file = planted.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, format!("fn f() {{\n    {line};\n}}\n")).unwrap();
        }
        assert_eq!(
            openers(&planted),
            vec![
                "crates/bigbrotr/src/cmd/probe.rs:2",
                "crates/net/src/actor.rs:2",
                "crates/store/src/x.rs:2",
            ]
        );
        std::fs::remove_dir_all(&planted).unwrap();
    }

    // v0.3: what the `open` rows store. Source of truth: the field rules of docs/spec/census.md#check-result, the
    // answers that the replay relay is told to give, and the connect results of the operating system.

    async fn replay(hostile: Vec<bigbrotr_replay::Hostile>) -> bigbrotr_replay::Handle {
        bigbrotr_replay::Server::spawn(bigbrotr_replay::Config {
            corpus: Vec::new(),
            relays: 0,
            rate: bigbrotr_replay::Rate::off(),
            hostile,
            classes: Vec::new(),
            served_log: None,
        })
        .await
        .unwrap()
    }

    /// `ms` is the sum of the phases after DNS; a phase not used counts nothing.
    fn sum_after_dns(p: bigbrotr_net::dial::Phases) -> Option<u32> {
        Some(p.tcp_ms? + p.tls_ms.unwrap_or(0) + p.upgrade_ms?)
    }

    /// Property: a host name with an AAAA address that refuses TCP and an A address that serves is dialled on IPv4
    /// (RFC 8305: the refusal starts IPv4 at once), and the `open` outcome of each family is what the operating
    /// system answered: IPv6 refused, IPv4 connected.
    #[tokio::test]
    async fn both_families() {
        let net = replay(vec![bigbrotr_replay::Hostile::BrokenAaaa]).await;
        let (host, v6, v4) = net.broken_aaaa(0).unwrap();
        let (v6_ip, v4_ip) = (v6.ip().to_string(), v4.ip().to_string());
        let table = Table::new(&[(host.as_str(), &[v6_ip.as_str(), v4_ip.as_str()])]);
        let relay = url(&format!("ws://{host}:{}", v4.port()));
        let dialed = dial(
            &relay,
            &Guard::default(),
            &table,
            &budget(),
            Kind::Other,
            MESSAGE_MAX,
        )
        .await
        .unwrap();
        assert_eq!(dialed.family, Some(Family::V4));
        assert_eq!(dialed.socket.peer, Some(v4));
        let phases = dialed.phases;
        assert!(phases.dns_ms.is_some(), "{phases:?}");
        assert_eq!(phases.tls_ms, None, "ws has no TLS");
        assert_eq!(phases.ms, sum_after_dns(phases), "{phases:?}");
        assert_eq!(
            dialed.families.settled().await,
            Outcomes {
                v4: Some(Tcp::Ok),
                v6: Some(Tcp::PortClosed),
            }
        );
        assert_eq!(table.asked(&host), 1);
    }

    /// Property: each phase is set only when the dial reached it, and an answer other than 101 keeps its four
    /// headers, each cut to 64 characters. A dial that failed after TCP names the address it reached, the address and
    /// family of its `open` row (docs/spec/census.md#checks, `open`: "Records the address and family used"); one that
    /// failed before TCP names none. Source of truth: the address of the replay relay.
    #[tokio::test]
    async fn phases_and_headers() {
        use bigbrotr_replay::{Header, Hostile, Refusal};

        let via = format!("1.1 {}", "v".repeat(96));
        assert_eq!(via.chars().count(), 100);
        let net = replay(vec![
            Hostile::EmptyAnswer,
            Hostile::Refuse(Refusal::Upgrade {
                status: 503,
                retry_after_s: Some(120),
                headers: vec![
                    (Header::Server, "nginx".to_owned()),
                    (Header::CfMitigated, "challenge".to_owned()),
                    (Header::Via, via.clone()),
                ],
            }),
        ])
        .await;
        let ip = net.addr(0).ip().to_string();
        let table = Table::new(&[
            ("served.test", &[ip.as_str()]),
            ("refused.test", &[ip.as_str()]),
        ]);
        let on = |host: &str, relay: usize| url(&format!("ws://{host}:{}", net.addr(relay).port()));

        // A `ws` URL: DNS, TCP and the upgrade, no TLS.
        let dialed = dial(
            &on("served.test", 0),
            &Guard::default(),
            &table,
            &budget(),
            Kind::Other,
            MESSAGE_MAX,
        )
        .await
        .unwrap();
        let phases = dialed.phases;
        assert!(
            phases.dns_ms.is_some() && phases.upgrade_ms.is_some(),
            "{phases:?}"
        );
        assert_eq!(phases.tls_ms, None);
        assert_eq!(phases.ms, sum_after_dns(phases), "{phases:?}");

        // 503 with Retry-After: the four kept headers, cut to 64; the failure came after TCP, so it has `ms`.
        let failed = dial(
            &on("refused.test", 1),
            &Guard::default(),
            &table,
            &budget(),
            Kind::Other,
            MESSAGE_MAX,
        )
        .await
        .unwrap_err();
        assert_eq!(failed.reason, DialError::Http(503));
        assert_eq!(failed.peer, Some(net.addr(1)));
        assert_eq!(
            failed.kept,
            Kept {
                retry_after: Some("120".to_owned()),
                server: Some("nginx".to_owned()),
                cf_mitigated: Some("challenge".to_owned()),
                via: Some(via.chars().take(64).collect()),
            }
        );
        assert_eq!(KEPT_CHARS, 64);
        let phases = failed.phases;
        assert!(
            phases.ms.is_some() && phases.upgrade_ms.is_some(),
            "{phases:?}"
        );
        assert_eq!(phases.ms, sum_after_dns(phases), "{phases:?}");
        assert_eq!(
            failed.families.settled().await,
            Outcomes {
                v4: Some(Tcp::Ok),
                v6: None,
            }
        );

        // An IP literal has no DNS; a failure before TCP has no `ms`, no TCP outcome and no kept header.
        let engine: IpAddr = "93.184.215.14".parse().unwrap();
        let literal = Guard::strict().with_engines([engine]);
        let failed = dial(
            &url("wss://93.184.215.14"),
            &literal,
            &table,
            &budget(),
            Kind::Other,
            MESSAGE_MAX,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(failed.reason, DialError::Blocked { .. }),
            "{failed:?}"
        );
        assert_eq!(failed.phases, bigbrotr_net::dial::Phases::default());
        assert_eq!(failed.kept, Kept::default());
        assert_eq!((failed.peer, failed.at_ms), (None, None));
        assert_eq!(failed.families.settled().await, Outcomes::default());
        // A host name that does not resolve: DNS was reached, nothing after it.
        let failed = dial(
            &url("wss://nowhere.test"),
            &Guard::default(),
            &table,
            &budget(),
            Kind::Other,
            MESSAGE_MAX,
        )
        .await
        .unwrap_err();
        assert_eq!(failed.reason, DialError::Dns(Dns::NoName));
        assert!(failed.phases.dns_ms.is_some());
        assert_eq!(
            (failed.phases.tcp_ms, failed.phases.ms),
            (None, None),
            "{failed:?}"
        );
        assert_eq!((failed.peer, failed.at_ms), (None, None));
    }

    /// Property: the outcome of a family is what its attempt met. Sources: RFC 8305 for the order, the connect
    /// results of the operating system, and the Linux errno table (`ENETUNREACH` is 101).
    #[tokio::test]
    async fn family_outcomes() {
        // IPv6 connects before the IPv4 attempt is due: IPv4 is not tried.
        let both = [addr(V4), addr(V6)];
        let mut race = Race::new(&both);
        race.on(Duration::ZERO, Event::Tick);
        assert_eq!(race.on(ms(40), Event::Connected(0)), vec![Action::Use(0)]);
        assert_eq!(
            race.outcomes(),
            Outcomes {
                v4: Some(Tcp::NotTried),
                v6: Some(Tcp::Ok),
            }
        );

        // Both refuse on real sockets: the dial fails with both outcomes, after TCP, with `ms`.
        let (v4, v6) = closed_pair();
        let table = Table::new(&[("closed.test", &["127.0.0.1", "::1"])]);
        let failed = dial(
            &url(&format!(
                "ws://closed.test:{}",
                v4.local_addr().unwrap().port()
            )),
            &Guard::default(),
            &table,
            &budget(),
            Kind::Other,
            MESSAGE_MAX,
        )
        .await
        .unwrap_err();
        assert_eq!(failed.reason, DialError::PortClosed);
        assert_eq!(failed.to_string(), "port-closed");
        // No family connected: no address was used, but the table counted the dial.
        assert_eq!(failed.peer, None);
        assert!(failed.at_ms.is_some());
        assert_eq!(failed.phases.ms, failed.phases.tcp_ms);
        assert!(failed.phases.ms.is_some());
        assert_eq!(
            failed.families.settled().await,
            Outcomes {
                v4: Some(Tcp::PortClosed),
                v6: Some(Tcp::PortClosed),
            }
        );
        drop((v4, v6));

        // ENETUNREACH is `monitor`: a local fault. It never hides the relay evidence of the other family.
        let unreachable = std::io::Error::from_raw_os_error(101);
        assert_eq!(Tcp::of(&unreachable), Tcp::Monitor);
        let mut race = Race::new(&both);
        race.on(Duration::ZERO, Event::Tick);
        race.on(ms(1), Event::Failed(0, Tcp::of(&unreachable)));
        assert_eq!(
            race.on(ms(30), Event::Failed(1, Tcp::PortClosed)),
            vec![Action::Fail]
        );
        let outcomes = race.outcomes();
        assert_eq!(outcomes.v6, Some(Tcp::Monitor));
        assert_eq!(outcomes.reason(), DialError::PortClosed);
        let only_monitor = Outcomes {
            v4: None,
            v6: Some(Tcp::Monitor),
        };
        assert_eq!(only_monitor.reason(), DialError::Monitor);
        assert_eq!(only_monitor.reason().to_string(), "monitor");
        // The other kinds of connect error.
        for (errno, want) in [
            (111, Tcp::PortClosed),
            (110, Tcp::Timeout),
            (113, Tcp::Unreachable),
        ] {
            assert_eq!(
                Tcp::of(&std::io::Error::from_raw_os_error(errno)),
                want,
                "{errno}"
            );
        }
    }

    // The TLS handshake of a `wss` dial, on the TLS front of the tests (tests/common/tls.rs): a loopback TLS server
    // with the leaf of `relay.test`, issued by the test CA, in front of a replay relay.

    /// The events of the replay relay behind the front.
    const FRONT_EVENTS: usize = 5;

    /// A `wss` dial of `relay.test` with `guard`, through a front of its own; returns the dial, the front and its
    /// replay relay, which must outlive the socket, and the corpus of that relay.
    async fn dial_the_front(
        guard: &Guard,
    ) -> (
        Result<bigbrotr_net::dial::Dialed, Box<bigbrotr_net::dial::Failed>>,
        common::tls::Front,
        bigbrotr_replay::Handle,
        Vec<bigbrotr_core::Event>,
    ) {
        let corpus = bigbrotr_replay::fixtures::synthetic(FRONT_EVENTS);
        let net = bigbrotr_replay::Server::spawn(bigbrotr_replay::Config {
            corpus: corpus.clone(),
            relays: 1,
            rate: bigbrotr_replay::Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        })
        .await
        .unwrap();
        let front = common::tls::Front::spawn(common::tls::LEAF, net.addr(0))
            .await
            .unwrap();
        let table = Table::new(&[("relay.test", &["127.0.0.1"])]);
        let relay = url(&format!("wss://relay.test:{}", front.addr.port()));
        let got = dial(&relay, guard, &table, &budget(), Kind::Live, MESSAGE_MAX).await;
        (got, front, net, corpus)
    }

    /// Property: a `wss` dial whose guard trusts the test CA upgrades through the front, and a `REQ` gets every event
    /// of the relay, then `EOSE`. Source of truth: the frame encoding of replay, `["EVENT",<sub>,<event JSON>]` with
    /// the JSON of `Event::to_json`, never tungstenite.
    #[tokio::test]
    async fn wss_through_the_tls_front() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::MaybeTlsStream;
        use tokio_tungstenite::tungstenite::Message;

        let received = Arc::<AtomicU64>::default();
        let guard = Guard::default().with_roots(common::tls::roots());
        let guard = guard.counts(Arc::clone(&received));
        let (got, front, _net, corpus) = dial_the_front(&guard).await;
        // The handshake brought the certificate, before any message.
        let shaken = received.load(Ordering::Relaxed);
        assert!(shaken > 500, "{shaken}");
        let mut socket = got.unwrap().socket;
        assert_eq!(socket.peer, Some(front.addr));
        assert!(
            matches!(socket.ws.get_ref().get_ref(), MaybeTlsStream::Rustls(_)),
            "not a TLS socket"
        );
        socket
            .ws
            .send(Message::text(r#"["REQ","s",{}]"#))
            .await
            .unwrap();
        let mut events = Vec::new();
        loop {
            let message = socket.ws.next().await.unwrap().unwrap();
            let text = message.into_text().unwrap().to_string();
            if text == r#"["EOSE","s"]"# {
                break;
            }
            events.push(text);
        }
        let mut want: Vec<String> = corpus
            .iter()
            .map(|e| {
                format!(
                    r#"["EVENT","s",{}]"#,
                    String::from_utf8(e.to_json()).unwrap()
                )
            })
            .collect();
        events.sort();
        want.sort();
        assert_eq!(want.len(), FRONT_EVENTS);
        assert_eq!(events, want);
        let bytes: usize = want.iter().map(String::len).sum();
        let read = received.load(Ordering::Relaxed) - shaken;
        assert!(read > u64::try_from(bytes).unwrap(), "{read} of {bytes}");
        socket.ws.close(None).await.unwrap();
    }

    /// Property: a `wss` dial times TLS apart from TCP and the upgrade, and `ms` is the sum of the phases it reached;
    /// a handshake that fails has `tls_ms` and no `upgrade_ms` (docs/spec/census.md#check-result).
    #[tokio::test]
    async fn tls_phase() {
        let trusted = Guard::default().with_roots(common::tls::roots());
        let (got, _front, _net, _) = dial_the_front(&trusted).await;
        let phases = got.unwrap().phases;
        let (tcp, tls, upgrade) = (
            phases.tcp_ms.unwrap(),
            phases.tls_ms.unwrap(),
            phases.upgrade_ms.unwrap(),
        );
        assert_eq!(phases.ms, Some(tcp + tls + upgrade), "{phases:?}");

        let (got, _front, _net, _) = dial_the_front(&Guard::default()).await;
        let phases = got.unwrap_err().phases;
        let (tcp, tls) = (phases.tcp_ms.unwrap(), phases.tls_ms.unwrap());
        assert_eq!(phases.upgrade_ms, None, "{phases:?}");
        assert_eq!(phases.ms, Some(tcp + tls), "{phases:?}");
    }

    /// Property: the roots of `Guard::default()` do not hold the test CA, also in a `test-dial` build, so the dial of
    /// the front fails its handshake. Second source: no anchor of `webpki-roots` has the subject of the test CA.
    #[tokio::test]
    async fn default_roots_refuse_the_test_ca() {
        let (got, _front, _net, _) = dial_the_front(&Guard::default()).await;
        let failed = got.unwrap_err();
        assert_eq!(failed.reason, DialError::Tls("unknown issuer"));
        assert_eq!(failed.to_string(), "tls: unknown issuer");

        let test_ca = common::tls::roots();
        let subject = test_ca.roots[0].subject.as_ref();
        assert!(
            subject.windows(16).any(|w| w == b"BigBrotr test CA"),
            "the subject of the test CA"
        );
        assert!(
            webpki_roots::TLS_SERVER_ROOTS
                .iter()
                .all(|anchor| anchor.subject.as_ref() != subject),
            "a webpki root has the subject of the test CA"
        );
    }

    /// Property: a certificate that does not verify for the host fails the dial in the TLS phase with its cause, and
    /// no upgrade starts. The check uses the host name of the URL, never the address dialled. Source of truth: the
    /// certificates of tests/data/tls/README.md: `LEAF` names only `relay.test`, `EXPIRED` ended in 2000, and
    /// `SELF_SIGNED` has no issuer but itself. An IP literal: the unit test `tls_name_of_an_ip_literal` (URL rule R10
    /// refuses a loopback literal before any dial).
    #[tokio::test]
    async fn refused_certificates() {
        use common::tls::{EXPIRED, LEAF, SELF_SIGNED};

        let net = replay(vec![bigbrotr_replay::Hostile::AuthorOnly]).await;
        let guard = Guard::default().with_roots(common::tls::roots());
        let table = Table::new(&[
            ("relay.test", &["127.0.0.1"]),
            ("other.test", &["127.0.0.1"]),
        ]);
        for (cert, host, want) in [
            (LEAF, "other.test", "certificate not valid for the name"),
            (EXPIRED, "relay.test", "certificate expired"),
            (SELF_SIGNED, "relay.test", "unknown issuer"),
        ] {
            let front = common::tls::Front::spawn(cert, net.addr(0)).await.unwrap();
            let relay = url(&format!("wss://{host}:{}", front.addr.port()));
            let failed = dial(&relay, &guard, &table, &budget(), Kind::Live, MESSAGE_MAX)
                .await
                .unwrap_err();
            assert_eq!(failed.reason, DialError::Tls(want), "{want}");
            assert_eq!(failed.peer, Some(front.addr), "{want}");
            let phases = failed.phases;
            assert!(phases.tls_ms.is_some(), "{want}: {phases:?}");
            assert_eq!(phases.upgrade_ms, None, "{want}");
            assert_eq!(
                failed.families.settled().await,
                Outcomes {
                    v4: Some(Tcp::Ok),
                    v6: None,
                },
                "{want}"
            );
        }
        // The control: the same guard and front accept `LEAF` for its own name.
        let front = common::tls::Front::spawn(LEAF, net.addr(0)).await.unwrap();
        let relay = url(&format!("wss://relay.test:{}", front.addr.port()));
        let dialed = dial(&relay, &guard, &table, &budget(), Kind::Live, MESSAGE_MAX).await;
        assert!(dialed.is_ok(), "{dialed:?}");
    }

    /// A TLS server that is not one: it accepts one connection, reads the first record of the client (its
    /// ClientHello), tells `hello`, writes `answer`, then closes (`hold` false) or reads until the client closes.
    /// Returns the bytes read after the ClientHello.
    async fn tls_answer(
        listener: &TcpListener,
        answer: &[u8],
        hold: bool,
        hello: tokio::sync::oneshot::Sender<()>,
    ) -> Vec<u8> {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut record = vec![0u8; 5];
        socket.read_exact(&mut record).await.unwrap();
        assert_eq!(record[0], 0x16, "not a TLS handshake record");
        let len = usize::from(u16::from_be_bytes([record[3], record[4]]));
        record.resize(5 + len, 0);
        socket.read_exact(&mut record[5..]).await.unwrap();
        let _ = hello.send(());
        socket.write_all(answer).await.unwrap();
        let mut rest = Vec::new();
        if hold {
            // The client ends the connection: a reset is an end too.
            let _ = socket.read_to_end(&mut rest).await;
        }
        rest
    }

    /// Property: a relay that answers the ClientHello with bytes that are no valid TLS fails the dial in the TLS
    /// phase, and the dial closes its socket. Source of truth: the record layer of RFC 8446, section 5.1: a record is
    /// a 5-byte header (type, version, length) and at most 2^14 + 256 bytes of body; 0x48 (`H`) is no content type.
    #[tokio::test]
    async fn hostile_tls_answers() {
        let mut oversized = vec![0x16, 0x03, 0x03, 0xff, 0xff];
        oversized.extend_from_slice(&[0; 64]);
        let mut cut = vec![0x16, 0x03, 0x03, 0x00, 0x40];
        cut.extend_from_slice(&[0x02; 10]);
        let cases: [(&str, Vec<u8>, bool, DialError); 3] = [
            (
                "oversized record",
                oversized,
                true,
                DialError::Tls("handshake"),
            ),
            (
                "not TLS",
                b"HTTP/1.1 400 Bad Request\r\ncontent-length: 0\r\n\r\n".to_vec(),
                true,
                DialError::Tls("handshake"),
            ),
            ("cut in a record", cut, false, DialError::Closed),
        ];
        let table = Table::new(&[("relay.test", &["127.0.0.1"])]);
        let guard = Guard::default().with_roots(common::tls::roots());
        for (name, answer, hold, want) in cases {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let relay = url(&format!(
                "wss://relay.test:{}",
                listener.local_addr().unwrap().port()
            ));
            let budget = budget();
            let (hello, _) = tokio::sync::oneshot::channel();
            let (got, _) = tokio::join!(
                dial(&relay, &guard, &table, &budget, Kind::Live, MESSAGE_MAX),
                tls_answer(&listener, &answer, hold, hello),
            );
            let failed = got.unwrap_err();
            assert_eq!(failed.reason, want, "{name}");
            let phases = failed.phases;
            assert!(phases.tls_ms.is_some(), "{name}: {phases:?}");
            assert_eq!(phases.upgrade_ms, None, "{name}");
            assert_eq!(
                phases.ms,
                Some(phases.tcp_ms.unwrap() + phases.tls_ms.unwrap()),
                "{name}"
            );
        }
    }

    /// Property: a handshake that stalls ends at the open timeout as `timeout` in the TLS phase: DNS and the open
    /// together take `OPEN_TIMEOUT`. Source of truth: the open timeout of docs/spec/census.md#checks (clearnet 10 s),
    /// on the paused clock, which moves only to the next timer.
    #[tokio::test(start_paused = true)]
    async fn stalled_handshake_times_out() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let relay = url(&format!(
            "wss://relay.test:{}",
            listener.local_addr().unwrap().port()
        ));
        let table = Table::new(&[("relay.test", &["127.0.0.1"])]);
        let guard = Guard::default().with_roots(common::tls::roots());
        let budget = budget();
        let (hello, _) = tokio::sync::oneshot::channel();
        let (got, _) = tokio::join!(
            dial(&relay, &guard, &table, &budget, Kind::Live, MESSAGE_MAX),
            tls_answer(&listener, b"", true, hello),
        );
        let failed = got.unwrap_err();
        assert_eq!(failed.reason, DialError::Timeout);
        let phases = failed.phases;
        assert_eq!(phases.upgrade_ms, None, "{phases:?}");
        assert_eq!(
            phases.ms,
            Some(phases.tcp_ms.unwrap() + phases.tls_ms.unwrap()),
            "{phases:?}"
        );
        assert_eq!(
            phases.dns_ms.unwrap() + phases.ms.unwrap(),
            10_000,
            "{phases:?}"
        );
        assert_eq!(bigbrotr_net::dial::OPEN_TIMEOUT, Duration::from_secs(10));
    }

    /// Property: a dial dropped in the middle of its handshake closes its socket and gives back its socket place.
    /// Sources of truth: the relay side of the socket, which reads the end of the connection, and the cap of
    /// `Kind::Other` places on an address, `OTHER_SOCKETS`, which all return.
    #[tokio::test]
    async fn cancel_during_handshake() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let relay = url(&format!("wss://relay.test:{}", at.port()));
        let table = Table::new(&[("relay.test", &["127.0.0.1"])]);
        let guard = Guard::default().with_roots(common::tls::roots());
        let budget = budget();
        let (hello, heard) = tokio::sync::oneshot::channel();
        let relay_side = async {
            let rest = tls_answer(&listener, b"", true, hello).await;
            assert_eq!(
                rest,
                Vec::<u8>::new(),
                "the dial sent more than its ClientHello"
            );
        };
        let dialing = async {
            tokio::select! {
                got = dial(&relay, &guard, &table, &budget, Kind::Other, MESSAGE_MAX) => {
                    panic!("the handshake ended: {got:?}")
                }
                _ = heard => {}
            }
        };
        // The relay side returns only when the dropped dial has closed the socket.
        tokio::join!(dialing, relay_side);
        let places: Vec<_> = (0..bigbrotr_net::addr::OTHER_SOCKETS)
            .map(|_| budget.socket(at.ip(), Kind::Other))
            .collect();
        assert!(
            places.iter().all(Option::is_some),
            "a place was not returned"
        );
        assert!(budget.socket(at.ip(), Kind::Other).is_none(), "the cap");
    }

    /// Property: only test code gives a guard other roots, so a release build trusts the `webpki-roots` roots alone
    /// (docs/spec/census.md#dial-guard). Sources: the files of every crate, and the `cfg` of `Guard::with_roots`,
    /// which leaves the method out of every build without `test` or `test-dial`.
    #[test]
    fn only_tests_give_roots() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut files = Vec::new();
        for krate in std::fs::read_dir(root.join("crates")).unwrap() {
            let src = krate.unwrap().path().join("src");
            if src.is_dir() {
                rust_files(&src, &mut files);
            }
        }
        let mut callers = Vec::new();
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            if text.contains("with_roots") {
                callers.push(
                    file.strip_prefix(&root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
        assert_eq!(callers, vec![ALLOWED.to_owned()]);
        let dial_rs = std::fs::read_to_string(root.join(ALLOWED)).unwrap();
        let lines: Vec<&str> = dial_rs.lines().collect();
        let at = lines
            .iter()
            .position(|l| l.contains("fn with_roots"))
            .unwrap();
        assert_eq!(
            lines[at - 1].trim(),
            r#"#[cfg(any(test, feature = "test-dial"))]"#
        );
        assert_eq!(
            dial_rs.matches("with_roots").count(),
            1,
            "dial.rs calls with_roots"
        );
    }

    /// A socket bound and not listening on one port of 127.0.0.1 and of ::1: a connect to either is refused.
    fn closed_pair() -> (tokio::net::TcpSocket, tokio::net::TcpSocket) {
        loop {
            let v4 = tokio::net::TcpSocket::new_v4().unwrap();
            v4.bind(addr("127.0.0.1:0")).unwrap();
            let port = v4.local_addr().unwrap().port();
            let v6 = tokio::net::TcpSocket::new_v6().unwrap();
            if v6
                .bind(SocketAddr::new("::1".parse().unwrap(), port))
                .is_ok()
            {
                return (v4, v6);
            }
        }
    }

    /// Property: an attempt that lost runs on after the dial returned and is closed with no byte sent: no TLS, no
    /// upgrade. Its outcome comes when it ends. Source: the bytes the listener reads, and the kernel, which drops a
    /// SYN to a listener whose accept queue is full and takes its retry once there is room.
    #[tokio::test]
    async fn loser_runs_on_without_tls() {
        let (v6, v4) = full_v6_beside_v4();
        let port = v4.local_addr().unwrap().port();
        // The one place of the IPv6 accept queue is taken: the SYN of the dial is dropped and IPv4 wins at 250 ms.
        let filler = std::net::TcpStream::connect(v6.local_addr().unwrap()).unwrap();
        let table = Table::new(&[("late.test", &["::1", "127.0.0.1"])]);
        let relay = url(&format!("ws://late.test:{port}"));
        let (guard, budget) = (Guard::default(), budget());
        let (got, _) = tokio::join!(
            dial(&relay, &guard, &table, &budget, Kind::Other, MESSAGE_MAX),
            answer_once(&v4, b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n"),
        );
        let failed = got.unwrap_err();
        assert_eq!(failed.reason, DialError::Http(404));
        // Room in the queue: the retried SYN connects the loser, which closes at once.
        let (queued, _) = v6.accept().await.unwrap();
        drop((queued, filler));
        let outcomes = failed.families.settled().await;
        assert_eq!(
            outcomes,
            Outcomes {
                v4: Some(Tcp::Ok),
                v6: Some(Tcp::Ok),
            }
        );
        let (mut late, _) = v6.accept().await.unwrap();
        let mut sent = Vec::new();
        late.read_to_end(&mut sent).await.unwrap();
        assert_eq!(sent, Vec::<u8>::new(), "the loser sent bytes");
    }

    /// A listener on ::1 with an accept queue of one place, and a listener on the same port of 127.0.0.1.
    fn full_v6_beside_v4() -> (TcpListener, TcpListener) {
        loop {
            let v6 = tokio::net::TcpSocket::new_v6().unwrap();
            v6.bind(addr("[::1]:0")).unwrap();
            let port = v6.local_addr().unwrap().port();
            let v4 = tokio::net::TcpSocket::new_v4().unwrap();
            if v4
                .bind(SocketAddr::new("127.0.0.1".parse().unwrap(), port))
                .is_ok()
            {
                return (v6.listen(0).unwrap(), v4.listen(16).unwrap());
            }
        }
    }
}
