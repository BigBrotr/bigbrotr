//! The dial guard. Sources of truth: the vector tables of docs/spec/census.md#dial-guard and
//! docs/spec/collect.md#dial-guard (one test per v0.1 row), the address table of `core::url` for the blocks, RFC 8305
//! for the race, and real sockets on loopback (`test-dial` builds) for what reaches the wire.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

// The tests sit in `mod dial` so that their names are `dial::<name>`, the names of the issue and of the filter
// `cargo test -p bigbrotr-net dial::`.
mod dial {
    use std::collections::HashMap;
    use std::io::ErrorKind;
    use std::net::{IpAddr, SocketAddr};
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::time::Duration;

    use bigbrotr_core::url::{Block, HostError, RelayUrl, Special, UrlError, blocked, canonical};
    use bigbrotr_net::addr::{Kind, TokioClock};
    use bigbrotr_net::dial::{
        ATTEMPT_DELAY, Action, DialError, Dns, Event, Family, Guard, HostResolver, KEPT_CHARS,
        Kept, Limits, Outcomes, Race, Resolve, Tcp, Why, dial,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    const LIMITS: Limits = Limits {
        max_event_size: 512 * 1024,
    };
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
        // Before v0.5 an overlay URL is refused before any dial; its name never reaches a resolver.
        let table = Table::new(&[(ONION, &["93.184.215.14"])]);
        for scheme in ["ws", "wss"] {
            let got = resolve(&Guard::strict(), &format!("{scheme}://{ONION}"), &table).await;
            assert_eq!(got, Err(DialError::NotApplicable));
        }
        assert_eq!(table.asked(ONION), 0);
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
    #[cfg_attr(not(feature = "test-dial"), ignore = "needs the feature test-dial")]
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
            dial(&relay, &guard, &table, &budget, Kind::Live, LIMITS),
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
    #[cfg_attr(not(feature = "test-dial"), ignore = "needs the feature test-dial")]
    async fn no_upgrade_after_3xx() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let table = Table::new(&[("relay.test", &["127.0.0.1"])]);
        let relay = url(&format!("ws://relay.test:{port}"));
        let guard = Guard::default();
        let budget = budget();
        let (got, head) = tokio::join!(
            dial(&relay, &guard, &table, &budget, Kind::Live, LIMITS),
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
        let err = dial(&relay, &guard, &table, &budget(), Kind::Live, LIMITS)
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
        // Every other port of the engine host is refused too, in both builds.
        let other_port = SocketAddr::new(engine.ip(), engine.port().wrapping_add(1));
        let relay = url(&format!("ws://clickhouse.test:{}", other_port.port()));
        assert_eq!(
            dial(&relay, &guard, &table, &budget(), Kind::Live, LIMITS)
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
            cfg!(feature = "test-dial") && engine.ip().is_loopback()
        );
    }

    #[test]
    fn strict_ignores_test_dial() {
        let loopback = addr("127.0.0.1:7777");
        assert!(Guard::strict().check(loopback).is_err());
        assert_eq!(
            Guard::default().check(loopback).is_ok(),
            cfg!(feature = "test-dial")
        );
        // The allow list of test-dial is loopback and the Compose network, nothing else.
        for other in [
            "10.0.0.5:7777",
            "192.168.1.1:7777",
            "[fe80::1]:7777",
            "100.64.1.1:7777",
        ] {
            assert!(Guard::default().check(addr(other)).is_err(), "{other}");
        }
        assert_eq!(
            Guard::default().check(addr("172.18.0.3:7777")).is_ok(),
            cfg!(feature = "test-dial")
        );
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
    #[cfg_attr(not(feature = "test-dial"), ignore = "needs the feature test-dial")]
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
            dial(&relay, &guard, &table, &budget, Kind::Live, LIMITS),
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

    #[tokio::test]
    #[cfg_attr(not(feature = "test-dial"), ignore = "needs the feature test-dial")]
    async fn upgrades_on_a_replay_relay() {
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
        let mut socket = dial(
            &relay,
            &Guard::default(),
            &table,
            &budget(),
            Kind::Live,
            LIMITS,
        )
        .await
        .unwrap()
        .socket;
        assert_eq!(socket.peer, at);
        // The send buffer of docs/spec/flow.md#path, step 2: 1 MiB, never the unbounded library default.
        assert_eq!(socket.ws.get_config().max_write_buffer_size, 1024 * 1024);
        socket.ws.close(None).await.unwrap();
    }

    /// Property: a frame that the relay writes at once after its `101` answer is the first message read from the
    /// dialled socket, and the socket then writes and reads in turn. Source of truth: the frame encoding of replay,
    /// its own code and not tungstenite; an `AuthorOnly` relay challenges each connection first with
    /// `["AUTH","replay-<relay>-<connection>"]`, and answers a `REQ` on its empty corpus with one `EOSE`.
    #[tokio::test]
    #[cfg_attr(not(feature = "test-dial"), ignore = "needs the feature test-dial")]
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
            LIMITS,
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

    #[test]
    fn message_limit_is_event_size_and_1_kib() {
        assert_eq!(LIMITS.message(), 513 * 1024);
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
    #[cfg_attr(not(feature = "test-dial"), ignore = "needs the feature test-dial")]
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
            LIMITS,
        )
        .await
        .unwrap();
        assert_eq!(dialed.family, Family::V4);
        assert_eq!(dialed.socket.peer, v4);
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
    /// headers, each cut to 64 characters.
    #[tokio::test]
    #[cfg_attr(not(feature = "test-dial"), ignore = "needs the feature test-dial")]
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
            LIMITS,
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
            LIMITS,
        )
        .await
        .unwrap_err();
        assert_eq!(failed.reason, DialError::Http(503));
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
            LIMITS,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(failed.reason, DialError::Blocked { .. }),
            "{failed:?}"
        );
        assert_eq!(failed.phases, bigbrotr_net::dial::Phases::default());
        assert_eq!(failed.kept, Kept::default());
        assert_eq!(failed.families.settled().await, Outcomes::default());
        // A host name that does not resolve: DNS was reached, nothing after it.
        let failed = dial(
            &url("wss://nowhere.test"),
            &Guard::default(),
            &table,
            &budget(),
            Kind::Other,
            LIMITS,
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
    }

    /// Property: the outcome of a family is what its attempt met. Sources: RFC 8305 for the order, the connect
    /// results of the operating system, and the Linux errno table (`ENETUNREACH` is 101).
    #[tokio::test]
    #[cfg_attr(not(feature = "test-dial"), ignore = "needs the feature test-dial")]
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
            LIMITS,
        )
        .await
        .unwrap_err();
        assert_eq!(failed.reason, DialError::PortClosed);
        assert_eq!(failed.to_string(), "port-closed");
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
    #[cfg_attr(not(feature = "test-dial"), ignore = "needs the feature test-dial")]
    async fn loser_runs_on_without_tls() {
        let (v6, v4) = full_v6_beside_v4();
        let port = v4.local_addr().unwrap().port();
        // The one place of the IPv6 accept queue is taken: the SYN of the dial is dropped and IPv4 wins at 250 ms.
        let filler = std::net::TcpStream::connect(v6.local_addr().unwrap()).unwrap();
        let table = Table::new(&[("late.test", &["::1", "127.0.0.1"])]);
        let relay = url(&format!("ws://late.test:{port}"));
        let (guard, budget) = (Guard::default(), budget());
        let (got, _) = tokio::join!(
            dial(&relay, &guard, &table, &budget, Kind::Other, LIMITS),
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
