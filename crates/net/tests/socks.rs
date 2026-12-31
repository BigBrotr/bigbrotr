//! A Tor relay is reached through the SOCKS5 proxy of the user and in no other way: its name reaches no resolver, and a
//! fault of the proxy is none of the relay.
//! Source of truth: RFC 1928 for the bytes of a proxy; the proxy of the tests, which logs each request as it came; a
//! resolver that answers every name with the address of the relay and counts the lookups, so a path that asks it connects
//! and is seen; the replay relay behind the proxy and its log.

// clippy.toml allows these in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bigbrotr_core::Window;
use bigbrotr_core::reading::{End, Reason};
use bigbrotr_core::refusal::Pause;
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_net::actor::status::{Fault, Socket};
use bigbrotr_net::actor::{FirstAnswer, OwnFault, Report};
use bigbrotr_net::addr::{
    CONNECTIONS_PER_RELAY, Kind, LIVE_SOCKETS, OPENS_PER_SECOND, Table, TokioClock,
};
use bigbrotr_net::dial::{DialError, Dialed, Dns, Failed, Guard, Outcomes, Resolve, dial};
use bigbrotr_net::fetch::{DOCUMENT_MAX, Fail, Fetch, HttpUrl, NIP11};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_net::publish::{Answer, publish};
use bigbrotr_net::socks::{BadProxy, Proxy};
use bigbrotr_net::validate::{Failure, Validation, attempt};
use bigbrotr_replay::fixtures::{SYNTHETIC_BASE, synthetic};
use bigbrotr_replay::tap::{Play as TapPlay, Tap, Up};
use bigbrotr_replay::{Hostile, Refusal};
use common::LOOPBACK;
use common::actor::{Record, Run, Spawn, config, replay};
use common::socks::{self as fake, CONNECTED, NO_AUTH, Play, Then};
use common::tls::{Front, LEAF, SELF_SIGNED, roots};
use tokio::net::{TcpListener, TcpSocket};
use tokio::time::{Instant, sleep};

/// An onion name whose checksum is right.
const ONION: &str = "oxtrdevav64z64yb7x6rjg4ntzqjhedm5b5zjqulugknhzr46ny2qbad.onion";
const MESSAGE_MAX: usize = 513 * 1024;
/// A Tor circuit takes longer to build than a connection of the open Internet.
const OPEN_TIMEOUT: Duration = Duration::from_secs(30);

/// Answers every name with loopback, and counts the lookups.
#[derive(Default)]
struct Lookups(AtomicUsize);

impl Lookups {
    fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

impl Resolve for Lookups {
    async fn lookup(&self, _host: &str) -> Result<Vec<IpAddr>, Dns> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(vec![LOOPBACK])
    }
}

fn table() -> Table {
    Table::new(Arc::new(TokioClock::default()), &NetMetrics::default())
}

fn url(s: &str) -> RelayUrl {
    canonical(s).unwrap_or_else(|e| panic!("{s}: {e}"))
}

fn onion() -> RelayUrl {
    url(&format!("ws://{ONION}"))
}

/// The guard of an installation with `tor` in `networks`, whose proxy is at `proxy`.
fn tor(proxy: &str) -> Guard {
    Guard::default().with_tor(Proxy::parse(proxy).unwrap())
}

/// One dial of `relay` on a table of its own; no name was looked up.
async fn dial_with(relay: &RelayUrl, guard: &Guard) -> Result<Dialed, Box<Failed>> {
    let names = Lookups::default();
    let got = dial(relay, guard, &names, &table(), Kind::Other, MESSAGE_MAX).await;
    assert_eq!(names.count(), 0, "a lookup for {relay}");
    got
}

/// The reason of a dial of `onion` through a proxy that plays `play`, and how long the dial took. Its connection went
/// back to the budget, but for one that the proxy connected to the relay.
async fn reason_of(play: Play) -> (DialError, Duration) {
    let connected = play.reply.as_deref() == Some(CONNECTED);
    let proxy = fake::Proxy::play(play).await;
    let (names, table) = (Lookups::default(), table());
    let mut counted = table.new_connections();
    let start = Instant::now();
    let (guard, onion) = (tor(&proxy.url()), onion());
    let failed = dial(&onion, &guard, &names, &table, Kind::Other, MESSAGE_MAX);
    let failed = failed.await.unwrap_err();
    let back = std::iter::from_fn(|| counted.try_recv().ok()).map(|new| new.back);
    let want: &[bool] = if connected { &[false] } else { &[false, true] };
    assert_eq!(back.collect::<Vec<_>>(), want);
    assert_eq!(proxy.accepted(), 1);
    assert_eq!((failed.peer, failed.phases.dns_ms), (None, None));
    assert_eq!(failed.families.settled().await, Outcomes::default());
    (failed.reason, start.elapsed())
}

fn play(greeting: &[u8], reply: Option<&[u8]>, then: Then) -> Play {
    Play {
        greeting: greeting.to_vec(),
        reply: reply.map(<[u8]>::to_vec),
        then,
    }
}

/// A port of 127.0.0.1 that refuses connections until `listen`.
fn closed() -> (TcpSocket, String) {
    let socket = TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let proxy = format!("socks5h://{}", socket.local_addr().unwrap());
    (socket, proxy)
}

/// Every connection to an onion name, for a WebSocket, a NIP-11 document, a validation or an event,
/// goes to the proxy, which gets the full name as a domain name with no authentication; the name is never looked
/// up, also when the proxy refuses the connection or the request, or when Tor is off.
#[tokio::test]
async fn overlay_names_never_resolved() {
    let net = replay(config(synthetic(1), 1, Vec::new())).await;
    let proxy = fake::Proxy::to(net.addr(0)).await;
    let sub = format!("relay.{ONION}");
    // The largest name that a `CONNECT` can carry (RFC 1928, 5: one byte for its length).
    let largest = format!("aa.{}{ONION}", "a.".repeat(95));
    assert_eq!(largest.len(), 255);
    let relays = [
        (onion(), ONION, 80),
        (url(&format!("ws://{largest}")), largest.as_str(), 80),
        (url(&format!("ws://{sub}:7777/nostr")), sub.as_str(), 7777),
    ];
    for (relay, name, port) in &relays {
        let before = proxy.requests().len();
        let dialed = dial_with(relay, &tor(&proxy.url())).await.unwrap();
        assert_eq!((dialed.socket.peer, dialed.family), (None, None));
        let phases = dialed.phases;
        assert_eq!((phases.dns_ms, phases.tls_ms), (None, None));
        assert_eq!(
            phases.ms,
            Some(phases.tcp_ms.unwrap() + phases.upgrade_ms.unwrap())
        );
        assert_eq!(
            proxy.requests()[before..],
            [fake::Request {
                greeting: vec![5, 1, 0],
                head: [5, 1, 0, 3],
                name: (*name).to_owned(),
                port: *port,
            }]
        );
    }
    assert_eq!(net.counters(0).upgrades.len(), relays.len());

    let refusing = fake::Proxy::play(play(NO_AUTH, Some(&[5, 4, 0, 1]), Then::Close)).await;
    let (_closed, down) = closed();
    let event = synthetic(1)[0].to_json();
    for (guard, want) in [
        (tor(&proxy.url()), None),
        (tor(&refusing.url()), Some(CheckReason::Unreachable)),
        (tor(&down), Some(CheckReason::Monitor)),
        (Guard::default(), Some(CheckReason::NotApplicable)),
    ] {
        let (names, table) = (Lookups::default(), table());
        let failed = want.map(|reason| Failure {
            reason,
            http_status: None,
        });
        let validated = attempt(&onion(), &guard, &names, &table).await;
        assert_eq!(validated, failed.map_or(Validation::Pass, Validation::Fail));
        let ack = publish(&onion(), &event, None, &guard, &names, &table).await;
        match failed {
            None => assert!(matches!(ack.first, Answer::Ok { .. }), "{ack:?}"),
            Some(failure) => assert_eq!(ack.first, Answer::Failed(failure)),
        }
        let nip11 = Fetch::new(HttpUrl::nip11(&onion()), NIP11, DOCUMENT_MAX);
        let got = nip11.step(&guard, &names, &table).await;
        // The replay relay has no document: it answered the GET with a status.
        let fetched = got.unwrap_err();
        match want {
            None => assert!(matches!(fetched, Fail::Http(_)), "{fetched:?}"),
            Some(reason) => assert_eq!(fetched.reason(), reason),
        }
        assert_eq!(names.count(), 0, "{want:?}");
    }
    let asked = proxy.requests();
    let (_, last) = asked.split_at(relays.len());
    assert!(last.iter().all(|r| r.name == ONION && r.head[3] == 3));
    assert_eq!((last.len(), refusing.requests().len()), (3, 3));
}

/// A `wss` onion URL gets TLS inside the connection of the proxy, with the onion name in SNI and the
/// normal certificate checks for it: a self-signed certificate, and one of a trusted issuer for another name,
/// fail as `tls: <cause>`, and the relay behind gets no upgrade.
#[tokio::test]
async fn onion_wss_checks_certificate() {
    let net = replay(config(Vec::new(), 1, Vec::new())).await;
    let relay = url(&format!("wss://{ONION}"));
    for (cert, trusted, want) in [
        (SELF_SIGNED, false, "tls: unknown issuer"),
        (LEAF, true, "tls: certificate not valid for the name"),
    ] {
        let front = Front::spawn(cert, net.addr(0)).await.unwrap();
        let proxy = fake::Proxy::to(front.addr).await;
        let mut guard = tor(&proxy.url());
        if trusted {
            guard = guard.with_roots(roots());
        }
        let failed = dial_with(&relay, &guard).await.unwrap_err();
        assert_eq!(failed.to_string(), want);
        assert_eq!(failed.reason.reason(), CheckReason::Tls);
        assert!(failed.phases.tls_ms.is_some() && failed.phases.upgrade_ms.is_none());
        assert_eq!(proxy.requests()[0].port, 443);
    }
    assert_eq!(net.counters(0).http, Vec::new(), "the relay got a request");

    // A plain listener behind the proxy reads the ClientHello.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = fake::Proxy::to(listener.local_addr().unwrap()).await;
    let guard = tor(&proxy.url());
    let hello = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut hello = vec![0; 4096];
        let n = tokio::io::AsyncReadExt::read(&mut socket, &mut hello)
            .await
            .unwrap();
        hello.truncate(n);
        hello
    };
    let (got, hello) = tokio::join!(dial_with(&relay, &guard), hello);
    assert_eq!(got.unwrap_err().reason, DialError::Closed);
    let name = ONION.as_bytes();
    assert!(hello.windows(name.len()).any(|w| w == name), "no SNI");
}

/// A proxy that takes no connection, or whose name has no address (a service of Compose that does not
/// run), is a local fault: `tor: proxy not reachable`, reason `monitor`, inside the open timeout, with no pause of
/// the host. The same guard reaches the relay once the proxy listens.
#[tokio::test(start_paused = true)]
async fn proxy_down_is_local() {
    let (socket, proxy) = closed();
    let (guard, names, table) = (tor(&proxy), Lookups::default(), table());
    // A label has at most 63 bytes (RFC 1035, 2.3.4), so no resolver has an address for this name.
    let no_name = tor(&format!("socks5h://{}:9050", "t".repeat(64)));
    for guard in [&guard, &no_name] {
        let start = Instant::now();
        let failed = dial(&onion(), guard, &names, &table, Kind::Live, MESSAGE_MAX)
            .await
            .unwrap_err();
        assert!(start.elapsed() <= OPEN_TIMEOUT, "{:?}", start.elapsed());
        assert_eq!(failed.reason, DialError::ProxyUnreachable);
        assert_eq!(failed.to_string(), "tor: proxy not reachable");
        assert_eq!(failed.reason.reason(), CheckReason::Monitor);
        assert_eq!(table.paused(&onion()), None);
    }

    let net = replay(config(Vec::new(), 1, Vec::new())).await;
    let _proxy = fake::Proxy::on(
        socket.listen(16).unwrap(),
        play(NO_AUTH, Some(CONNECTED), Then::To(net.addr(0))),
    );
    let dialed = dial(&onion(), &guard, &names, &table, Kind::Live, MESSAGE_MAX).await;
    assert!(dialed.is_ok(), "{dialed:?}");
    assert_eq!(names.count(), 0);
}

/// What a proxy that is broken, or no SOCKS5 proxy, answers is a local fault, at once or at the open
/// timeout when it is silent, and never evidence about the relay.
#[tokio::test(start_paused = true)]
async fn a_broken_proxy_is_local() {
    let http = b"HTTP/1.1 400 Bad Request\r\n\r\n";
    let mut cases = vec![
        ("no SOCKS5", play(http, None, Then::Close)),
        ("no SOCKS5, held", play(http, None, Then::Hold)),
        ("no method", play(&[5, 0xff], None, Then::Hold)),
        ("a password", play(&[5, 2], None, Then::Hold)),
        ("closes first", play(&[], None, Then::Close)),
        ("closes in the greeting", play(&[5], None, Then::Close)),
        (
            "closes after the greeting",
            play(NO_AUTH, None, Then::Close),
        ),
        (
            "closes at the request",
            play(NO_AUTH, Some(&[]), Then::Close),
        ),
        (
            "closes in the reply",
            play(NO_AUTH, Some(&CONNECTED[..7]), Then::Close),
        ),
        (
            "a reply that is none",
            play(NO_AUTH, Some(http), Then::Hold),
        ),
        (
            "an address of no type",
            play(NO_AUTH, Some(&[5, 0, 0, 9]), Then::Hold),
        ),
    ];
    // RFC 1928, 6: its network unreachable, command and address type not supported.
    for code in [3, 7, 8] {
        cases.push((
            "a fault of its own",
            play(NO_AUTH, Some(&reply(code)), Then::Close),
        ));
    }
    for (what, case) in cases {
        let (reason, took) = reason_of(case).await;
        assert_eq!(reason, DialError::ProxyUnreachable, "{what}");
        assert!(took < OPEN_TIMEOUT, "{what}: {took:?}");
    }
    for (what, case) in [
        ("silent", play(&[], None, Then::Hold)),
        ("silent in the greeting", play(&[5], None, Then::Hold)),
        (
            "silent in the reply",
            play(NO_AUTH, Some(&[5, 0]), Then::Hold),
        ),
    ] {
        let (reason, took) = reason_of(case).await;
        assert_eq!(reason, DialError::ProxyUnreachable, "{what}");
        assert_eq!(took.as_secs(), OPEN_TIMEOUT.as_secs(), "{what}");
    }
}

/// A proxy that works and does not reach the relay gives a failure of the relay: the replies "host
/// unreachable", "connection refused" and "TTL expired" of RFC 1928, no reply inside the open timeout, "general
/// failure" and "not allowed", which Tor gives for onion services that it reached and that ended the stream, and
/// the first and the last code of its option `ExtendedErrors`.
#[tokio::test(start_paused = true)]
async fn a_dead_relay_is_the_relays_fault() {
    for (code, want) in [
        (1, DialError::Unreachable),
        (2, DialError::Unreachable),
        (0xf0, DialError::Unreachable),
        (0xf7, DialError::Unreachable),
        (4, DialError::Unreachable),
        (5, DialError::PortClosed),
        (6, DialError::Timeout),
    ] {
        let (reason, took) = reason_of(play(NO_AUTH, Some(&reply(code)), Then::Close)).await;
        assert_eq!(reason, want);
        assert!(took < OPEN_TIMEOUT, "{code}: {took:?}");
    }
    let (reason, took) = reason_of(play(NO_AUTH, Some(&[]), Then::Hold)).await;
    assert_eq!(reason, DialError::Timeout);
    assert_eq!(took.as_secs(), OPEN_TIMEOUT.as_secs());
    // Connected, and then no answer to the upgrade.
    let (reason, took) = reason_of(play(NO_AUTH, Some(CONNECTED), Then::Hold)).await;
    assert_eq!(reason, DialError::Timeout);
    assert_eq!(took.as_secs(), OPEN_TIMEOUT.as_secs());
}

/// The proxy dies after its answer to `CONNECT`, before the upgrade or before TLS. The dial cannot tell it
/// from a relay that closed: it ends at once, as that. The next dial names the proxy.
#[tokio::test(start_paused = true)]
async fn proxy_dies_before_the_upgrade() {
    for scheme in ["ws", "wss"] {
        let relay = url(&format!("{scheme}://{ONION}"));
        let proxy = fake::Proxy::play(play(NO_AUTH, Some(CONNECTED), Then::Close)).await;
        let guard = tor(&proxy.url());
        let start = Instant::now();
        let failed = dial_with(&relay, &guard).await.unwrap_err();
        assert_eq!(failed.reason.reason(), CheckReason::Protocol);
        assert!(start.elapsed() < OPEN_TIMEOUT);
        drop(proxy);
        tokio::task::yield_now().await;
        let failed = dial_with(&relay, &guard).await.unwrap_err();
        assert_eq!(failed.reason, DialError::ProxyUnreachable);
    }
}

/// A `CONNECT` answer can name the address of the relay's end in each form of RFC 1928, 5: the connection starts
/// right after it, so the upgrade works after each.
#[tokio::test]
async fn every_bound_address_is_read() {
    let net = replay(config(Vec::new(), 1, Vec::new())).await;
    let v6 = [&[5, 0, 0, 4][..], &[0; 18]].concat();
    let name = [&[5, 0, 0, 3, 5][..], b"onion", &[0, 80]].concat();
    for reply in [CONNECTED.to_vec(), v6, name] {
        let then = Then::To(net.addr(0));
        let proxy = fake::Proxy::play(play(NO_AUTH, Some(&reply), then)).await;
        let dialed = dial_with(&onion(), &tor(&proxy.url())).await;
        assert!(dialed.is_ok(), "{reply:?}: {dialed:?}");
    }
}

/// With Tor on, the other overlay networks stay off, and a name longer than a `CONNECT` can carry is
/// a relay that cannot be reached; the proxy gets no connection for either.
#[tokio::test]
async fn what_the_proxy_never_gets() {
    let proxy = fake::Proxy::play(play(NO_AUTH, Some(CONNECTED), Then::Hold)).await;
    let guard = tor(&proxy.url());
    for name in [
        format!("{}.b32.i2p", "a".repeat(52)),
        format!("{}.loki", "y".repeat(52)),
    ] {
        let failed = dial_with(&url(&format!("ws://{name}")), &guard)
            .await
            .unwrap_err();
        assert_eq!(failed.reason, DialError::NotApplicable, "{name}");
    }
    let long = url(&format!("ws://{}{ONION}", "a.".repeat(97)));
    assert_eq!(long.host().len(), 256);
    let failed = dial_with(&long, &guard).await.unwrap_err();
    assert_eq!(failed.reason, DialError::Unreachable);
    assert_eq!(proxy.accepted(), 0);
}

/// The limits of a resolved address do not hold for the proxy, which every Tor relay shares: one live
/// socket more than the cap of an address, opened with no wait for its opens of a second. The limits of the
/// relay, its host and the process hold: 12 new connections of a relay, the refusal pause, the pace of the opens.
#[tokio::test(start_paused = true)]
async fn the_proxy_is_no_relay_address() {
    let net = replay(config(Vec::new(), 1, Vec::new())).await;
    let proxy = fake::Proxy::to(net.addr(0)).await;
    let (guard, names, table) = (tor(&proxy.url()), Lookups::default(), table());
    let mut counted = table.new_connections();
    let start = Instant::now();
    let mut open = Vec::new();
    for n in 0..=LIVE_SOCKETS {
        let c = [
            b'a' + u8::try_from(n / 26).unwrap(),
            b'a' + u8::try_from(n % 26).unwrap(),
        ];
        let c = std::str::from_utf8(&c).unwrap();
        let relay = url(&format!("ws://{c}{}", &ONION[2..]));
        open.push(
            dial(&relay, &guard, &names, &table, Kind::Live, MESSAGE_MAX)
                .await
                .unwrap(),
        );
        assert_eq!(table.host_sockets(&relay), 1);
        assert_eq!(counted.recv().await.unwrap().relay, relay);
    }
    assert!(open.len() > OPENS_PER_SECOND);
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(names.count(), 0);

    // The pace of the process: the second open waits for the gap.
    let relay = onion();
    let gap = Duration::from_secs(5);
    table.pace(gap);
    let start = Instant::now();
    for _ in 0..2 {
        open.push(
            dial(&relay, &guard, &names, &table, Kind::Live, MESSAGE_MAX)
                .await
                .unwrap(),
        );
    }
    assert!(start.elapsed() >= gap, "{:?}", start.elapsed());
    table.pace(Duration::ZERO);

    // The pause of the host: nothing goes to the proxy.
    let before = proxy.accepted();
    let pause = Pause {
        until_ms: i64::MAX,
        wait_s: 60,
    };
    let paused = self::table();
    paused.pause(&relay, pause);
    let failed = dial(&relay, &guard, &names, &paused, Kind::Other, MESSAGE_MAX)
        .await
        .unwrap_err();
    assert_eq!(failed.reason, DialError::Paused(pause));
    assert_eq!(proxy.accepted(), before);

    // The connections of the relay: the one after the last waits.
    for _ in 2..CONNECTIONS_PER_RELAY {
        open.push(
            dial(&relay, &guard, &names, &table, Kind::Live, MESSAGE_MAX)
                .await
                .unwrap(),
        );
    }
    let one_more = dial(&relay, &guard, &names, &table, Kind::Live, MESSAGE_MAX);
    let waits = tokio::time::timeout(Duration::from_millis(1), one_more).await;
    assert!(waits.is_err(), "{waits:?}");
    assert_eq!(proxy.accepted(), before + CONNECTIONS_PER_RELAY - 2);
}

/// A refusal of a relay behind the proxy is one as on clearnet: HTTP 429 pauses the host of the onion name.
#[tokio::test]
async fn a_refusal_behind_the_proxy_pauses_the_host() {
    let refusal = Hostile::Refuse(Refusal::Upgrade {
        status: 429,
        retry_after_s: None,
        headers: Vec::new(),
    });
    let net = replay(config(Vec::new(), 0, vec![refusal])).await;
    let proxy = fake::Proxy::to(net.addr(0)).await;
    let (names, table) = (Lookups::default(), table());
    let got = attempt(&onion(), &tor(&proxy.url()), &names, &table).await;
    assert!(matches!(got, Validation::Refused(..)), "{got:?}");
    assert!(table.paused(&onion()).is_some());
}

/// The name of the proxy itself is resolved by the system, and each of its addresses is tried: the
/// proxy listens on the IPv4 address of `localhost` only.
#[tokio::test]
async fn the_proxy_has_a_name() {
    let net = replay(config(Vec::new(), 1, Vec::new())).await;
    let proxy = fake::Proxy::to(net.addr(0)).await;
    let guard = tor(&format!("socks5h://localhost:{}", proxy.addr.port()));
    assert!(dial_with(&onion(), &guard).await.is_ok());
}

/// A proxy is `socks5h://<host>:<port>` and nothing else. The message of a refused one holds no part of
/// it, so no password reaches a log, and an overlay name is refused as the host, which a resolver gets.
#[test]
fn proxy_url() {
    for good in [
        "socks5h://tor:9050",
        "socks5h://127.0.0.1:9050/",
        "socks5h://[::1]:9050",
    ] {
        assert!(Proxy::parse(good).is_ok(), "{good}");
    }
    for (bad, why) in [
        ("", BadProxy::Form),
        ("tor:9050", BadProxy::Scheme),
        ("socks5://tor:9050", BadProxy::Scheme),
        ("http://tor:9050", BadProxy::Scheme),
        ("socks5h://tor", BadProxy::Form),
        ("socks5h://tor:0", BadProxy::Form),
        ("socks5h://tor:65536", BadProxy::Form),
        ("socks5h://:9050", BadProxy::Form),
        ("socks5h:9050", BadProxy::Form),
        ("socks5h://tor:9050/path", BadProxy::Form),
        ("socks5h://tor:9050?SECRET", BadProxy::Form),
        ("socks5h://user:SECRET@tor:9050", BadProxy::Credentials),
        ("socks5h://SECRET@tor:9050", BadProxy::Credentials),
        ("socks5h://:SECRET@tor:9050", BadProxy::Credentials),
        ("socks5h://proxy.ONION:9050", BadProxy::Overlay),
        ("socks5h://proxy.onion.:9050", BadProxy::Overlay),
        ("socks5h://proxy.i2p:9050", BadProxy::Overlay),
        ("socks5h://loki:9050", BadProxy::Overlay),
    ] {
        let error = Proxy::parse(bad).unwrap_err();
        assert_eq!(error, why, "{bad}");
        assert!(!format!("{error} {error:?}").contains("SECRET"), "{bad}");
    }
}

/// The proxy of the tests in front of `relay`, and an actor that reaches it by an onion name.
fn onion_actor(name: &str, guard: &Guard, relay: SocketAddr) -> Spawn {
    Spawn {
        origin: format!("ws://{name}"),
        guard: guard.clone(),
        ..Spawn::at(relay)
    }
}

/// An onion name made of `c`.
fn onion_of(c: &str) -> String {
    format!("{}d.onion", c.repeat(55))
}

fn reply(code: u8) -> [u8; 10] {
    [5, code, 0, 1, 0, 0, 0, 0, 0, 0]
}

/// Waits until live reads.
async fn reads(run: &mut Run) {
    while !matches!(run.next().await, Report::Began(_)) {}
}

/// A Tor relay has 90 s for an answer, live and past, where one of the open Internet has 30 s: a circuit can be built
/// again meanwhile. Then the reading ends and claims nothing. The clock tells the time from the question on.
#[tokio::test(start_paused = true)]
async fn a_silent_relay() {
    let net = replay(config(synthetic(10), 1, Vec::new())).await;
    let silent = TapPlay {
        up: Box::new(|text| match text.starts_with(r#"["REQ""#) {
            true => Up::Later(Vec::new()),
            false => Up::Pass(text.to_owned()),
        }),
        ..TapPlay::pass()
    };
    let tap = Tap::play(net.addr(0), silent).await;
    let proxy = fake::Proxy::to(tap.addr).await;
    let mut spawn = onion_actor(ONION, &tor(&proxy.url()), tap.addr);
    spawn.evidence = true;
    let mut run = spawn.start();
    loop {
        if let Report::Answered { ms, answer, .. } = run.next().await {
            assert_eq!((ms, answer), (Some(90_000), FirstAnswer::Silence));
            break;
        }
    }

    let mut run = onion_actor(ONION, &tor(&proxy.url()), tap.addr)
        .history()
        .start();
    let window = Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 10,
    };
    let from = run.now_ms();
    let mut record = Record::default();
    let read = run.read(record.order(window, false), &mut record).await;
    let End::Short { reason, .. } = read.ended().end else {
        panic!("a silent relay was read");
    };
    assert_eq!(reason, Reason::NoAnswer);
    assert!(read.read().is_empty());
    assert_eq!((read.ended().ended_ms - from) % 90_000, 0);
    assert!(run.lookups.try_recv().is_err(), "a lookup");
}

/// While the proxy fails every `CONNECT` by its own fault, the relays behind it try it one at a time, 2 s doubling up to a
/// minute, for as long as it lasts; none of them has a reading, an outcome or a failure of its own. Once it works, both are
/// read within the wait of one. The proxy counts its connections.
#[tokio::test(start_paused = true)]
async fn a_proxy_that_is_down_is_no_failure_of_the_relay() {
    let net = replay(config(synthetic(1), 1, Vec::new())).await;
    let proxy = fake::Proxy::play(play(NO_AUTH, Some(&reply(3)), Then::Close)).await;
    let guard = tor(&proxy.url());
    let mut a = onion_actor(&onion_of("a"), &guard, net.addr(0)).start();
    let b = onion_actor(&onion_of("b"), &guard, net.addr(0));
    // One process has one proxy: both actors share its table.
    let mut b = b.beside(&a);
    let (mut tries, mut last) = (Vec::new(), 0);
    while tries.len() < 9 {
        sleep(Duration::from_secs(1)).await;
        let now = proxy.accepted();
        if now > last {
            tries.push((Instant::now(), now - last));
            last = now;
        }
    }
    // Both dial at their start; from then on one tries for both.
    assert_eq!(tries[0].1, 2);
    assert!(tries[1..].iter().all(|t| t.1 == 1), "{tries:?}");
    let waits = tries.windows(2).map(|t| (t[1].0 - t[0].0).as_secs());
    for (wait, full) in waits.zip([2, 4, 8, 16, 32, 60, 60, 60]) {
        assert!(wait.abs_diff(full) <= 1, "{wait} for {full}: {tries:?}");
    }
    for run in [&mut a, &mut b] {
        let s = run.actor.status();
        assert_eq!(run.actor.own_fault(), Some(OwnFault::Proxy));
        let of = (s.last_error, s.socket);
        assert_eq!(of, (Some(Fault::Proxy), Socket::Backoff));
        assert_eq!((s.outcome, s.failed_run, s.attempts), (None, 0, 0));
        assert!(run.reports.try_recv().is_err());
    }

    proxy.switch(play(NO_AUTH, Some(CONNECTED), Then::To(net.addr(0))));
    let start = Instant::now();
    for run in [&mut a, &mut b] {
        reads(run).await;
        assert_eq!(run.actor.own_fault(), None);
        assert!(run.lookups.try_recv().is_err(), "a lookup");
    }
    assert!(start.elapsed() <= Duration::from_secs(61));
}

/// A Tor that works says "not allowed" for a relay whose onion service ends each stream so. The proxy connects every other
/// relay: no fault of it holds them.
#[tokio::test(start_paused = true)]
async fn one_refused_relay_holds_no_other() {
    let net = replay(config(synthetic(1), 1, Vec::new())).await;
    let proxy = fake::Proxy::to(net.addr(0)).await;
    proxy.name(&onion_of("a"), play(NO_AUTH, Some(&reply(2)), Then::Close));
    let guard = tor(&proxy.url());
    let mut good = onion_actor(&onion_of("b"), &guard, net.addr(0)).start();
    reads(&mut good).await;
    let bad = onion_actor(&onion_of("a"), &guard, net.addr(0)).beside(&good);
    for _ in 0..3_600 {
        sleep(Duration::from_secs(1)).await;
        assert!(!good.actor.is_held());
    }
    let asked = proxy.requests();
    assert!(asked.iter().filter(|r| r.name == onion_of("a")).count() > 1);
    assert!(bad.actor.status().failed_run > 1);
}
