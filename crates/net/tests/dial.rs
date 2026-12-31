//! The guard that every connection goes through: what no relay may reach by a name or an address, one lookup for each
//! connection, the race of the two address families, and the TLS checks. Sources of truth: the address blocks of the
//! IANA registries, typed here; RFC 8305 for the race; RFC 8446 for the records; real sockets on loopback, which the
//! `test-dial` build lets through, for what reaches the wire.

// clippy.toml allows these in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::url::{Block, HostError, RelayUrl, Special, UrlError, blocked, canonical};
use bigbrotr_net::addr::{Kind, OTHER_SOCKETS, Table as Budget, TokioClock};
use bigbrotr_net::dial::{
    Action, DialError, Dialed, Dns, Event, Failed, Family, Guard, HostResolver, Kept, Outcomes,
    Phases, Race, Resolve, Tcp, Why, dial,
};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_replay::{Header, Hostile, Refusal};
use common::actor::{config, replay};
use common::tls::{EXPIRED, Front, LEAF, SELF_SIGNED, roots};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;

const MESSAGE_MAX: usize = 513 * 1024;
const ONION: &str = "oxtrdevav64z64yb7x6rjg4ntzqjhedm5b5zjqulugknhzr46ny2qbad.onion";

/// A per-address table of its own, so no test waits on the opens of another.
fn budget() -> Budget {
    Budget::new(Arc::new(TokioClock::default()), &NetMetrics::default())
}

/// A dial of `relay` on a table of its own.
async fn dialled(relay: &str, guard: &Guard, names: &Table) -> Result<Dialed, Box<Failed>> {
    dial(
        &url(relay),
        guard,
        names,
        &budget(),
        Kind::Other,
        MESSAGE_MAX,
    )
    .await
}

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

/// What the guard of a build lets a dial of `relay` go to.
async fn resolve(guard: &Guard, relay: &str, names: &Table) -> Result<Vec<SocketAddr>, DialError> {
    guard.resolve(&url(relay), names).await
}

/// A name whose addresses are all public is dialled at them, and one blocked address among them stops the dial, whatever
/// form it has: a relay that points its name into the network of the user reaches nothing there.
#[tokio::test]
async fn no_name_leads_into_a_private_network() {
    const NAME: &str = "wss://relay.example.com";
    for (ip, at) in [
        ("93.184.215.14", "93.184.215.14:443"),
        ("2a01:4f8::1", "[2a01:4f8::1]:443"),
    ] {
        let names = Table::new(&[("relay.example.com", &[ip])]);
        let got = resolve(&Guard::strict(), NAME, &names).await;
        assert_eq!(got, Ok(vec![addr(at)]));
    }
    for (ips, first) in [
        (&["10.1.2.3"][..], "10.1.2.3"),
        (&["127.0.0.1"], "127.0.0.1"),
        (&["93.184.215.14", "127.0.0.1"], "127.0.0.1"),
        (&["10.0.0.5", "93.184.215.14"], "10.0.0.5"),
        (&["::ffff:192.168.1.1"], "::ffff:192.168.1.1"),
        (&["64:ff9b::a00:1"], "64:ff9b::a00:1"),
        (&["fe80::1"], "fe80::1"),
        (&["fec0::1"], "fec0::1"),
        (&["3fff::1"], "3fff::1"),
        (&["2002:c0a8:101::1"], "2002:c0a8:101::1"),
        (&["100.64.1.1"], "100.64.1.1"),
        (&["203.0.113.45"], "203.0.113.45"),
    ] {
        let names = Table::new(&[("relay.example.com", ips)]);
        let got = resolve(&Guard::strict(), NAME, &names).await.unwrap_err();
        let want = DialError::Blocked {
            addr: SocketAddr::new(first.parse().unwrap(), 443),
            why: Why::Table(block_of(first)),
        };
        assert_eq!(got, want, "{ips:?}");
        assert_eq!(got.to_string(), "blocked-address");
        assert_eq!(names.asked("relay.example.com"), 1);
    }
    // An address inside another one is the block of the inner one.
    assert_eq!(block_of("::ffff:192.168.1.1"), block_of("192.168.1.1"));
    assert_eq!(block_of("64:ff9b::a00:1"), block_of("10.0.0.1"));
}

/// An address in the URL itself is refused in each form that a URL can give it, before the relay is stored and again by the
/// guard; a public one is dialled with no lookup.
#[tokio::test]
async fn no_address_in_a_url_is_private() {
    for (relay, ip, what) in [
        ("wss://2130706433", "127.0.0.1", "loopback"),
        ("wss://0x7f.0.0.1", "127.0.0.1", "loopback"),
        ("wss://0177.0.0.1", "127.0.0.1", "loopback"),
        ("wss://127.1", "127.0.0.1", "loopback"),
        (
            "wss://[::ffff:192.168.1.1]",
            "::ffff:192.168.1.1",
            "private",
        ),
        ("wss://[64:ff9b::a00:1]", "64:ff9b::a00:1", "private"),
        ("wss://[2002:c0a8:101::1]", "2002:c0a8:101::1", "6to4"),
        ("wss://[fe80::1]", "fe80::1", "link-local"),
        ("wss://100.64.1.1", "100.64.1.1", "shared"),
    ] {
        let block = block_of(ip);
        assert_eq!(block.what, what);
        let special = UrlError::Special(Special::Address(block));
        assert_eq!(canonical(relay), Err(special), "{relay}");
        let target = SocketAddr::new(ip.parse().unwrap(), 443);
        let refused = DialError::Blocked {
            addr: target,
            why: Why::Table(block),
        };
        assert_eq!(Guard::strict().check(target), Err(refused));
    }
    let zone = canonical("wss://[fe80::1%25eth0]");
    assert_eq!(zone, Err(UrlError::Host(HostError::ZoneId)));

    let names = Table::new(&[("93.184.215.14", &["127.0.0.1"])]);
    let got = resolve(&Guard::strict(), "wss://93.184.215.14:7777", &names).await;
    assert_eq!(got, Ok(vec![addr("93.184.215.14:7777")]));
    assert_eq!(names.asked("93.184.215.14"), 0);
}

/// The databases of the installation are never dialled, on any port of their address and in any form of it, also when that
/// address is a public one. The next address is not theirs.
#[tokio::test]
async fn no_relay_is_an_engine() {
    let engine: IpAddr = "93.184.215.14".parse().unwrap();
    let guard = Guard::strict().with_engines([engine]);
    let names = Table::new(&[
        ("relay.example.com", &["93.184.215.14"]),
        ("other.example.com", &["93.184.215.15"]),
    ]);
    let refused = |addr| {
        let why = Why::Engine;
        DialError::Blocked { addr, why }
    };
    for port in [8123, 9000, 9004, 9005, 8443, 9440, 443] {
        let got = resolve(&guard, &format!("wss://relay.example.com:{port}"), &names).await;
        assert_eq!(got, Err(refused(SocketAddr::new(engine, port))));
    }
    let other = resolve(&guard, "wss://other.example.com:9000", &names).await;
    assert_eq!(other, Ok(vec![addr("93.184.215.15:9000")]));
    for form in [
        "[::ffff:93.184.215.14]:8123",
        "[64:ff9b::5db8:d70e]:8123",
        "[::ffff:93.184.215.14]:9005",
        "[64:ff9b::5db8:d70e]:9000",
    ] {
        assert_eq!(guard.check(addr(form)), Err(refused(addr(form))));
    }

    // On a socket: an engine on loopback, which the guard of a test build lets a dial reach otherwise.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    assert!(Guard::default().check(at).is_ok());
    let guard = Guard::default().with_engines([at.ip()]);
    let names = Table::new(&[("clickhouse.test", &["127.0.0.1"])]);
    let relay = format!("ws://clickhouse.test:{}", at.port());
    let failed = dialled(&relay, &guard, &names).await.unwrap_err();
    assert_eq!(failed.reason, refused(at));
    no_more_connections(listener);
}

/// The relay that this installation serves gets no lookup and no connection from it; another path of its host is another
/// relay.
#[tokio::test]
async fn own_relay_is_not_dialled() {
    let names = Table::new(&[("own.test", &["127.0.0.1"])]);
    let own = "ws://own.test:7777/relay";
    let guard = Guard::default().with_own(Some(url(own)));
    let failed = dialled(own, &guard, &names).await.unwrap_err();
    assert_eq!(failed.reason, DialError::NotApplicable);
    assert_eq!(names.asked("own.test"), 0);
    assert!(resolve(&guard, "ws://own.test:7777/", &names).await.is_ok());
}

/// With Tor off an onion name is not dialled and never looked up, and no connection of the budget is spent on it. The
/// resolver would answer with the address of a listener.
#[tokio::test]
async fn onion_with_tor_off() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (names, budget) = (Table::new(&[(ONION, &["127.0.0.1"])]), budget());
    let mut counted = budget.new_connections();
    for scheme in ["ws", "wss"] {
        let relay = url(&format!("{scheme}://{ONION}:{port}"));
        for kind in [Kind::Live, Kind::Other] {
            let guard = Guard::default();
            let failed = dial(&relay, &guard, &names, &budget, kind, MESSAGE_MAX).await;
            let failed = failed.unwrap_err();
            assert_eq!(failed.reason, DialError::NotApplicable);
            assert_eq!(failed.reason.reason(), CheckReason::NotApplicable);
            assert_eq!((failed.phases, failed.at_ms), (Phases::default(), None));
        }
    }
    assert_eq!(names.asked(ONION), 0);
    assert!(counted.try_recv().is_err(), "a connection was counted");
    no_more_connections(listener);
}

/// A name is looked up once for a connection, and only the checked answers are dialled: a name that answers a public
/// address first and a private one after it reaches the first alone, and no other attempt starts when that one fails.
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

/// The same on sockets: the name answers 127.0.0.1 first and 127.0.0.2 on a second query, and both listen.
#[tokio::test]
async fn rebind_dials_the_first_answer() {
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

/// No redirect of an upgrade is followed: it would lead a dial past the guard.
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

/// What a build with `test-dial` lets through is loopback and the Compose network alone, and the guard of a release has
/// no part in it.
#[test]
fn strict_ignores_test_dial() {
    let loopback = addr("127.0.0.1:7777");
    assert!(Guard::strict().check(loopback).is_err());
    assert!(Guard::default().check(loopback).is_ok());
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

/// IPv6 goes first, IPv4 250 ms after it or as soon as it failed, and one attempt for each family; the first that
/// connects is used, and the loser is closed with no byte sent.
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

/// The ClientHello names the host of the URL.
#[tokio::test]
async fn sni_is_the_host_name() {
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

/// A frame that the relay writes at once after its `101` answer is the first message read from the socket, which then
/// writes and reads in turn. The relay challenges each connection first, and has no event.
#[tokio::test]
async fn first_frame_after_upgrade_arrives() {
    let net = replay(config(Vec::new(), 0, vec![Hostile::AuthorOnly])).await;
    let names = Table::new(&[("replay.test", &["127.0.0.1"])]);
    let relay = format!("ws://replay.test:{}", net.addr(0).port());
    let dialed = dialled(&relay, &Guard::default(), &names).await.unwrap();
    let mut socket = dialed.socket;
    assert_eq!(socket.peer, Some(net.addr(0)));
    let challenge = socket.ws.next().await.unwrap().unwrap();
    assert_eq!(challenge, Message::text(r#"["AUTH","replay-0-0"]"#));
    let ask = Message::text(r#"["REQ","s",{"kinds":[1]}]"#);
    socket.ws.send(ask).await.unwrap();
    let end = socket.ws.next().await.unwrap().unwrap();
    assert_eq!(end, Message::text(r#"["EOSE","s"]"#));
    socket.ws.close(None).await.unwrap();
}

/// The resolver of the binary on this host. `localhost` is in /etc/hosts and RFC 6761 makes it loopback, so its answer is
/// known with no DNS server; the guard refuses it.
#[tokio::test]
async fn host_resolver_answers() {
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

// Only `dial.rs` opens a socket, so no code goes around the guard.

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

// What a dial tells of itself: the check `open` of the census stores it.

/// `ms` is the sum of the phases after DNS; a phase not used counts nothing.
fn sum_after_dns(p: Phases) -> Option<u32> {
    Some(p.tcp_ms? + p.tls_ms.unwrap_or(0) + p.upgrade_ms?)
}

/// A name whose IPv6 address refuses TCP and whose IPv4 address serves is dialled on IPv4, and each family has the outcome
/// that the operating system gave.
#[tokio::test]
async fn both_families() {
    let net = replay(config(Vec::new(), 0, vec![Hostile::BrokenAaaa])).await;
    let (host, v6, v4) = net.broken_aaaa(0).unwrap();
    let (v6_ip, v4_ip) = (v6.ip().to_string(), v4.ip().to_string());
    let names = Table::new(&[(host.as_str(), &[v6_ip.as_str(), v4_ip.as_str()])]);
    let relay = format!("ws://{host}:{}", v4.port());
    let dialed = dialled(&relay, &Guard::default(), &names).await.unwrap();
    assert_eq!(dialed.family, Some(Family::V4));
    assert_eq!(dialed.socket.peer, Some(v4));
    let phases = dialed.phases;
    assert!(phases.dns_ms.is_some() && phases.tls_ms.is_none());
    assert_eq!(phases.ms, sum_after_dns(phases), "{phases:?}");
    let outcomes = Outcomes {
        v4: Some(Tcp::Ok),
        v6: Some(Tcp::PortClosed),
    };
    assert_eq!(dialed.families.settled().await, outcomes);
    assert_eq!(names.asked(&host), 1);
}

/// A phase that a dial did not reach has no time. An answer other than 101 keeps four headers, each cut to 64 characters. A
/// dial that failed after TCP names the address that it reached; one that failed before names none.
#[tokio::test]
async fn phases_and_headers() {
    let via = format!("1.1 {}", "v".repeat(96));
    let refusal = Refusal::Upgrade {
        status: 503,
        retry_after_s: Some(120),
        headers: vec![
            (Header::Server, "nginx".to_owned()),
            (Header::CfMitigated, "challenge".to_owned()),
            (Header::Via, via.clone()),
        ],
    };
    let net = replay(config(Vec::new(), 0, vec![Hostile::Refuse(refusal)])).await;
    let names = Table::new(&[("refused.test", &["127.0.0.1"])]);
    let relay = format!("ws://refused.test:{}", net.addr(0).port());
    let guard = Guard::default();
    let failed = dialled(&relay, &guard, &names).await.unwrap_err();
    assert_eq!(failed.reason, DialError::Http(503));
    assert_eq!(failed.peer, Some(net.addr(0)));
    let kept = Kept {
        retry_after: Some("120".to_owned()),
        server: Some("nginx".to_owned()),
        cf_mitigated: Some("challenge".to_owned()),
        via: Some(via[..64].to_owned()),
    };
    assert_eq!(failed.kept, kept);
    let phases = failed.phases;
    assert!(phases.ms.is_some() && phases.upgrade_ms.is_some());
    assert_eq!(phases.ms, sum_after_dns(phases), "{phases:?}");
    let outcomes = Outcomes {
        v4: Some(Tcp::Ok),
        v6: None,
    };
    assert_eq!(failed.families.settled().await, outcomes);

    // Refused before any connection.
    let literal = Guard::strict().with_engines(["93.184.215.14".parse().unwrap()]);
    let failed = dialled("wss://93.184.215.14", &literal, &names).await;
    let failed = failed.unwrap_err();
    assert!(matches!(failed.reason, DialError::Blocked { .. }));
    assert_eq!((failed.phases, failed.kept), Default::default());
    assert_eq!((failed.peer, failed.at_ms), (None, None));
    assert_eq!(failed.families.settled().await, Outcomes::default());
    // A name with no address: only DNS was reached.
    let failed = dialled("wss://nowhere.test", &guard, &names).await;
    let failed = failed.unwrap_err();
    assert_eq!(failed.reason, DialError::Dns(Dns::NoName));
    assert!(failed.phases.dns_ms.is_some());
    assert_eq!((failed.phases.tcp_ms, failed.phases.ms), (None, None));
    assert_eq!((failed.peer, failed.at_ms), (None, None));
}

/// The outcome of a family is what its attempt met. A fault of this host is `monitor` and never hides what the other family
/// says of the relay. The numbers of the errors are those of Linux.
#[tokio::test]
async fn family_outcomes() {
    // IPv6 connects before the IPv4 attempt is due.
    let both = [addr(V4), addr(V6)];
    let mut race = Race::new(&both);
    race.on(Duration::ZERO, Event::Tick);
    assert_eq!(race.on(ms(40), Event::Connected(0)), vec![Action::Use(0)]);
    let outcomes = Outcomes {
        v4: Some(Tcp::NotTried),
        v6: Some(Tcp::Ok),
    };
    assert_eq!(race.outcomes(), outcomes);

    // Both refuse, on sockets.
    let (v4, v6) = closed_pair();
    let names = Table::new(&[("closed.test", &["127.0.0.1", "::1"])]);
    let relay = format!("ws://closed.test:{}", v4.local_addr().unwrap().port());
    let failed = dialled(&relay, &Guard::default(), &names).await;
    let failed = failed.unwrap_err();
    assert_eq!(failed.reason, DialError::PortClosed);
    assert_eq!(failed.to_string(), "port-closed");
    // No address was used, but the table counted the dial.
    assert!(failed.peer.is_none() && failed.at_ms.is_some());
    assert!(failed.phases.ms.is_some());
    assert_eq!(failed.phases.ms, failed.phases.tcp_ms);
    let outcomes = Outcomes {
        v4: Some(Tcp::PortClosed),
        v6: Some(Tcp::PortClosed),
    };
    assert_eq!(failed.families.settled().await, outcomes);
    drop((v4, v6));

    for (errno, want) in [
        (101, Tcp::Monitor),
        (110, Tcp::Timeout),
        (111, Tcp::PortClosed),
        (113, Tcp::Unreachable),
    ] {
        let error = std::io::Error::from_raw_os_error(errno);
        assert_eq!(Tcp::of(&error), want, "{errno}");
    }
    let mut race = Race::new(&both);
    race.on(Duration::ZERO, Event::Tick);
    race.on(ms(1), Event::Failed(0, Tcp::Monitor));
    let end = race.on(ms(30), Event::Failed(1, Tcp::PortClosed));
    assert_eq!(end, vec![Action::Fail]);
    assert_eq!(race.outcomes().v6, Some(Tcp::Monitor));
    assert_eq!(race.outcomes().reason(), DialError::PortClosed);
    let ours = Outcomes {
        v4: None,
        v6: Some(Tcp::Monitor),
    };
    assert_eq!(ours.reason(), DialError::Monitor);
}

// The TLS handshake: a front with the leaf of `relay.test`, issued by the test CA, before a replay relay
// (tests/data/tls/README.md).

/// A `wss` dial goes through TLS, which is timed apart from TCP and the upgrade; every byte that the relay sent counts, the
/// certificate too, and a question gets every event of the relay.
#[tokio::test]
async fn wss_through_the_tls_front() {
    let corpus = synthetic(5);
    let net = replay(config(corpus.clone(), 1, Vec::new())).await;
    let front = Front::spawn(LEAF, net.addr(0)).await.unwrap();
    let names = Table::new(&[("relay.test", &["127.0.0.1"])]);
    let relay = format!("wss://relay.test:{}", front.addr.port());
    let received = Arc::<AtomicU64>::default();
    let guard = Guard::default().with_roots(roots());
    let guard = guard.counts(Arc::clone(&received));
    let dialed = dialled(&relay, &guard, &names).await.unwrap();
    let phases = dialed.phases;
    assert!(phases.tls_ms.is_some());
    assert_eq!(phases.ms, sum_after_dns(phases), "{phases:?}");
    let shaken = received.load(Ordering::Relaxed);
    assert!(shaken > 500, "{shaken}");

    let mut socket = dialed.socket;
    assert_eq!(socket.peer, Some(front.addr));
    let ask = Message::text(r#"["REQ","s",{}]"#);
    socket.ws.send(ask).await.unwrap();
    let mut events = Vec::new();
    loop {
        let message = socket.ws.next().await.unwrap().unwrap();
        let text = message.into_text().unwrap().to_string();
        if text == r#"["EOSE","s"]"# {
            break;
        }
        events.push(text);
    }
    let event = |e: &bigbrotr_core::Event| {
        let json = String::from_utf8(e.to_json()).unwrap();
        format!(r#"["EVENT","s",{json}]"#)
    };
    let mut want: Vec<String> = corpus.iter().map(event).collect();
    events.sort();
    want.sort();
    assert_eq!(events, want);
    let bytes: usize = want.iter().map(String::len).sum();
    let read = received.load(Ordering::Relaxed) - shaken;
    assert!(read > u64::try_from(bytes).unwrap(), "{read} of {bytes}");
    socket.ws.close(None).await.unwrap();
}

/// A certificate that does not verify for the host of the URL fails the dial with its cause, before any upgrade; the address
/// dialled plays no part. The roots of a release do not hold the test CA, also in a build with `test-dial`.
#[tokio::test]
async fn refused_certificates() {
    let net = replay(config(Vec::new(), 1, Vec::new())).await;
    let names = Table::new(&[
        ("relay.test", &["127.0.0.1"]),
        ("other.test", &["127.0.0.1"]),
    ]);
    let ours = Guard::default().with_roots(roots());
    for (cert, host, guard, want) in [
        (
            LEAF,
            "other.test",
            &ours,
            "certificate not valid for the name",
        ),
        (EXPIRED, "relay.test", &ours, "certificate expired"),
        (SELF_SIGNED, "relay.test", &ours, "unknown issuer"),
        (LEAF, "relay.test", &Guard::default(), "unknown issuer"),
    ] {
        let front = Front::spawn(cert, net.addr(0)).await.unwrap();
        let relay = format!("wss://{host}:{}", front.addr.port());
        let failed = dialled(&relay, guard, &names).await.unwrap_err();
        assert_eq!(failed.reason, DialError::Tls(want));
        assert_eq!(failed.to_string(), format!("tls: {want}"));
        assert_eq!(failed.peer, Some(front.addr), "{want}");
        let phases = failed.phases;
        let (tcp, tls) = (phases.tcp_ms.unwrap(), phases.tls_ms.unwrap());
        assert_eq!((phases.upgrade_ms, phases.ms), (None, Some(tcp + tls)));
        let outcomes = Outcomes {
            v4: Some(Tcp::Ok),
            v6: None,
        };
        assert_eq!(failed.families.settled().await, outcomes);
    }
    assert!(net.counters(0).http.is_empty());
    let test_ca = roots();
    let subject = test_ca.roots[0].subject.as_ref();
    let mut anchors = webpki_roots::TLS_SERVER_ROOTS.iter();
    assert!(anchors.all(|anchor| anchor.subject.as_ref() != subject));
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

/// A relay that answers the ClientHello with bytes that are no TLS fails the dial in the TLS phase, and the dial closes its
/// socket. By RFC 8446, 5.1, a record is a 5-byte header (type, version, length) and at most 2^14 + 256 bytes of body;
/// 0x48 (`H`) is no content type.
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
    let guard = Guard::default().with_roots(roots());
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

/// A handshake that stalls ends after the 10 s that a relay of the open Internet has for the lookup and the open together.
#[tokio::test(start_paused = true)]
async fn stalled_handshake_times_out() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let names = Table::new(&[("relay.test", &["127.0.0.1"])]);
    let guard = Guard::default().with_roots(roots());
    let (hello, _) = tokio::sync::oneshot::channel();
    let relay = format!("wss://relay.test:{port}");
    let (got, _) = tokio::join!(
        dialled(&relay, &guard, &names),
        tls_answer(&listener, b"", true, hello),
    );
    let failed = got.unwrap_err();
    assert_eq!(failed.reason, DialError::Timeout);
    let phases = failed.phases;
    let (tcp, tls) = (phases.tcp_ms.unwrap(), phases.tls_ms.unwrap());
    assert_eq!((phases.upgrade_ms, phases.ms), (None, Some(tcp + tls)));
    assert_eq!(phases.dns_ms.unwrap() + tcp + tls, 10_000);
}

/// A dial dropped in the middle of its handshake closes its socket and gives back its place at the address. The relay side
/// reads the end of the connection.
#[tokio::test]
async fn cancel_during_handshake() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let relay = url(&format!("wss://relay.test:{}", at.port()));
    let table = Table::new(&[("relay.test", &["127.0.0.1"])]);
    let guard = Guard::default().with_roots(roots());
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
    let places: Vec<_> = (0..OTHER_SOCKETS)
        .map(|_| budget.socket(at.ip(), Kind::Other))
        .collect();
    assert!(
        places.iter().all(Option::is_some),
        "a place was not returned"
    );
    assert!(budget.socket(at.ip(), Kind::Other).is_none(), "the cap");
}

/// Only test code gives a guard other roots, so a release trusts those of `webpki-roots` alone: no file calls the method, and
/// it stands in no build without `test` or `test-dial`.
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

/// An attempt that lost runs on after the dial returned and is closed with no byte sent; its outcome comes when it ends. The
/// kernel drops a SYN to a listener whose accept queue is full, and takes its retry once there is room.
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
