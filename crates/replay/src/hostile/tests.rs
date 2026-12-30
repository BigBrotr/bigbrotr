//! Each hostile mode against an independent client: the synchronous WebSocket of tungstenite (from
//! tokio-tungstenite) over a std socket, which shares no frame code with replay. Real sockets on 127.0.0.1. The
//! client's verdict on each event is `core`'s: `parse` and `verify::admit`. The NIP-77 client is the `negentropy`
//! crate.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{self, Read, Write};
use std::net::TcpStream;

use bigbrotr_core::verify::{Reject, admit};
use std::collections::BTreeSet;

use negentropy::{Negentropy, NegentropyStorageVector};
use serde_json::{Value, json};
use tokio::runtime::Runtime;
use tokio_tungstenite::tungstenite::handshake::client::ClientHandshake;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{self, Message};

use super::*;
use crate::{At, Class, Config, Handle, Nip77, Rate, Server};

type Ws = tungstenite::WebSocket<Retry<TcpStream>>;

/// Client steps that run while the paused clock stands still; they may hand on a socket.
type Blocking = Box<dyn FnOnce(&Handle) -> Option<Ws> + Send>;

/// A read that waits longer than this fails the test instead of hanging the gate. It bounds a hang only; no
/// assertion reads the wall clock.
const READ_LIMIT: Duration = Duration::from_secs(60);

fn spawn(rt: &Runtime, corpus: Vec<Event>, hostile: Vec<Hostile>) -> Handle {
    spawn_beside(rt, corpus, 0, hostile)
}

/// `normal` normal relays, then the hostile ones.
fn spawn_beside(rt: &Runtime, corpus: Vec<Event>, normal: usize, hostile: Vec<Hostile>) -> Handle {
    rt.block_on(Server::spawn(Config {
        corpus,
        relays: normal,
        rate: Rate::off(),
        hostile,
        classes: Vec::new(),
        served_log: None,
    }))
    .unwrap()
}

/// A runtime whose clock moves only when it has nothing else to do.
fn paused() -> Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
}

fn running() -> Runtime {
    Runtime::new().unwrap()
}

/// The socket of a test client: a read or a write that a signal interrupts runs again, as `read_exact` and
/// `write_all` of std do. With a read limit the kernel ends a blocking read with EINTR when a signal arrives, also
/// with no handler after a stop and a continue of the process (signal(7), `SO_RCVTIMEO`), and tungstenite returns that
/// error.
struct Retry<S>(S);

fn again<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match op() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            other => return other,
        }
    }
}

impl<S: Read> Read for Retry<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        again(|| self.0.read(buf))
    }
}

impl<S: Write> Write for Retry<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        again(|| self.0.write(buf))
    }
    fn flush(&mut self) -> io::Result<()> {
        again(|| self.0.flush())
    }
}

/// A client socket on `addr` with the read limit.
fn dial_addr(addr: SocketAddr) -> Retry<TcpStream> {
    let tcp = TcpStream::connect(addr).unwrap();
    tcp.set_read_timeout(Some(READ_LIMIT)).unwrap();
    Retry(tcp)
}

fn dial(handle: &Handle, relay: usize) -> Retry<TcpStream> {
    dial_addr(handle.addr(relay))
}

/// A client with no message or frame limit: `Huge` sends one 64 MiB frame.
fn try_connect(
    handle: &Handle,
    relay: usize,
) -> Result<Ws, Box<tungstenite::HandshakeError<ClientHandshake<Retry<TcpStream>>>>> {
    let config = WebSocketConfig::default()
        .max_message_size(None)
        .max_frame_size(None);
    tungstenite::client::client_with_config(handle.url(relay), dial(handle, relay), Some(config))
        .map(|(ws, _)| ws)
        .map_err(Box::new)
}

fn connect(handle: &Handle, relay: usize) -> Ws {
    try_connect(handle, relay).unwrap()
}

fn send<S: Read + Write>(ws: &mut tungstenite::WebSocket<S>, msg: &Value) {
    ws.send(Message::text(msg.to_string())).unwrap();
}

/// The next text message, as sent.
fn text<S: Read + Write>(ws: &mut tungstenite::WebSocket<S>) -> String {
    loop {
        match ws.read().unwrap() {
            Message::Text(t) => return t.as_str().to_owned(),
            Message::Pong(_) => panic!("a pong before the next text message"),
            _ => {}
        }
    }
}

fn json<S: Read + Write>(ws: &mut tungstenite::WebSocket<S>) -> Value {
    serde_json::from_str(&text(ws)).unwrap()
}

/// A socket that fails its next `interrupts` reads with EINTR, then reads on.
struct Interrupting {
    tcp: TcpStream,
    interrupts: usize,
}

impl Read for Interrupting {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.interrupts > 0 {
            self.interrupts -= 1;
            return Err(io::Error::from_raw_os_error(4));
        }
        self.tcp.read(buf)
    }
}

impl Write for Interrupting {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tcp.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

/// Property: a read that a signal interrupts fails a client of tungstenite alone; the test client reads on through two
/// of them, and its next message is the answer of the relay. Source of truth: the error of such a read, `Io(Os { code:
/// 4, kind: Interrupted })` (EINTR is 4 on Linux), and the `EOSE` of NIP-01 for a `REQ` that asks no stored event.
#[test]
fn a_read_goes_on_after_a_signal() {
    let rt = running();
    let handle = spawn_beside(&rt, Vec::new(), 1, Vec::new());
    let open = || Interrupting {
        tcp: dial(&handle, 0).0,
        interrupts: 0,
    };
    let mut alone = tungstenite::client(handle.url(0), open()).unwrap().0;
    alone.get_mut().interrupts = 1;
    send(&mut alone, &json!(["REQ", "s", {"limit": 0}]));
    let Err(tungstenite::Error::Io(e)) = alone.read() else {
        panic!("the interrupted read gave a message");
    };
    assert_eq!(
        (e.kind(), e.raw_os_error()),
        (io::ErrorKind::Interrupted, Some(4))
    );

    let mut ws = tungstenite::client(handle.url(0), Retry(open())).unwrap().0;
    ws.get_mut().0.interrupts = 2;
    send(&mut ws, &json!(["REQ", "s", {"limit": 0}]));
    assert_eq!(json(&mut ws), json!(["EOSE", "s"]));
    assert_eq!(ws.get_ref().0.interrupts, 0);
}

/// The raw event of an `EVENT` message of subscription `sub`, as the relay wrote it: a JSON value would merge a
/// repeated key.
fn raw_event<'a>(msg: &'a str, sub: &str) -> &'a str {
    let head = format!("[\"EVENT\",{},", json!(sub));
    msg.strip_prefix(&head)
        .and_then(|m| m.strip_suffix(']'))
        .unwrap_or_else(|| panic!("not EVENT of {sub}: {msg:.200}"))
}

/// `core`'s verdict on one copy, for a relay whose verified signatures have the fingerprints `known`, with the start
/// value of `max_event_size`.
fn verdict(
    raw: &str,
    known: &[(EventId, [u8; 8])],
) -> Result<bigbrotr_core::verify::Admitted, Reject> {
    verdict_up_to(raw, known, MAX_EVENT_SIZE)
}

fn verdict_up_to(
    raw: &str,
    known: &[(EventId, [u8; 8])],
    max_event_size: usize,
) -> Result<bigbrotr_core::verify::Admitted, Reject> {
    let r = fixtures::received(raw.as_bytes().to_vec()).unwrap();
    let policy = KindPolicy::all(Level::Full);
    let max = u32::try_from(max_event_size).unwrap();
    admit(&r, &policy, max, |id| {
        known.iter().find(|(k, _)| k == id).map(|(_, f)| *f)
    })
}

fn by_id(e: &Event) -> Value {
    json!({"ids": [wire::hex(&e.id.0)]})
}

/// Reads until the `EOSE` of `sub`, and returns the messages before it.
fn until_eose(ws: &mut Ws, sub: &str) -> Vec<String> {
    let mut out = Vec::new();
    loop {
        let msg = text(ws);
        if serde_json::from_str::<Value>(&msg).ok() == Some(json!(["EOSE", sub])) {
            return out;
        }
        out.push(msg);
    }
}

/// Flood: a history of 242 months of 30 days, one event a day before the generated corpus, and 5,000 new,
/// validly signed events pushed in the first second of the tokio clock, one each 200 µs. Source of truth: the
/// parameters of the row and `core::verify::admit`.
fn flood() {
    let rt = paused();
    let handle = spawn(
        &rt,
        fixtures::synthetic(10),
        vec![Hostile::Flood {
            months: 242,
            per_s: 5_000,
        }],
    );
    let (oldest, newest) = (SYNTHETIC_BASE - 242 * 30 * 86_400, SYNTHETIC_BASE - 86_400);
    let url = handle.url(0);
    let tcp = dial(&handle, 0);
    // The clock does not move while a blocking task runs: the subscription is open before the first push.
    let blocking = move || {
        let mut ws = tungstenite::client(url, tcp).unwrap().0;
        send(
            &mut ws,
            &json!(["REQ", "old", {"until": SYNTHETIC_BASE - 1}]),
        );
        let history = until_eose(&mut ws, "old");
        send(&mut ws, &json!(["REQ", "live", {"limit": 0}]));
        assert!(until_eose(&mut ws, "live").is_empty());
        (ws, history)
    };
    let (mut ws, history) = rt
        .block_on(async { tokio::task::spawn_blocking(blocking).await })
        .unwrap();
    let times: Vec<u64> = history
        .iter()
        .map(|m| {
            verdict(raw_event(m, "old"), &[])
                .unwrap()
                .event()
                .created_at
        })
        .collect();
    assert_eq!(times.len(), 242 * 30);
    assert_eq!(
        (times.first(), times.last()),
        (Some(&newest), Some(&oldest))
    );

    let (tx, rx) = tokio::sync::oneshot::channel();
    // A plain thread: the clock must move while it reads.
    std::thread::spawn(move || {
        let got: Vec<EventId> = (0..5_000)
            .map(|_| {
                verdict(raw_event(&text(&mut ws), "live"), &[])
                    .unwrap()
                    .event()
                    .id
            })
            .collect();
        let _ = tx.send(got);
    });
    let got = rt.block_on(rx).unwrap();
    let pushed = handle.pushed();
    for (k, p) in pushed[..5_000].iter().enumerate() {
        let at = handle.started() + Duration::from_micros(200) * u32::try_from(k + 1).unwrap();
        assert_eq!((p.id, p.at), (got[k], at));
    }
    assert_eq!(pushed[4_999].at - handle.started(), Duration::from_secs(1));
}

/// Huge: one `EVENT` message of exactly 64 MiB whose event is validly signed, before the normal answer. Source of
/// truth: the length of the message as received.
fn huge() {
    let rt = running();
    let corpus = fixtures::synthetic(3);
    let handle = spawn(&rt, corpus.clone(), vec![Hostile::Huge { bytes: 64 << 20 }]);
    let mut ws = connect(&handle, 0);
    send(&mut ws, &json!(["REQ", "h", by_id(&corpus[0])]));
    let answer = until_eose(&mut ws, "h");
    assert_eq!(answer.len(), 2);
    assert_eq!(answer[0].len(), 64 << 20);
    assert!(verdict_up_to(raw_event(&answer[0], "h"), &[], 64 << 20).is_ok());
    assert_eq!(
        verdict(raw_event(&answer[1], "h"), &[]).unwrap().event(),
        &corpus[0]
    );
}

/// BadSigs: 10,000 events in the first second, one each 100 µs, each with a right id and a wrong signature.
/// Source of truth: `core::verify::admit`.
fn bad_sigs() {
    let rt = paused();
    let handle = spawn(
        &rt,
        fixtures::synthetic(3),
        vec![Hostile::BadSigs { per_s: 10_000 }],
    );
    let url = handle.url(0);
    let tcp = dial(&handle, 0);
    let blocking = move || {
        let mut ws = tungstenite::client(url, tcp).unwrap().0;
        send(&mut ws, &json!(["REQ", "live", {"limit": 0}]));
        assert!(until_eose(&mut ws, "live").is_empty());
        ws
    };
    let mut ws = rt
        .block_on(async { tokio::task::spawn_blocking(blocking).await })
        .unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let got: Vec<Result<_, Reject>> = (0..10_000)
            .map(|_| verdict(raw_event(&text(&mut ws), "live"), &[]).map(|_| ()))
            .collect();
        let _ = tx.send(got);
    });
    let got = rt.block_on(rx).unwrap();
    assert!(got.iter().all(|v| *v == Err(Reject::BadSig)));
    let pushed = handle.pushed();
    assert_eq!(pushed[9_999].at - handle.started(), Duration::from_secs(1));
    assert_eq!(pushed[0].at - handle.started(), Duration::from_micros(100));
}

/// ForgedCopy: each event of an answer comes twice with one id; the second copy's signature differs from the
/// verified one and fails the full check. Source of truth: `core::verify::admit` with the first fingerprint.
fn forged_copy() {
    let rt = running();
    let corpus = fixtures::synthetic(3);
    let handle = spawn(&rt, corpus.clone(), vec![Hostile::ForgedCopy]);
    let mut ws = connect(&handle, 0);
    send(&mut ws, &json!(["REQ", "f", by_id(&corpus[1])]));
    let answer = until_eose(&mut ws, "f");
    assert_eq!(answer.len(), 2);
    let first = verdict(raw_event(&answer[0], "f"), &[]).unwrap();
    assert_eq!(first.event(), &corpus[1]);
    let known = [(corpus[1].id, first.fingerprint())];
    let copy = raw_event(&answer[1], "f");
    assert_eq!(
        bigbrotr_core::parse(copy.as_bytes()).unwrap().event.id,
        corpus[1].id
    );
    assert_eq!(verdict(copy, &known).map(|_| ()), Err(Reject::BadSig));
}

/// Slow: at 1 byte a second, an answer of N bytes takes N - 1 seconds of the tokio clock from its first byte to
/// its last. Source of truth: the frame sizes of RFC 6455 for the messages as received.
fn slow() {
    let rt = paused();
    let corpus = fixtures::synthetic(3);
    let handle = spawn(&rt, corpus.clone(), vec![Hostile::Slow { bytes_per_s: 1 }]);
    let start = rt.block_on(async { tokio::time::Instant::now() });
    let (tx, rx) = tokio::sync::oneshot::channel();
    let filter = by_id(&corpus[2]);
    let (url, tcp) = (handle.url(0), dial(&handle, 0));
    // A plain thread: the runtime must serve the upgrade, and the clock must move while it reads.
    std::thread::spawn(move || {
        let mut ws = tungstenite::client(url, tcp).unwrap().0;
        send(&mut ws, &json!(["REQ", "s", filter]));
        let mut answer = until_eose(&mut ws, "s");
        answer.push(json!(["EOSE", "s"]).to_string());
        let _ = tx.send(answer);
    });
    // Nothing else holds a timer: the clock stops at the last byte.
    let (answer, end) = rt.block_on(async { (rx.await.unwrap(), tokio::time::Instant::now()) });
    // A server frame of under 126 bytes has a 2-byte head, else 4 up to 65,535 bytes.
    let bytes: usize = answer
        .iter()
        .map(|m| m.len() + if m.len() < 126 { 2 } else { 4 })
        .sum();
    assert_eq!(answer.len(), 2);
    assert_eq!(
        end - start,
        Duration::from_secs(u64::try_from(bytes - 1).unwrap())
    );
}

/// Malformed: before the answer, one message per reject reason and the valid copy with an extra key, all of the
/// subscription. The reasons themselves: `malformed_covers_every_reason`.
fn malformed() {
    let rt = running();
    let corpus = fixtures::synthetic(3);
    let handle = spawn(&rt, corpus.clone(), vec![Hostile::Malformed]);
    let mut ws = connect(&handle, 0);
    send(&mut ws, &json!(["REQ", "m", by_id(&corpus[0])]));
    let answer = until_eose(&mut ws, "m");
    assert_eq!(answer.len(), 9);
    assert_eq!(
        verdict(raw_event(&answer[8], "m"), &[]).unwrap().event(),
        &corpus[0]
    );
}

/// NoPong: a ping gets no pong; the `EOSE` of a later `REQ` proves none is on its way. Source of truth: the
/// frame order of one socket.
fn no_pong() {
    let rt = running();
    let handle = spawn(&rt, fixtures::synthetic(3), vec![Hostile::NoPong]);
    let mut ws = connect(&handle, 0);
    ws.send(Message::Ping(vec![7].into())).unwrap();
    send(&mut ws, &json!(["REQ", "p", {"limit": 0}]));
    assert!(until_eose(&mut ws, "p").is_empty());
    assert_eq!(handle.counters(0).pings, 1);
}

/// Refuse: the upgrade gets HTTP 429 with `Retry-After: 120`. The other refusals: `refuse_answers`.
fn refuse() {
    let rt = running();
    let mode = Refusal::Upgrade {
        status: 429,
        retry_after_s: Some(120),
        headers: Vec::new(),
    };
    let handle = spawn(&rt, fixtures::synthetic(3), vec![Hostile::Refuse(mode)]);
    let (status, headers) = refused_upgrade(&handle, 0);
    assert_eq!(
        (status, headers.get("retry-after").map(String::as_str)),
        (429, Some("120"))
    );
}

/// DropWhenUnread: a client that reads gets every live event, and nothing is skipped. The client that does not
/// read: `drop_when_unread_skips`.
fn drop_when_unread() {
    let rt = running();
    let corpus = fixtures::synthetic(100);
    let handle = spawn(
        &rt,
        Vec::new(),
        vec![Hostile::DropWhenUnread { buffer: 16_384 }],
    );
    let mut ws = connect(&handle, 0);
    send(&mut ws, &json!(["REQ", "d", {"limit": 0}]));
    assert!(until_eose(&mut ws, "d").is_empty());
    for e in &corpus {
        handle.publish(0, e.clone());
        assert_eq!(
            verdict(raw_event(&text(&mut ws), "d"), &[])
                .unwrap()
                .event(),
            e
        );
    }
    assert_eq!(handle.counters(0).skipped, 0);
}

/// The status and the headers of a refused upgrade.
fn refused_upgrade(
    handle: &Handle,
    relay: usize,
) -> (u16, std::collections::HashMap<String, String>) {
    let Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Http(answer))) =
        try_connect(handle, relay).map_err(|e| *e)
    else {
        panic!("relay {relay}: the upgrade was not refused by HTTP");
    };
    let headers = answer
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap().to_owned()))
        .collect();
    (answer.status().as_u16(), headers)
}

/// Property: each of the nine socket-level modes gives the bytes or the timing of its row of
/// docs/spec/code.md#replay, with the parameters of the row. Source of truth: each helper names its own.
#[test]
fn each_socket_mode_produces_its_row() {
    flood();
    huge();
    bad_sigs();
    forged_copy();
    slow();
    malformed();
    no_pong();
    refuse();
    drop_when_unread();
}

/// Property: the messages of `Malformed`, read by `core::parse` and the rest of `core::verify::admit`, give each
/// reject reason of docs/spec/collect.md#verification once, in the order of the chain, and the copy with an extra
/// key is accepted with the key counted. Source of truth: the reject list of collect.md#verification.
#[test]
fn malformed_covers_every_reason() {
    let rt = running();
    let corpus = fixtures::synthetic(20);
    let handle = spawn(&rt, corpus.clone(), vec![Hostile::Malformed]);
    let mut ws = connect(&handle, 0);
    // A filter that the first stored event does not match: the cases still match the filter.
    let kind = corpus[7].kind.0;
    send(
        &mut ws,
        &json!(["REQ", "m", {"kinds": [kind], "until": corpus[7].created_at}]),
    );
    let answer = until_eose(&mut ws, "m");
    let reasons: Vec<&str> = answer[..7]
        .iter()
        .map(|m| {
            verdict(raw_event(m, "m"), &[])
                .map(|_| ())
                .unwrap_err()
                .reason()
        })
        .collect();
    let chain = [
        "bad_json",
        "duplicate_key",
        "missing_field",
        "bad_field",
        "too_large",
        "bad_id",
        "bad_sig",
    ];
    assert_eq!(reasons, chain);
    // too_large is one byte over the start value of max_event_size, and the message fits the message limit.
    let large = bigbrotr_core::parse(raw_event(&answer[4], "m").as_bytes())
        .unwrap()
        .event;
    assert_eq!(large.canonical_size(), (512 << 10) + 1);
    assert!(answer[4].len() <= (512 << 10) + 1024);
    let extra = raw_event(&answer[7], "m");
    let accepted = verdict(extra, &[]).unwrap();
    assert_eq!((accepted.extra_keys(), accepted.event().kind.0), (1, kind));
    assert!(
        answer[8..]
            .iter()
            .all(|m| verdict(raw_event(m, "m"), &[]).is_ok())
    );
    // No stored event matches: no case is sent.
    send(&mut ws, &json!(["REQ", "none", {"kinds": [40_000]}]));
    assert!(until_eose(&mut ws, "none").is_empty());
}

/// Property: each `Refuse` variant gives its answer: on the upgrade its status and headers (429 and 503 with
/// `Retry-After: 120`, 403 with and without `cf-mitigated: challenge`, 503 without `Retry-After`); the 21st request
/// in a minute of the tokio clock gets `CLOSED rate-limited:`, and a request a minute later is served again; the
/// rate `NOTICE` is the only answer to its request. The relay's counts hold every upgrade and request. Source of
/// truth: the refused class of docs/spec/collect.md#backoff.
#[test]
fn refuse_answers() {
    let upgrade = |status, retry_after_s, challenge: bool| {
        let headers = if challenge {
            vec![(Header::CfMitigated, "challenge".to_owned())]
        } else {
            Vec::new()
        };
        Hostile::Refuse(Refusal::Upgrade {
            status,
            retry_after_s,
            headers,
        })
    };
    let rt = paused();
    let modes = vec![
        upgrade(429, Some(120), false),
        upgrade(403, None, true),
        upgrade(403, None, false),
        upgrade(503, Some(120), false),
        upgrade(503, None, false),
        Hostile::Refuse(Refusal::RateLimited { per_minute: 20 }),
        Hostile::Refuse(Refusal::Notice(RATE_NOTICE)),
    ];
    let handle = spawn(&rt, fixtures::synthetic(3), modes);
    let handle = std::sync::Arc::new(handle);
    let want = [
        (429, Some("120"), None),
        (403, None, Some("challenge")),
        (403, None, None),
        (503, Some("120"), None),
        (503, None, None),
    ];
    let start = handle.started();
    // The clock stands still while a blocking task runs: every request of it falls in one second.
    let blocking = |f: Blocking| {
        let handle = handle.clone();
        rt.block_on(async { tokio::task::spawn_blocking(move || f(&handle)).await })
            .unwrap()
    };
    blocking(Box::new(move |handle| {
        for (relay, (status, retry_after, cf)) in want.into_iter().enumerate() {
            for _ in 0..2 {
                let (got, headers) = refused_upgrade(handle, relay);
                let header = |name: &str| headers.get(name).map(String::as_str);
                let got = (got, header("retry-after"), header("cf-mitigated"));
                assert_eq!(got, (status, retry_after, cf), "relay {relay}");
            }
            let counts = handle.counters(relay);
            assert_eq!(counts.upgrades, [start; 2]);
            assert!(counts.requests.is_empty());
        }
        None
    }));

    let ws = blocking(Box::new(|handle| {
        let mut ws = connect(handle, 5);
        for i in 0..20 {
            send(&mut ws, &json!(["REQ", format!("r{i}"), {"limit": 1}]));
            assert_eq!(until_eose(&mut ws, &format!("r{i}")).len(), 1);
        }
        send(&mut ws, &json!(["REQ", "r20", {"limit": 1}]));
        let closed = json(&mut ws);
        assert_eq!((&closed[0], &closed[1]), (&json!("CLOSED"), &json!("r20")));
        assert!(closed[2].as_str().unwrap().starts_with("rate-limited:"));
        Some(ws)
    }));
    rt.block_on(tokio::time::advance(MINUTE));
    let mut ws = ws.unwrap();
    blocking(Box::new(move |handle| {
        send(&mut ws, &json!(["REQ", "later", {"limit": 1}]));
        assert_eq!(until_eose(&mut ws, "later").len(), 1);
        let counts = handle.counters(5);
        assert_eq!(counts.upgrades, [start]);
        assert_eq!(counts.requests.len(), 22);
        assert_eq!(counts.requests[..21], [start; 21]);
        assert_eq!(counts.requests[21], start + MINUTE);

        let mut ws = connect(handle, 6);
        send(&mut ws, &json!(["REQ", "n", {"limit": 1}]));
        // The pong closes the answer: an `EVENT` or `EOSE` of the request would come before it.
        ws.send(Message::Ping(vec![1].into())).unwrap();
        let notice = json(&mut ws);
        assert_eq!(notice[0], "NOTICE");
        assert!(notice[1].as_str().unwrap().contains("rate"));
        assert!(matches!(ws.read().unwrap(), Message::Pong(_)));
        assert_eq!(handle.counters(6).requests.len(), 1);
        None
    }));
}

/// Property: a client that stops reading gets, once it reads again, the first 16,384 live events and then only
/// some of the rest, in order; the relay's skipped count is exactly the events it did not get. Source of truth:
/// the order of the published events.
#[test]
fn drop_when_unread_skips() {
    const PUBLISHED: u64 = 200_000;
    let rt = running();
    let handle = spawn(
        &rt,
        Vec::new(),
        vec![Hostile::DropWhenUnread { buffer: 16_384 }],
    );
    let mut ws = connect(&handle, 0);
    send(&mut ws, &json!(["REQ", "d", {"limit": 0}]));
    assert!(until_eose(&mut ws, "d").is_empty());
    // Ids that count up and seconds that count down: each event is stored last, and its number is its id.
    let base = fixtures::synthetic(1).remove(0);
    for n in 0..PUBLISHED {
        let mut e = base.clone();
        e.id.0[..8].copy_from_slice(&n.to_be_bytes());
        e.created_at = SYNTHETIC_BASE - n;
        handle.publish(0, e);
    }
    let skipped = handle.counters(0).skipped;
    let number = |m: &str| {
        let e = bigbrotr_core::parse(raw_event(m, "d").as_bytes())
            .unwrap()
            .event;
        u64::from_be_bytes(e.id.0[..8].try_into().unwrap())
    };
    let got: Vec<u64> = (0..PUBLISHED - skipped)
        .map(|_| number(&text(&mut ws)))
        .collect();
    // The next answer comes after every frame queued before it: nothing else is on its way.
    send(&mut ws, &json!(["REQ", "end", {"limit": 0}]));
    assert!(until_eose(&mut ws, "end").is_empty());
    assert!(skipped > 0);
    assert_eq!(got[..16_384], (0..16_384).collect::<Vec<_>>());
    assert!(got.windows(2).all(|w| w[0] < w[1]));
    // Each skip has its time, in order: load test row 5 judges the live sessions against them.
    let dropped = handle.counters(0).dropped;
    assert_eq!(u64::try_from(dropped.len()).unwrap(), skipped);
    assert!(dropped.windows(2).all(|w| w[0] <= w[1]));
}

/// Property: `live_subscriptions` counts the open subscriptions whose filters all have `limit` 0, and a `CLOSE` of
/// one is a live close with its time; a `CLOSE` of a subscription that asks stored events, of one with a second
/// filter, or of a name never opened is none. Source of truth: the messages the client sends, each step ended by an
/// `EOSE`, which the relay sends after it handled every message before.
#[test]
fn a_close_of_a_live_subscription_is_counted() {
    let rt = running();
    let handle = spawn_beside(&rt, Vec::new(), 1, Vec::new());
    let mut ws = connect(&handle, 0);
    send(&mut ws, &json!(["REQ", "l", {"limit": 0}]));
    assert!(until_eose(&mut ws, "l").is_empty());
    send(&mut ws, &json!(["REQ", "h", {"limit": 5}]));
    until_eose(&mut ws, "h");
    send(&mut ws, &json!(["REQ", "m", {"limit": 0}, {"kinds": [1]}]));
    until_eose(&mut ws, "m");
    assert_eq!(handle.live_subscriptions(0), 1);
    for sub in ["h", "m", "never"] {
        send(&mut ws, &json!(["CLOSE", sub]));
    }
    send(&mut ws, &json!(["REQ", "s1", {"limit": 1}]));
    until_eose(&mut ws, "s1");
    assert!(handle.counters(0).live_closes.is_empty());
    send(&mut ws, &json!(["CLOSE", "l"]));
    send(&mut ws, &json!(["REQ", "s2", {"limit": 1}]));
    until_eose(&mut ws, "s2");
    assert_eq!(handle.live_subscriptions(0), 0);
    assert_eq!(handle.counters(0).live_closes.len(), 1);
}

/// Property: after `forget_streamed` the streamed events of `BadSigs` still reach a live subscription but get no line
/// of `pushed`, and an event that `publish` sends still gets its line. Source of truth: the 100 events the client
/// reads, each of them streamed after the call.
#[test]
fn forgotten_streamed_events_keep_no_line() {
    let rt = running();
    let handle = spawn_beside(&rt, Vec::new(), 1, vec![Hostile::BadSigs { per_s: 1_000 }]);
    handle.forget_streamed();
    let mut ws = connect(&handle, 1);
    send(&mut ws, &json!(["REQ", "l", {"limit": 0}]));
    assert!(until_eose(&mut ws, "l").is_empty());
    for _ in 0..100 {
        let msg = text(&mut ws);
        assert!(msg.starts_with("[\"EVENT\",\"l\","), "{msg}");
    }
    assert!(handle.pushed().is_empty());
    let e = fixtures::synthetic(1).remove(0);
    handle.publish(0, e.clone());
    let lines: Vec<(usize, EventId)> = handle.pushed().iter().map(|p| (p.relay, p.id)).collect();
    assert_eq!(lines, vec![(0, e.id)]);
}

/// The events of a `REQ`, as `core` admits them, in the order received.
fn req(ws: &mut Ws, sub: &str, filter: &Value) -> Vec<Event> {
    send(ws, &json!(["REQ", sub, filter]));
    until_eose(ws, sub)
        .iter()
        .map(|m| verdict(raw_event(m, sub), &[]).unwrap().event().clone())
        .collect()
}

fn ids_of(events: &[Event]) -> BTreeSet<EventId> {
    events.iter().map(|e| e.id).collect()
}

fn ids_filter<'a>(ids: impl IntoIterator<Item = &'a EventId>) -> Value {
    let ids: Vec<String> = ids.into_iter().map(|id| wire::hex(&id.0)).collect();
    json!({ "ids": ids })
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// The ids of the relay's NIP-77 set for the filter: the `need` list of a reconciliation from an empty set, driven
/// by the `negentropy` crate. Each id once: the `BTreeSet` would hide a repeat, so the count is checked.
fn set_of(ws: &mut Ws, sub: &str, filter: &Value) -> BTreeSet<EventId> {
    let mut empty = NegentropyStorageVector::new();
    empty.seal().unwrap();
    let mut client = Negentropy::owned(empty, 0).unwrap();
    send(
        ws,
        &json!([
            "NEG-OPEN",
            sub,
            filter,
            wire::hex(&client.initiate().unwrap())
        ]),
    );
    let mut need = Vec::new();
    loop {
        let msg = json(ws);
        assert_eq!(
            (&msg[0], &msg[1]),
            (&json!("NEG-MSG"), &json!(sub)),
            "{msg}"
        );
        let (mut have, mut got) = (Vec::new(), Vec::new());
        let next = client
            .reconcile_with_ids(&unhex(msg[2].as_str().unwrap()), &mut have, &mut got)
            .unwrap();
        assert!(have.is_empty());
        need.extend(got.iter().map(|id| EventId(id.to_bytes())));
        match next {
            Some(next) => send(ws, &json!(["NEG-MSG", sub, wire::hex(&next)])),
            None => {
                send(ws, &json!(["NEG-CLOSE", sub]));
                let set: BTreeSet<EventId> = need.iter().copied().collect();
                assert_eq!(set.len(), need.len());
                return set;
            }
        }
    }
}

/// SameSecond: 600 validly signed events of one `created_at`, 150 of each generated kind, so a page of 500 is
/// full inside the second. Source of truth: the parameters of the row and `core::verify::admit`.
fn same_second() {
    let rt = running();
    let handle = spawn(
        &rt,
        fixtures::synthetic(20),
        vec![Hostile::SameSecond { events: 600 }],
    );
    let mut ws = connect(&handle, 0);
    let second = json!({"since": SAME_SECOND, "until": SAME_SECOND});
    let events = req(&mut ws, "s", &second);
    assert_eq!(ids_of(&events).len(), 600);
    assert!(events.iter().all(|e| e.created_at == SAME_SECOND));
    for kind in SYNTHETIC_KINDS {
        assert_eq!(events.iter().filter(|e| e.kind.0 == kind).count(), 150);
    }
    let page = req(&mut ws, "p", &json!({"until": SAME_SECOND, "limit": 500}));
    assert_eq!(page.len(), 500);
    assert!(page.iter().all(|e| e.created_at == SAME_SECOND));
}

/// Advertise: a reconciliation from an empty set needs 1,000,000 ids, and any 20 of them asked by `ids` get only
/// `EOSE`; with `serve`, each announced id is served, validly signed. Source of truth: the need list of the
/// `negentropy` crate and `core::verify::admit`.
fn advertise() {
    let rt = running();
    let modes = vec![
        Hostile::Advertise {
            ids: 1_000_000,
            serve: false,
        },
        Hostile::Advertise {
            ids: 30,
            serve: true,
        },
    ];
    let corpus = fixtures::synthetic(10);
    let handle = spawn(&rt, corpus.clone(), modes);
    let before = json!({"until": SYNTHETIC_BASE - 1});
    let mut ws = connect(&handle, 0);
    let need = set_of(&mut ws, "n", &before);
    assert_eq!(need.len(), 1_000_000);
    let sample: Vec<&EventId> = need.iter().step_by(50_000).collect();
    assert_eq!(sample.len(), 20);
    assert!(req(&mut ws, "s", &ids_filter(sample)).is_empty());
    assert!(req(&mut ws, "b", &before).is_empty());
    // The corpus is held and served as on a normal relay.
    assert_eq!(ids_of(&req(&mut ws, "c", &json!({}))), ids_of(&corpus));

    let mut ws = connect(&handle, 1);
    let need = set_of(&mut ws, "n", &before);
    assert_eq!(need.len(), 30);
    assert_eq!(ids_of(&req(&mut ws, "s", &ids_filter(&need))), need);
}

/// AdvertisePopular: its NIP-77 set is the set of a normal relay beside it, and it serves none of those ids,
/// broad or by `ids`. Source of truth: the normal relay's set.
fn advertise_popular() {
    let rt = running();
    let corpus = fixtures::synthetic(50);
    let handle = spawn_beside(&rt, corpus.clone(), 1, vec![Hostile::AdvertisePopular]);
    let normal = set_of(&mut connect(&handle, 0), "n", &json!({}));
    assert_eq!(normal, ids_of(&corpus));
    let mut ws = connect(&handle, 1);
    assert_eq!(set_of(&mut ws, "n", &json!({})), normal);
    assert!(req(&mut ws, "b", &json!({})).is_empty());
    assert!(req(&mut ws, "i", &ids_filter(normal.iter().take(20))).is_empty());
}

/// Withhold: its NIP-77 set is the corpus, and `REQ` serves all of it but the withheld events, broad or by `ids`. Beside
/// it, a relay without `count` answers `COUNT` with `CLOSED`, and `NEG-OPEN` as before. Source of truth: the corpus.
fn withhold() {
    let rt = running();
    let corpus = fixtures::synthetic(50);
    let (kept, served) = corpus.split_at(5);
    let mode = Hostile::Withhold {
        ids: kept.iter().map(|e| e.id).collect(),
    };
    let no_count = Class::Nip77(Nip77 {
        count: false,
        ..Nip77::default()
    });
    let config = Config {
        corpus: corpus.clone(),
        relays: 1,
        rate: Rate::off(),
        hostile: vec![mode],
        classes: vec![no_count],
        served_log: None,
    };
    let handle = rt.block_on(Server::spawn(config)).unwrap();
    let mut ws = connect(&handle, 1);
    assert_eq!(set_of(&mut ws, "n", &json!({})), ids_of(&corpus));
    assert_eq!(ids_of(&req(&mut ws, "b", &json!({}))), ids_of(served));
    let by_id = ids_filter(corpus.iter().map(|e| &e.id));
    assert_eq!(ids_of(&req(&mut ws, "i", &by_id)), ids_of(served));
    let mut ws = connect(&handle, 0);
    send(&mut ws, &json!(["COUNT", "c", {}]));
    assert_eq!(json(&mut ws)[0], "CLOSED");
    assert_eq!(set_of(&mut ws, "n", &json!({})), ids_of(&corpus));
}

/// EmptyAnswer: a filter without `ids` gets an immediate `EOSE`, an empty NIP-77 set and a count of 0; a filter
/// with `ids` gets the event. Source of truth: the corpus.
fn empty_answer() {
    let rt = running();
    let corpus = fixtures::synthetic(50);
    let handle = spawn(&rt, corpus.clone(), vec![Hostile::EmptyAnswer]);
    let mut ws = connect(&handle, 0);
    assert!(req(&mut ws, "b", &json!({})).is_empty());
    assert!(
        req(
            &mut ws,
            "k",
            &json!({"kinds": [1, 6, 7, 1111], "limit": 10})
        )
        .is_empty()
    );
    assert!(set_of(&mut ws, "n", &json!({})).is_empty());
    send(&mut ws, &json!(["COUNT", "c", {}]));
    assert_eq!(json(&mut ws), json!(["COUNT", "c", {"count": 0}]));
    let wanted = [corpus[3].id, corpus[40].id];
    let got = req(&mut ws, "i", &ids_filter(&wanted));
    assert_eq!(ids_of(&got), wanted.into_iter().collect());
}

/// Shuffles: three `REQ`s without `ids` get the corpus in three parts, the fourth the part of the first; a filter with
/// `ids` gets the event. Source of truth: the corpus.
fn shuffles() {
    let rt = running();
    let corpus = fixtures::synthetic(50);
    let handle = spawn(&rt, corpus.clone(), vec![Hostile::Shuffles]);
    let mut ws = connect(&handle, 0);
    let parts = ["a", "b", "c", "d"].map(|sub| ids_of(&req(&mut ws, sub, &json!({}))));
    assert_eq!(parts[0], parts[3]);
    let sum: usize = parts[..3].iter().map(|p| p.len()).sum();
    assert_eq!(sum, corpus.len());
    let all = parts.into_iter().flatten().collect();
    assert_eq!(ids_of(&corpus), all);
    let wanted = [corpus[3].id, corpus[40].id];
    let got = req(&mut ws, "i", &ids_filter(&wanted));
    assert_eq!(ids_of(&got), wanted.into_iter().collect());
}

/// Property: each set-level mode of docs/spec/code.md#replay gives the answers of its row with the parameters of
/// the row. Source of truth: each helper names its own.
#[test]
fn each_set_mode_produces_its_row() {
    same_second();
    advertise();
    advertise_popular();
    withhold();
    shuffles();
    empty_answer();
}

/// Property: in both forms of `HideFromSet` the NIP-77 set lacks some held events, and each one is served by
/// `ids`; a broad `REQ` gets every event in the first form and exactly the set in the second. Source of truth: the
/// corpus against the need list of the `negentropy` crate.
#[test]
fn hide_from_set_serves_by_id() {
    let rt = running();
    let corpus = fixtures::synthetic(200);
    let all = ids_of(&corpus);
    let modes = vec![
        Hostile::HideFromSet { broad_req: false },
        Hostile::HideFromSet { broad_req: true },
    ];
    let handle = spawn(&rt, corpus, modes);
    for (relay, broad_req) in [(0, false), (1, true)] {
        let mut ws = connect(&handle, relay);
        let set = set_of(&mut ws, "n", &json!({}));
        let missing: BTreeSet<EventId> = all.difference(&set).copied().collect();
        assert!(set.is_subset(&all));
        assert!(!missing.is_empty() && !set.is_empty(), "relay {relay}");
        let broad = ids_of(&req(&mut ws, "b", &json!({})));
        assert_eq!(broad, if broad_req { set.clone() } else { all.clone() });
        assert_eq!(ids_of(&req(&mut ws, "i", &ids_filter(&missing))), missing);
    }
}

/// A NIP-42 `AUTH` message for the challenge, signed by `key`.
fn auth(key: &secp256k1::Keypair, url: &str, challenge: &str) -> Value {
    let tags = vec![
        vec!["relay".to_owned(), url.to_owned()],
        vec!["challenge".to_owned(), challenge.to_owned()],
    ];
    let event = fixtures::signed(key, SYNTHETIC_BASE, Kind(22242), tags, String::new());
    json!([
        "AUTH",
        serde_json::from_slice::<Value>(&event.to_json()).unwrap()
    ])
}

/// A connection to an `AuthorOnly` relay, and the challenge that came first.
fn challenged(handle: &Handle, relay: usize) -> (Ws, String) {
    let mut ws = connect(handle, relay);
    let msg = json(&mut ws);
    assert_eq!(msg[0], "AUTH");
    let challenge = msg[1].as_str().unwrap().to_owned();
    (ws, challenge)
}

/// Property: an anonymous reader of an `AuthorOnly` relay gets no event of kind 4, 1059, 78 or 30078 by a broad
/// filter, by kind, by `ids`, by `COUNT`, by the NIP-77 set or live, and an `AUTH` with a wrong challenge changes
/// nothing; a reader authenticated by a valid kind 22242 event gets exactly the restricted events it is a party
/// of, also live. Source of truth: the party table of docs/spec/collect.md#restricted, applied by hand to events
/// made here.
#[test]
fn author_only_restricts() {
    let rt = running();
    let keys = fixtures::keys();
    let key = |i: usize| PubKey(keys[i].x_only_public_key().0.to_byte_array());
    let p = |i: usize| vec!["p".to_owned(), wire::hex(&key(i).0)];
    let at = SYNTHETIC_BASE + 1_000;
    let restricted = [
        // kind 4 by 0 to 1: parties 0 and 1.
        fixtures::signed(&keys[0], at, Kind(4), vec![p(1)], "dm".to_owned()),
        // kind 1059 by 2 to 1: party 1 only.
        fixtures::signed(&keys[2], at, Kind(1059), vec![p(1)], "wrap".to_owned()),
        // kind 78 by 1, tagging 0: party 1 only.
        fixtures::signed(&keys[1], at, Kind(78), vec![p(0)], "app".to_owned()),
        // kind 30078 by 0: party 0 only.
        fixtures::signed(
            &keys[0],
            at,
            Kind(30078),
            vec![vec!["d".to_owned(), "x".to_owned()]],
            "app".to_owned(),
        ),
    ];
    let synthetic = fixtures::synthetic(30);
    let mut corpus = synthetic.clone();
    corpus.extend(restricted.iter().cloned());
    // One relay per reader: the events published live stay on it.
    let handle = spawn(&rt, corpus, vec![Hostile::AuthorOnly; 3]);
    let kinds = json!({"kinds": [4, 1059, 78, 30078]});
    let parties: [(Option<usize>, &[usize]); 3] =
        [(None, &[]), (Some(1), &[0, 1, 2]), (Some(0), &[0, 3])];
    for (relay, (reader, own)) in parties.into_iter().enumerate() {
        let (mut ws, challenge) = challenged(&handle, relay);
        let wrong = auth(
            &keys[reader.unwrap_or(0)],
            &handle.url(relay),
            "another challenge",
        );
        send(&mut ws, &wrong);
        assert_eq!(json(&mut ws)[2], false);
        if let Some(i) = reader {
            send(&mut ws, &auth(&keys[i], &handle.url(relay), &challenge));
            let ok = json(&mut ws);
            assert_eq!((&ok[0], &ok[2]), (&json!("OK"), &json!(true)), "{ok}");
        }
        let own: BTreeSet<EventId> = own.iter().map(|&i| restricted[i].id).collect();
        let mut broad = ids_of(&synthetic);
        broad.extend(&own);
        assert_eq!(ids_of(&req(&mut ws, "b", &json!({}))), broad, "{reader:?}");
        assert_eq!(ids_of(&req(&mut ws, "k", &kinds)), own);
        assert_eq!(
            ids_of(&req(
                &mut ws,
                "i",
                &ids_filter(restricted.iter().map(|e| &e.id))
            )),
            own
        );
        assert_eq!(set_of(&mut ws, "n", &json!({})), broad);
        send(&mut ws, &json!(["COUNT", "c", kinds]));
        assert_eq!(json(&mut ws), json!(["COUNT", "c", {"count": own.len()}]));
        // Live: a new kind 4 from 2 to 1, then a kind 1 that every reader gets; the next message tells which came.
        for sub in ["b", "k", "i"] {
            send(&mut ws, &json!(["CLOSE", sub]));
        }
        send(&mut ws, &json!(["REQ", "live", {"since": at + 1}]));
        assert!(until_eose(&mut ws, "live").is_empty());
        let dm = fixtures::signed(&keys[2], at + 1, Kind(4), vec![p(1)], format!("{reader:?}"));
        let note = fixtures::signed(&keys[2], at + 1, Kind(1), Vec::new(), format!("{reader:?}"));
        handle.publish(relay, dm.clone());
        handle.publish(relay, note.clone());
        let first = verdict(raw_event(&text(&mut ws), "live"), &[])
            .unwrap()
            .event()
            .clone();
        if reader == Some(1) {
            assert_eq!(first, dm);
            assert_eq!(
                verdict(raw_event(&text(&mut ws), "live"), &[])
                    .unwrap()
                    .event(),
                &note
            );
        } else {
            assert_eq!(first, note);
        }
    }
}

/// Property: the `IgnoreUntil` relay answers a `REQ` with `limit` 1 with its newest event whatever the `until`;
/// the `DepthLimit { days: 30 }` relay answers a window older than 30 days before its newest event with only
/// `EOSE`, serves an old id by `ids`, and serves a recent window whole. Source of truth: the `created_at` of the
/// events made here.
#[test]
fn until_and_depth_options() {
    let rt = running();
    let keys = fixtures::keys();
    let day = 86_400;
    let synthetic = fixtures::synthetic(20);
    let newest = synthetic.iter().map(|e| e.created_at).max().unwrap();
    let old: Vec<Event> = [29, 31, 40, 400]
        .iter()
        .map(|d| {
            fixtures::signed(
                &keys[0],
                newest - d * day,
                Kind(1),
                Vec::new(),
                format!("{d} days"),
            )
        })
        .collect();
    let mut corpus = synthetic.clone();
    corpus.extend(old.iter().cloned());
    let modes = vec![Hostile::IgnoreUntil, Hostile::DepthLimit { days: 30 }];
    let handle = spawn(&rt, corpus.clone(), modes);

    let mut ws = connect(&handle, 0);
    // The newest second may hold more than one event: the newest is the one NIP-01 order puts first.
    let first = corpus
        .iter()
        .min_by_key(|e| crate::newest_first(e))
        .unwrap();
    for until in [0, newest - 400 * day, newest - 1, newest] {
        let got = req(&mut ws, "u", &json!({"until": until, "limit": 1}));
        assert_eq!(got, std::slice::from_ref(first), "until {until}");
    }

    let mut ws = connect(&handle, 1);
    let cut = newest - 30 * day;
    for (since, until) in [
        (newest - 45 * day, cut - 1),
        (0, cut - 1),
        (0, newest - 400 * day),
    ] {
        assert!(req(&mut ws, "o", &json!({"since": since, "until": until})).is_empty());
    }
    for e in &old[1..] {
        assert_eq!(
            req(&mut ws, "i", &ids_filter([&e.id])),
            std::slice::from_ref(e)
        );
    }
    let mut recent = ids_of(&synthetic);
    recent.insert(old[0].id);
    assert_eq!(ids_of(&req(&mut ws, "r", &json!({"since": cut}))), recent);
    assert_eq!(ids_of(&req(&mut ws, "a", &json!({}))), recent);
}

/// A client subscribed to the live events of the relay.
fn subscribed(handle: &Handle, relay: usize) -> Ws {
    let mut ws = connect(handle, relay);
    send(&mut ws, &json!(["REQ", "live", {"limit": 0}]));
    assert!(until_eose(&mut ws, "live").is_empty());
    ws
}

/// Publishes the event on the relay; each socket reads it as the next message.
fn live_reaches(handle: &Handle, relay: usize, sockets: &mut [&mut Ws], e: &Event) {
    handle.publish(relay, e.clone());
    for ws in sockets {
        let got = verdict(raw_event(&text(ws), "live"), &[]).unwrap();
        assert_eq!(got.event(), e);
    }
}

/// Reads until the server ends the socket: a close frame or the end of the stream, never a text message.
fn closes(ws: &mut Ws) {
    loop {
        match ws.read() {
            Ok(Message::Close(_)) | Err(_) => return,
            Ok(Message::Text(t)) => panic!("a message on a socket that should close: {t:.200}"),
            Ok(_) => {}
        }
    }
}

/// A stream that counts the bytes it read.
struct Counting {
    tcp: TcpStream,
    read: usize,
}

impl Read for Counting {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.tcp.read(buf)?;
        self.read += n;
        Ok(n)
    }
}

impl Write for Counting {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tcp.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

/// Property: behind `LimitConn { per_address: 2 }` two clients of 127.0.0.1 get 101 and live events; the third
/// gets HTTP 503 without `Retry-After` (`Over::Http503`) or no byte before its read timeout (`Over::Drop`), while
/// the two still get events. Source of truth: the limit of the row of docs/spec/code.md#replay and the events
/// published here.
#[test]
fn limit_conn_third_gets_503() {
    let rt = running();
    let events = fixtures::synthetic(2);
    let modes = vec![
        Hostile::LimitConn {
            per_address: 2,
            over: Over::Http503,
        },
        Hostile::LimitConn {
            per_address: 2,
            over: Over::Drop,
        },
    ];
    let handle = spawn(&rt, Vec::new(), modes);

    let (mut a, mut b) = (subscribed(&handle, 0), subscribed(&handle, 0));
    let (status, headers) = refused_upgrade(&handle, 0);
    assert_eq!(status, 503);
    assert!(!headers.contains_key("retry-after"), "{headers:?}");
    live_reaches(&handle, 0, &mut [&mut a, &mut b], &events[0]);
    assert_eq!(handle.counters(0).upgrades.len(), 3);

    let (mut c, mut d) = (subscribed(&handle, 1), subscribed(&handle, 1));
    let tcp = TcpStream::connect(handle.addr(1)).unwrap();
    // Bounds the wait for the byte that must not come; the assertion is on the bytes, not on the time.
    tcp.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let third = Counting { tcp, read: 0 };
    let Err(tungstenite::HandshakeError::Interrupted(mid)) =
        tungstenite::client::client(handle.url(1), third)
    else {
        panic!("the third connection got an answer");
    };
    assert_eq!(mid.get_ref().get_ref().read, 0);
    live_reaches(&handle, 1, &mut [&mut c, &mut d], &events[1]);
    assert_eq!(handle.counters(1).upgrades.len(), 2);
}

/// Property: after `stop_backend` the open sockets close and every request gets HTTP 503 without `Retry-After`: an
/// upgrade, also one under the limit, and a NIP-11 GET of a relay that served its document before; on a `LimitConn`
/// relay and on a normal one. Source of truth: the document set here, and RFC 9110 for the status.
#[test]
fn limit_conn_backend_down() {
    let rt = running();
    let mode = Hostile::LimitConn {
        per_address: 2,
        over: Over::Http503,
    };
    let handle = spawn_beside(&rt, fixtures::synthetic(3), 1, vec![mode]);
    let doc = json!({"name": "backend"});
    for relay in [1, 0] {
        handle.set_nip11(relay, Some(doc.clone()));
        // Before the two sockets: the proxy counts a GET as a connection.
        assert_eq!(nip11_at(handle.addr(relay), "/"), (200, Some(doc.clone())));
        let (mut a, mut b) = (subscribed(&handle, relay), subscribed(&handle, relay));
        handle.stop_backend(relay);
        closes(&mut a);
        closes(&mut b);
        for _ in 0..3 {
            let (status, headers) = refused_upgrade(&handle, relay);
            assert_eq!(status, 503);
            assert!(!headers.contains_key("retry-after"), "{headers:?}");
        }
        let (head, _) = nip11_raw(handle.addr(relay), "/");
        assert!(head.starts_with("http/1.1 503 "), "relay {relay}: {head}");
        assert!(!head.contains("retry-after"), "{head}");
    }
}

/// Property: the `BrokenAaaa` relay gives the fixed table one host name, an IPv6 address whose TCP connect is
/// refused and an IPv4 address on the same port that answers 101 and serves `REQ`. Source of truth: the connect
/// result of the operating system and the corpus.
#[test]
fn broken_aaaa_serves_v4_only() {
    let rt = running();
    let corpus = fixtures::synthetic(3);
    let handle = spawn_beside(&rt, corpus.clone(), 1, vec![Hostile::BrokenAaaa]);
    assert_eq!(handle.broken_aaaa(0), None);
    let (host, v6, v4) = handle.broken_aaaa(1).unwrap();
    assert_eq!(v6.ip(), std::net::Ipv6Addr::LOCALHOST);
    assert_eq!(v4, handle.addr(1));
    assert_eq!(v6.port(), v4.port());
    assert!(host.ends_with(".test"), "{host}");

    let refused = TcpStream::connect(v6).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::ConnectionRefused);

    let url = format!("ws://{host}:{}/", v4.port());
    let (mut ws, answer) = tungstenite::client::client(url, dial_addr(v4)).unwrap();
    assert_eq!(answer.status().as_u16(), 101);
    assert_eq!(ids_of(&req(&mut ws, "all", &json!({}))), ids_of(&corpus));
}

/// Property: a refused upgrade carries exactly its status, its `Retry-After` and the kept headers it was given (a
/// value of 100 characters included), besides `content-length: 0` and `connection: close`; a header value that
/// HTTP does not allow is refused at spawn. Source of truth: the kept headers of docs/spec/census.md#check-result.
#[test]
fn refuse_keeps_headers() {
    let via = format!("1.1 {}", "v".repeat(96));
    assert_eq!(via.len(), 100);
    let blocked = vec![
        (Header::CfMitigated, "challenge".to_owned()),
        (Header::Server, "cloudflare".to_owned()),
        (Header::Via, via.clone()),
    ];
    let upgrade = |status, retry_after_s, headers| Refusal::Upgrade {
        status,
        retry_after_s,
        headers,
    };
    let cases = [
        upgrade(403, None, blocked),
        upgrade(429, Some(120), Vec::new()),
        upgrade(503, Some(120), Vec::new()),
        upgrade(503, None, vec![(Header::Server, "nginx".to_owned())]),
    ];
    let rt = running();
    let handle = spawn(
        &rt,
        Vec::new(),
        cases.iter().cloned().map(Hostile::Refuse).collect(),
    );
    let names = |h: Header| match h {
        Header::Server => "server",
        Header::CfMitigated => "cf-mitigated",
        Header::Via => "via",
    };
    for (relay, case) in cases.iter().enumerate() {
        let Refusal::Upgrade {
            status,
            retry_after_s,
            headers,
        } = case
        else {
            unreachable!()
        };
        let mut want: std::collections::HashMap<String, String> = headers
            .iter()
            .map(|(h, v)| (names(*h).to_owned(), v.clone()))
            .collect();
        if let Some(s) = retry_after_s {
            want.insert("retry-after".to_owned(), s.to_string());
        }
        want.insert("content-length".to_owned(), "0".to_owned());
        want.insert("connection".to_owned(), "close".to_owned());
        assert_eq!(
            refused_upgrade(&handle, relay),
            (*status, want),
            "relay {relay}"
        );
    }

    let bad = Hostile::Refuse(Refusal::Upgrade {
        status: 403,
        retry_after_s: None,
        headers: vec![(Header::Via, "a\nb".to_owned())],
    });
    let spawned = rt.block_on(Server::spawn(Config {
        corpus: Vec::new(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![bad.clone()],
        classes: Vec::new(),
        served_log: None,
    }));
    assert_eq!(
        spawned.err().map(|e| e.kind()),
        Some(std::io::ErrorKind::InvalidInput)
    );
    let set = handle.set_hostile(0, Some(bad)).unwrap_err();
    assert_eq!(set.kind(), std::io::ErrorKind::InvalidInput);
}

/// Property: a live socket opened before `set_hostile(Refuse 429)` keeps getting events, a new upgrade gets 429,
/// and `set_hostile(None)` makes new upgrades succeed again; `BrokenAaaa` is refused after spawn. Source of truth:
/// the events published here.
#[test]
fn mode_switch_keeps_open_socket() {
    let rt = running();
    let events = fixtures::synthetic(2);
    let handle = spawn_beside(&rt, Vec::new(), 1, Vec::new());
    let mut ws = subscribed(&handle, 0);
    let refuse = Hostile::Refuse(Refusal::Upgrade {
        status: 429,
        retry_after_s: Some(120),
        headers: Vec::new(),
    });
    handle.set_hostile(0, Some(refuse)).unwrap();
    live_reaches(&handle, 0, &mut [&mut ws], &events[0]);
    let (status, headers) = refused_upgrade(&handle, 0);
    assert_eq!(
        (status, headers.get("retry-after").map(String::as_str)),
        (429, Some("120"))
    );
    live_reaches(&handle, 0, &mut [&mut ws], &events[1]);

    handle.set_hostile(0, None).unwrap();
    let mut fresh = subscribed(&handle, 0);
    let later = &fixtures::synthetic(3)[2];
    live_reaches(&handle, 0, &mut [&mut ws, &mut fresh], later);
    let broken = handle
        .set_hostile(0, Some(Hostile::BrokenAaaa))
        .unwrap_err();
    assert_eq!(broken.kind(), std::io::ErrorKind::InvalidInput);
}

/// Property: after `cut_all` every relay, normal and hostile, refuses a TCP connect and its live sockets close;
/// after `restore_all` every relay serves `REQ` again on its address. Source of truth: the connect result of the
/// operating system and the corpus.
#[test]
fn cut_all_and_back() {
    let rt = running();
    let corpus = fixtures::synthetic(3);
    let mode = Hostile::LimitConn {
        per_address: 2,
        over: Over::Http503,
    };
    let handle = spawn_beside(&rt, corpus.clone(), 2, vec![mode, Hostile::BrokenAaaa]);
    let mut live: Vec<Ws> = (0..4).map(|r| subscribed(&handle, r)).collect();
    rt.block_on(handle.cut_all());
    for (relay, ws) in live.iter_mut().enumerate() {
        closes(ws);
        let refused = TcpStream::connect(handle.addr(relay)).unwrap_err();
        assert_eq!(
            refused.kind(),
            std::io::ErrorKind::ConnectionRefused,
            "relay {relay}"
        );
    }
    rt.block_on(handle.restore_all()).unwrap();
    for relay in 0..4 {
        let mut ws = connect(&handle, relay);
        assert_eq!(
            ids_of(&req(&mut ws, "all", &json!({}))),
            ids_of(&corpus),
            "relay {relay}"
        );
    }
}

/// Property: `cut_all` and `restore_all` bring back the `Flood` and `BadSigs` streams of the mode at spawn, not
/// those of `set_hostile`: the Flood relay switched to normal streams again, the normal relay switched to `BadSigs`
/// streams nothing. Source of truth: the doc of `Handle::set_hostile` and the rates of the two modes.
#[test]
fn restart_keeps_spawn_streams() {
    let rt = paused();
    let flood = Hostile::Flood {
        months: 1,
        per_s: 1_000,
    };
    let handle = spawn_beside(&rt, Vec::new(), 1, vec![flood]);
    handle.set_hostile(1, None).unwrap();
    handle
        .set_hostile(0, Some(Hostile::BadSigs { per_s: 10_000 }))
        .unwrap();
    rt.block_on(handle.cut_all());
    let before = handle.pushed().len();
    rt.block_on(handle.restore_all()).unwrap();

    let url = handle.url(1);
    let tcp = dial(&handle, 1);
    let blocking = move || {
        let mut ws = tungstenite::client(url, tcp).unwrap().0;
        send(&mut ws, &json!(["REQ", "live", {"limit": 0}]));
        assert!(until_eose(&mut ws, "live").is_empty());
        ws
    };
    let mut ws = rt
        .block_on(async { tokio::task::spawn_blocking(blocking).await })
        .unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let got: Vec<bool> = (0..3)
            .map(|_| verdict(raw_event(&text(&mut ws), "live"), &[]).is_ok())
            .collect();
        let _ = tx.send(got);
    });
    // Three signed events of the Flood relay: its stream is back.
    assert_eq!(rt.block_on(rx).unwrap(), vec![true; 3]);
    // In the 3 ms of the paused clock a BadSigs stream of 10,000 a second would have pushed about 30 events.
    let after: Vec<usize> = handle.pushed()[before..].iter().map(|p| p.relay).collect();
    assert!(
        after.len() >= 3 && after.iter().all(|r| *r == 1),
        "{after:?}"
    );
}

/// Reads until the server ends the socket. A read that runs into the read limit fails: the server left it open.
fn closed_by_server(ws: &mut Ws) {
    loop {
        match ws.read() {
            Ok(Message::Close(_))
            | Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                return;
            }
            Ok(Message::Text(t)) => panic!("a message on a socket that should close: {t:.200}"),
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                panic!("the server left the socket open")
            }
            Err(_) => return,
        }
    }
}

/// Property: a client whose upgrade got 101 is closed by a `stop_backend` that runs right after it, with no step
/// between: the connection is registered under the lock that answered the upgrade. Each of 64 relays plays the
/// sequence once on a runtime of several threads, so the server task may still run when `stop_backend` does.
/// Source of truth: the one socket that this test opens on each relay, which it reads to its end.
#[test]
fn stop_backend_closes_a_fresh_upgrade() {
    let rt = running();
    let handle = spawn_beside(&rt, Vec::new(), 64, Vec::new());
    for relay in 0..64 {
        let mut ws = connect(&handle, relay);
        handle.stop_backend(relay);
        closed_by_server(&mut ws);
        let (status, _) = refused_upgrade(&handle, relay);
        assert_eq!(status, 503, "relay {relay}");
    }
}

/// Property: two relays on one listener differ by path, each with its own mode: `/a` refuses the upgrade with 429,
/// `/b` gives 101 and the corpus; a path of no relay gets 404; each relay counts only its own upgrades; `kill` of
/// one closes the listener, `restart` serves both paths again. Source of truth: the corpus given at spawn and the
/// statuses of docs/spec/census.md#alias-test, step 1 (a 429 is no answer about the path, a 404 routes by path).
#[test]
fn paths_on_one_port() {
    let rt = running();
    let corpus = fixtures::synthetic(20);
    let refuse = Refusal::Upgrade {
        status: 429,
        retry_after_s: None,
        headers: Vec::new(),
    };
    let config = Config {
        corpus: corpus.clone(),
        relays: 1,
        rate: Rate::off(),
        hostile: vec![Hostile::Refuse(refuse)],
        classes: Vec::new(),
        served_log: None,
    };
    let paths = vec![vec![
        (At::Exact("/a".to_owned()), 1),
        (At::Exact("/b".to_owned()), 0),
    ]];
    let handle = rt
        .block_on(Server::spawn_with_paths(config, paths))
        .unwrap();
    let port = handle.addr(0).port();
    assert_eq!(handle.addr(1), handle.addr(0));
    assert_eq!(handle.url(1), format!("ws://127.0.0.1:{port}/a"));
    assert_eq!(handle.url(0), format!("ws://127.0.0.1:{port}/b"));

    let status_at = |path: &str| upgrade_status(handle.addr(0), path);
    let serves_corpus = || {
        let mut ws = connect(&handle, 0);
        assert_eq!(ids_of(&req(&mut ws, "b", &json!({}))), ids_of(&corpus));
    };
    assert_eq!(refused_upgrade(&handle, 1).0, 429);
    serves_corpus();
    assert_eq!(status_at("/c"), 404);
    assert_eq!(status_at("/a/b"), 404);
    // `/a` with a query is `/a`.
    assert_eq!(status_at("/a?x=1"), 429);
    assert_eq!(handle.counters(1).upgrades.len(), 2);
    assert_eq!(handle.counters(0).upgrades.len(), 1);

    rt.block_on(handle.kill(1));
    assert!(TcpStream::connect(handle.addr(0)).is_err());
    // A second relay of the same listener: nothing more to stop, and its restart finds the listener closed.
    rt.block_on(handle.kill(0));
    rt.block_on(handle.restart(0)).unwrap();
    rt.block_on(handle.restart(1)).unwrap();
    assert_eq!(refused_upgrade(&handle, 1).0, 429);
    serves_corpus();
}

/// The status of the answer to an upgrade of `path` on the listener `addr`.
fn upgrade_status(addr: SocketAddr, path: &str) -> u16 {
    match tungstenite::client::client(format!("ws://{addr}{path}"), dial_addr(addr)) {
        Ok((_, answer)) => answer.status().as_u16(),
        Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Http(answer))) => {
            answer.status().as_u16()
        }
        Err(e) => panic!("{path}: {e}"),
    }
}

/// A client on `path` of the listener `addr`.
fn connect_path(addr: SocketAddr, path: &str) -> Ws {
    tungstenite::client::client(format!("ws://{addr}{path}"), dial_addr(addr))
        .unwrap()
        .0
}

/// A NIP-11 GET of `path` on the listener `addr`, written and read by hand: the head of the answer in lower case, and
/// its body.
fn nip11_raw(addr: SocketAddr, path: &str) -> (String, Vec<u8>) {
    let mut tcp = TcpStream::connect(addr).unwrap();
    tcp.set_read_timeout(Some(READ_LIMIT)).unwrap();
    let head =
        format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nAccept: application/nostr+json\r\n\r\n");
    tcp.write_all(head.as_bytes()).unwrap();
    let mut all = Vec::new();
    tcp.read_to_end(&mut all).unwrap();
    let end = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = std::str::from_utf8(&all[..end])
        .unwrap()
        .to_ascii_lowercase();
    (head, all.split_off(end + 4))
}

/// The status of a NIP-11 GET of `path` on the listener `addr`, and the document of a 200.
fn nip11_at(addr: SocketAddr, path: &str) -> (u16, Option<Value>) {
    let (head, body) = nip11_raw(addr, path);
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (
        status,
        (status == 200).then(|| serde_json::from_slice(&body).unwrap()),
    )
}

/// A path of the form the census dials to find a catch-all host (docs/spec/census.md#alias-no-event).
const PROBE: &str = "/bb-0123456789abcdef";

/// Property: a relay at `At::Below("/relay")` and no default: an upgrade of `/relay`, `/relay/x` and
/// `/relay/bb-<16 hex>` gets the corpus, and a NIP-11 GET of each the document of the relay; `/x`, the probe path at
/// the root and `/relayx` get 404, a GET and an upgrade. Source of truth: the corpus and the document given, and the
/// statuses of the 11 hosts of docs/spec/census.md#alias-no-event (404 at the root, served below `/relay`).
#[test]
fn paths_below() {
    let rt = running();
    let corpus = fixtures::synthetic(10);
    let config = Config {
        corpus: corpus.clone(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    };
    let paths = vec![vec![(At::Below("/relay".to_owned()), 0)]];
    let handle = rt
        .block_on(Server::spawn_with_paths(config, paths))
        .unwrap();
    let doc = json!({"name": "below"});
    handle.set_nip11(0, Some(doc.clone()));
    let addr = handle.addr(0);
    assert_eq!(handle.url(0), format!("ws://{addr}/relay"));
    let served = [
        "/relay".to_owned(),
        "/relay/x".to_owned(),
        format!("/relay{PROBE}"),
    ];
    for path in &served {
        let mut ws = connect_path(addr, path);
        assert_eq!(
            ids_of(&req(&mut ws, "s", &json!({}))),
            ids_of(&corpus),
            "{path}"
        );
        assert_eq!(nip11_at(addr, path), (200, Some(doc.clone())), "{path}");
    }
    for path in ["/x", PROBE, "/relayx", "/"] {
        assert_eq!(nip11_at(addr, path), (404, None), "{path}");
        assert_eq!(upgrade_status(addr, path), 404, "{path}");
    }
    assert_eq!(handle.counters(0).upgrades.len(), served.len());
}

/// Property: the haven form: a default relay and a relay at the exact path `/inbox`, each with its own document and
/// its own event. `/`, `/x` and `/inbox/x` reach the default, `/inbox` and `/inbox?x=1` the other: the upgrade gets
/// the event of that relay alone, the GET its document, and each relay counts only its own upgrades. Source of truth:
/// the events published to each relay, the documents given, and the paths of haven in
/// docs/spec/census.md#alias-no-event.
#[test]
fn paths_default() {
    let rt = running();
    let events = fixtures::synthetic(2);
    let config = Config {
        corpus: Vec::new(),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    };
    let paths = vec![vec![(At::Default, 0), (At::Exact("/inbox".to_owned()), 1)]];
    let handle = rt
        .block_on(Server::spawn_with_paths(config, paths))
        .unwrap();
    let docs = [json!({"name": "root"}), json!({"name": "inbox"})];
    for (relay, (doc, event)) in docs.iter().zip(&events).enumerate() {
        handle.set_nip11(relay, Some(doc.clone()));
        handle.publish(relay, event.clone());
    }
    let addr = handle.addr(0);
    assert_eq!(handle.url(0), format!("ws://{addr}/"));
    assert_eq!(handle.url(1), format!("ws://{addr}/inbox"));
    let reach = [
        ("/", 0),
        ("/x", 0),
        ("/inbox/x", 0),
        ("/inbox", 1),
        ("/inbox?x=1", 1),
    ];
    for (path, relay) in reach {
        let mut ws = connect_path(addr, path);
        let got = ids_of(&req(&mut ws, "s", &json!({})));
        assert_eq!(got, ids_of(&events[relay..=relay]), "{path}");
        assert_eq!(
            nip11_at(addr, path),
            (200, Some(docs[relay].clone())),
            "{path}"
        );
    }
    assert_eq!(handle.counters(0).upgrades.len(), 3);
    assert_eq!(handle.counters(1).upgrades.len(), 2);
}

/// Property: the match order of a shared listener is the exact path, then the longest path below which the path is,
/// then the default; a path below one is at a `/` after it. Source of truth: the order of
/// docs/spec/code.md#replay-paths, written out by hand for each path.
#[test]
fn paths_match_order() {
    let paths = vec![
        (At::Default, 0),
        (At::Below("/a".to_owned()), 1),
        (At::Below("/a/b".to_owned()), 2),
        (At::Exact("/a/b/c".to_owned()), 3),
        (At::Exact("/a".to_owned()), 4),
    ];
    let cases = [
        ("/", 0),
        ("/ab", 0),
        ("/a", 4),
        ("/a/", 1),
        ("/a/x", 1),
        ("/a/bc", 1),
        ("/a/b", 2),
        ("/a/b/c", 3),
        ("/a/b/c/d", 2),
    ];
    for (route, relay) in cases {
        assert_eq!(crate::reached(&paths, route), Some(relay), "{route}");
    }
    assert_eq!(crate::reached(&paths[1..], "/ab"), None);
}

/// The modes that answer on paths a shared listener routes to no relay: `CatchAll` on every path of its host,
/// `Rebind(Chain)` on `/hop/<k>`.
fn path_bound_modes() -> [Hostile; 3] {
    [
        Hostile::CatchAll {
            nip11_root_only: true,
            volatile_limit: false,
        },
        Hostile::CatchAll {
            nip11_root_only: false,
            volatile_limit: true,
        },
        Hostile::Rebind(Redirect::Chain(2)),
    ]
}

/// Property: `spawn_with_paths` refuses each entry it cannot serve, by name: a bad path, a path twice, two defaults
/// on one listener, a path below a relay that ends with `/`, a relay on two paths or none, and a relay whose mode binds its own listeners or answers on other paths of its host.
/// Source of truth: the doc of `Server::spawn_with_paths`; a probe at beca8b7 showed `CatchAll` at `/a` answer
/// 404 to `/a` and `/a/x`, and `Rebind(Chain(2))` at `/a` redirect to `/hop/1`, which got 404.
#[test]
fn paths_refused() {
    let rt = running();
    let hostile = [
        vec![Hostile::TwoPorts(Pair::Same), Hostile::BrokenAaaa],
        path_bound_modes().to_vec(),
    ]
    .concat();
    let config = || Config {
        corpus: Vec::new(),
        relays: 2,
        rate: Rate::off(),
        hostile: hostile.clone(),
        classes: Vec::new(),
        served_log: None,
    };
    let mut cases = vec![
        vec![vec![(At::Exact("a".to_owned()), 0)]],
        vec![vec![(At::Exact("/a?x".to_owned()), 0)]],
        vec![vec![
            (At::Exact("/a".to_owned()), 0),
            (At::Exact("/a".to_owned()), 1),
        ]],
        vec![
            vec![(At::Exact("/a".to_owned()), 0)],
            vec![(At::Exact("/b".to_owned()), 0)],
        ],
        vec![vec![(At::Exact("/a".to_owned()), 9)]],
        vec![vec![(At::Default, 0), (At::Default, 1)]],
        vec![vec![
            (At::Below("/a".to_owned()), 0),
            (At::Below("/a".to_owned()), 1),
        ]],
        vec![vec![(At::Below("/".to_owned()), 0)]],
        vec![vec![(At::Below("/a/".to_owned()), 0)]],
        vec![vec![(At::Below("a".to_owned()), 0)]],
    ];
    for relay in 2..2 + hostile.len() {
        cases.push(vec![vec![(At::Exact("/a".to_owned()), relay)]]);
    }
    for paths in cases {
        let what = format!("{paths:?}");
        let Err(e) = rt.block_on(Server::spawn_with_paths(config(), paths)) else {
            panic!("{what} was served");
        };
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{what}");
    }
}

/// Property: `set_hostile` refuses, on a relay with a path, each mode that answers on other paths of its host, and
/// keeps the mode it had: the relay still refuses the upgrade with 429. A relay on its own listener takes the same
/// modes. Source of truth: the doc of `Handle::set_hostile` and the 429 given at spawn.
#[test]
fn set_hostile_refuses_path_bound_modes() {
    let rt = running();
    let refuse = Refusal::Upgrade {
        status: 429,
        retry_after_s: None,
        headers: Vec::new(),
    };
    let config = Config {
        corpus: Vec::new(),
        relays: 1,
        rate: Rate::off(),
        hostile: vec![Hostile::Refuse(refuse)],
        classes: Vec::new(),
        served_log: None,
    };
    let paths = vec![vec![(At::Exact("/a".to_owned()), 1)]];
    let handle = rt
        .block_on(Server::spawn_with_paths(config, paths))
        .unwrap();
    for mode in path_bound_modes() {
        let e = handle.set_hostile(1, Some(mode.clone())).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{mode:?}");
        handle.set_hostile(0, Some(mode.clone())).unwrap();
    }
    assert_eq!(refused_upgrade(&handle, 1).0, 429);
}

/// SHA-256 of FIPS 180-4, written here so the id check of `oversized_two_forms` shares no code with `core` or
/// replay.
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bits = u64::try_from(data.len()).unwrap() * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for block in msg.chunks(64) {
        let mut w = [0u32; 64];
        for (i, word) in block.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes(word.try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            (hh, g, f, e, d, c, b, a) = (g, f, e, d.wrapping_add(t1), c, b, a, t1.wrapping_add(t2));
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 32];
    for (chunk, word) in out.chunks_mut(4).zip(h) {
        chunk.copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// A JSON string as NIP-01 serializes it: `"`, `\`, line feed, carriage return, tab, backspace and form feed by
/// their short escapes, every other character as itself. The fixture has no other control character.
fn nip01_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if c.is_control() => panic!("a control character NIP-01 does not name: {c:?}"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// One event, read from the JSON value of an `EVENT` message by `serde_json` and written back by NIP-01 by hand.
struct Nip01 {
    id: String,
    pubkey: String,
    sig: String,
    /// `[0,pubkey,created_at,kind,tags,content]`, the bytes the id covers.
    preimage: String,
    /// The compact object of the seven fields in the NIP-01 order: its length is the canonical size.
    canonical: String,
}

fn nip01(msg: &str, sub: &str) -> Nip01 {
    let v: Value = serde_json::from_str(msg).unwrap();
    assert_eq!((&v[0], &v[1]), (&json!("EVENT"), &json!(sub)));
    let e = &v[2];
    let field = |k: &str| e[k].as_str().unwrap().to_owned();
    let (id, pubkey, sig) = (field("id"), field("pubkey"), field("sig"));
    let created_at = e["created_at"].as_u64().unwrap();
    let kind = e["kind"].as_u64().unwrap();
    let tags: Vec<String> = e["tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            let t: Vec<String> = t
                .as_array()
                .unwrap()
                .iter()
                .map(|s| nip01_string(s.as_str().unwrap()))
                .collect();
            format!("[{}]", t.join(","))
        })
        .collect();
    let tags = format!("[{}]", tags.join(","));
    let content = nip01_string(e["content"].as_str().unwrap());
    let preimage = format!("[0,\"{pubkey}\",{created_at},{kind},{tags},{content}]");
    let canonical = format!(
        "{{\"id\":\"{id}\",\"pubkey\":\"{pubkey}\",\"created_at\":{created_at},\"kind\":{kind},\"tags\":{tags},\"content\":{content},\"sig\":\"{sig}\"}}"
    );
    Nip01 {
        id,
        pubkey,
        sig,
        preimage,
        canonical,
    }
}

/// The two messages of `OversizedTwoForms` for `sub`, in order, read before its `EOSE`; the rest of the answer
/// is the normal one.
fn two_forms(answer: &[String], sub: &str, rest: &[Event]) -> (String, String) {
    assert_eq!(answer.len(), 2 + rest.len(), "{sub}");
    for (msg, e) in answer[2..].iter().zip(rest) {
        assert_eq!(verdict(raw_event(msg, sub), &[]).unwrap().event(), e);
    }
    (answer[0].clone(), answer[1].clone())
}

/// Checks the hostile case of `oversized_two_forms` on the two messages of one `REQ`.
fn check_two_forms(compact: &str, escaped: &str, sub: &str, kind: u16, created_at: u64) {
    let (a, b) = (nip01(compact, sub), nip01(escaped, sub));
    // One event: the same fields, the same canonical form and so one id and one signature.
    assert_eq!(a.canonical, b.canonical);
    assert_eq!(a.preimage, b.preimage);
    let parsed = |m: &str| serde_json::from_str::<Value>(m).unwrap()[2].clone();
    assert_eq!(parsed(compact), parsed(escaped));
    assert_eq!(parsed(compact)["kind"], json!(kind));
    assert_eq!(parsed(compact)["created_at"], json!(created_at));
    // The id is SHA-256 of the preimage, and the signature is a BIP-340 signature of it by the pubkey.
    assert_eq!(wire::hex(&sha256(a.preimage.as_bytes())), a.id);
    let pubkey =
        secp256k1::XOnlyPublicKey::from_byte_array(unhex(&a.pubkey).try_into().unwrap()).unwrap();
    let sig = secp256k1::schnorr::Signature::from_byte_array(unhex(&a.sig).try_into().unwrap());
    secp256k1::schnorr::verify(&sig, &unhex(&a.id), &pubkey).unwrap();
    // One canonical size, one byte above the limit; the compact message is the canonical object as is.
    assert_eq!(a.canonical.len(), MAX_EVENT_SIZE + 1);
    assert_eq!(raw_event(compact, sub), a.canonical);
    // Different lengths on the wire, and both inside the message limit, so the size check sees both.
    assert!(
        escaped.len() > compact.len(),
        "{} {}",
        escaped.len(),
        compact.len()
    );
    assert!(escaped.len() <= MAX_EVENT_SIZE + 1024, "{}", escaped.len());
    // The escaped form: `\u` of characters that have a short form, and a surrogate pair; none in the compact one.
    let content = |m: &str| {
        let at = m.find("\"content\":").unwrap();
        m[at..m.len().min(at + 200)].to_owned()
    };
    for form in [
        "\\u0022",
        "\\u005C",
        "\\u000A",
        "\\u0009",
        "\\u0008",
        "\\u000C",
        "\\u000D",
        "\\u002F",
        "\\u0020",
        "\\u00E9",
        "\\uD83D\\uDE00",
    ] {
        assert!(content(escaped).contains(form), "{form} missing");
        assert!(!compact.contains(form), "{form} in the compact form");
    }
    assert!(content(compact).contains("\\\"\\\\\\n\\t\\b\\f\\r/ \u{e9}\u{1f600}x"));
    // core reads both as the one event, and refuses both by the canonical size.
    for raw in [raw_event(compact, sub), raw_event(escaped, sub)] {
        let event = verdict_up_to(raw, &[], MAX_EVENT_SIZE + 1)
            .unwrap()
            .event()
            .clone();
        assert_eq!(event.canonical_size(), MAX_EVENT_SIZE + 1);
        assert_eq!(wire::hex(&event.id.0), a.id);
        assert_eq!(
            verdict(raw, &[]).map(|_| ()),
            Err(Reject::TooLarge(Kind(kind)))
        );
    }
}

/// Property: on each `REQ`, before its normal answer, an `OversizedTwoForms` relay sends one event twice: compact
/// and with `\u` escapes in `content`. The two messages carry one event with one id and a valid signature, have one
/// canonical size one byte above `max_event_size`, and differ in length; the escaped one has `\u` forms of
/// characters with a short escape and a surrogate pair, and is valid JSON. The relay listens on 127.0.0.1.
/// Sources of truth: `serde_json` as the strict JSON parser, the NIP-01 serialization written above by hand,
/// SHA-256 of FIPS 180-4 written above by hand (checked on its test vector), and the BIP-340 check of `secp256k1`.
#[test]
fn oversized_two_forms() {
    assert_eq!(
        wire::hex(&sha256(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    let rt = running();
    let corpus = fixtures::synthetic(3);
    let (kind, created_at) = (30_023, fixtures::SYNTHETIC_BASE + 7);
    let mode = Hostile::OversizedTwoForms {
        kind: Kind(kind),
        created_at,
    };
    let handle = spawn(&rt, corpus.clone(), vec![mode]);
    assert_eq!(
        handle.addr(0).ip(),
        std::net::IpAddr::from(std::net::Ipv4Addr::LOCALHOST)
    );
    let mut ws = connect(&handle, 0);
    send(&mut ws, &json!(["REQ", "o", by_id(&corpus[0])]));
    let answer = until_eose(&mut ws, "o");
    let (compact, escaped) = two_forms(&answer, "o", &corpus[..1]);
    check_two_forms(&compact, &escaped, "o", kind, created_at);
    // A second REQ gets the same two messages again.
    send(&mut ws, &json!(["REQ", "o", {"limit": 0}]));
    assert_eq!(
        two_forms(&until_eose(&mut ws, "o"), "o", &[]),
        (compact, escaped)
    );
}

/// Property: two `REQ` sent at once, on one connection and on two, each get both messages of
/// `OversizedTwoForms`, compact first, then their own normal answer and `EOSE`. Source of truth: the frame order
/// of each socket and the two messages of the first `REQ` of a fresh connection.
#[test]
fn oversized_two_forms_on_concurrent_reqs() {
    let rt = running();
    let corpus = fixtures::synthetic(3);
    let mode = Hostile::OversizedTwoForms {
        kind: Kind(1),
        created_at: fixtures::SYNTHETIC_BASE,
    };
    let handle = spawn(&rt, corpus.clone(), vec![mode]);
    let mut first = connect(&handle, 0);
    send(&mut first, &json!(["REQ", "ref", {"limit": 0}]));
    let expected = two_forms(&until_eose(&mut first, "ref"), "ref", &[]);
    let for_sub = |sub: &str| {
        let swap =
            |m: &str| m.replacen("[\"EVENT\",\"ref\",", &format!("[\"EVENT\",\"{sub}\","), 1);
        (swap(&expected.0), swap(&expected.1))
    };

    // One connection: both REQ leave before any answer is read.
    send(&mut first, &json!(["REQ", "a", by_id(&corpus[0])]));
    send(&mut first, &json!(["REQ", "b", by_id(&corpus[1])]));
    let mut seen: Vec<String> = Vec::new();
    while seen.len() < 2 * 4 {
        seen.push(text(&mut first));
    }
    for (sub, e) in [("a", &corpus[0]), ("b", &corpus[1])] {
        let head = format!("[\"EVENT\",\"{sub}\",");
        let eose = json!(["EOSE", sub]).to_string();
        let own: Vec<String> = seen
            .iter()
            .filter(|m| m.starts_with(&head) || **m == eose)
            .cloned()
            .collect();
        assert_eq!(own.last(), Some(&eose), "{sub}");
        let got = two_forms(&own[..own.len() - 1], sub, std::slice::from_ref(e));
        assert_eq!(got, for_sub(sub));
    }

    // Two connections: both REQ leave before either socket is read.
    let mut second = connect(&handle, 0);
    send(&mut first, &json!(["REQ", "c", {"limit": 0}]));
    send(&mut second, &json!(["REQ", "c", {"limit": 0}]));
    for ws in [&mut first, &mut second] {
        let got = two_forms(&until_eose(ws, "c"), "c", &[]);
        assert_eq!(got, for_sub("c"));
    }
}

/// Sends a ping and reads its pong as the next message: the relay sent nothing more for the requests before it.
fn nothing_more(ws: &mut Ws) {
    ws.send(Message::Ping(vec![9].into())).unwrap();
    match ws.read().unwrap() {
        Message::Pong(_) => {}
        other => panic!("a message before the pong: {other:.200}"),
    }
}

/// The frames of a `REQ` up to and with its `EOSE`, as the relay wrote them.
fn answer(ws: &mut Ws, sub: &str, filters: &[Value]) -> Vec<String> {
    let mut msg = vec![json!("REQ"), json!(sub)];
    msg.extend(filters.iter().cloned());
    send(ws, &Value::Array(msg));
    until_eose(ws, sub)
}

/// Sends a `REQ` and checks that its one answer is the `CLOSED` of `RefuseOld`.
fn refused_old(ws: &mut Ws, sub: &str, filters: &[Value]) {
    let mut msg = vec![json!("REQ"), json!(sub)];
    msg.extend(filters.iter().cloned());
    send(ws, &Value::Array(msg));
    let closed = json(ws);
    assert_eq!(closed.as_array().unwrap().len(), 3, "{closed}");
    assert_eq!((&closed[0], &closed[1]), (&json!("CLOSED"), &json!(sub)));
    assert!(closed[2].as_str().unwrap().starts_with("restricted:"));
    nothing_more(ws);
}

/// Property: `RefuseOpen` answers a `REQ` that has a filter with no kind, author, id or tag with one `CLOSED blocked:`,
/// also with a time window and beside a filter that it takes; a filter that names one of them gets its events and
/// `EOSE`. Source of truth: the policy `NoEmptyFilters` of khatru, the cases worked out by hand.
#[test]
fn refuse_open_wants_a_name() {
    let rt = running();
    let handle = spawn(&rt, fixtures::synthetic(3), vec![Hostile::RefuseOpen]);
    let mut ws = connect(&handle, 0);
    for (i, filters) in [
        vec![json!({"limit": 1})],
        vec![json!({"until": SYNTHETIC_BASE + 60, "limit": 50})],
        vec![json!({"kinds": [1], "limit": 1}), json!({"limit": 1})],
    ]
    .into_iter()
    .enumerate()
    {
        let sub = format!("o{i}");
        let mut msg = vec![json!("REQ"), json!(sub)];
        msg.extend(filters);
        send(&mut ws, &Value::Array(msg));
        let closed = json(&mut ws);
        assert_eq!((&closed[0], &closed[1]), (&json!("CLOSED"), &json!(sub)));
        assert!(closed[2].as_str().unwrap().starts_with("blocked:"));
    }
    nothing_more(&mut ws);
    let author = crate::wire::hex(&fixtures::synthetic(1)[0].pubkey.0);
    for (i, filter) in [
        json!({"kinds": [0, 1, 3, 10002], "limit": 1}),
        json!({"authors": [author], "limit": 1}),
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(req(&mut ws, &format!("n{i}"), filter).len(), 1, "{filter}");
    }
}

/// The corpus of the `RefuseOld` tests and its `before`: half of the events are older.
fn refuse_old_corpus() -> (Vec<Event>, u64) {
    (fixtures::synthetic(60), SYNTHETIC_BASE + 30)
}

/// Property: `RefuseOld` answers a `REQ` with an `until` below `before` with one `CLOSED restricted:` and no
/// `EVENT` or `EOSE`; the subscription is not open after it, also when its id was open before, so a live event it
/// would match does not reach it; the request is counted. Source of truth: a live subscription beside it that gets the
/// event.
#[test]
fn refuse_old_closes_restricted() {
    let rt = running();
    let (corpus, before) = refuse_old_corpus();
    let handle = spawn(&rt, corpus, vec![Hostile::RefuseOld { before }]);
    let mut ws = connect(&handle, 0);
    send(&mut ws, &json!(["REQ", "live", {"limit": 0}]));
    assert!(until_eose(&mut ws, "live").is_empty());
    // "again" is open before its id is refused: the refusal ends it.
    send(&mut ws, &json!(["REQ", "again", {"limit": 0}]));
    assert!(until_eose(&mut ws, "again").is_empty());
    refused_old(&mut ws, "o", &[json!({"until": before - 1})]);
    refused_old(&mut ws, "again", &[json!({"until": before - 1})]);
    // Old enough for both refused filters: it reaches only the live subscription.
    let old = fixtures::signed(
        &fixtures::keys()[1],
        before - 10,
        Kind(1),
        Vec::new(),
        "late old event".to_owned(),
    );
    handle.publish(0, old.clone());
    let got = verdict(raw_event(&text(&mut ws), "live"), &[]).unwrap();
    assert_eq!(got.event(), &old);
    nothing_more(&mut ws);
    let counters = handle.counters(0);
    let subs: Vec<&str> = counters.reqs.iter().map(|r| r.sub.as_str()).collect();
    assert_eq!(subs, ["live", "again", "o", "again"]);
    assert_eq!(counters.reqs[2].filters[0].until, Some(before - 1));
    assert_eq!(counters.requests.len(), 4);
}

/// Property: a `REQ` with `until` = `before`, one with no `until`, and one by `ids` of events older than `before`
/// get from `RefuseOld` the frames that a normal relay with the same corpus sends; `COUNT` and `NEG-OPEN` below
/// `before` are answered as there. Source of truth: the normal relay beside it.
#[test]
fn refuse_old_serves_the_rest() {
    let rt = running();
    let (corpus, before) = refuse_old_corpus();
    let older: Vec<&EventId> = corpus
        .iter()
        .filter(|e| e.created_at < before)
        .map(|e| &e.id)
        .collect();
    assert!(older.len() > 10);
    let handle = spawn_beside(&rt, corpus.clone(), 1, vec![Hostile::RefuseOld { before }]);
    let (mut normal, mut refusing) = (connect(&handle, 0), connect(&handle, 1));
    for filter in [
        json!({"until": before}),
        json!({"until": before, "limit": 5}),
        json!({}),
        ids_filter(older.iter().copied()),
    ] {
        let want = answer(&mut normal, "s", std::slice::from_ref(&filter));
        assert!(!want.is_empty(), "{filter}");
        assert_eq!(
            answer(&mut refusing, "s", std::slice::from_ref(&filter)),
            want,
            "{filter}"
        );
    }
    let below = json!({"until": before - 1});
    for ws in [&mut normal, &mut refusing] {
        send(ws, &json!(["COUNT", "c", below]));
        assert_eq!(json(ws), json!(["COUNT", "c", {"count": older.len()}]));
    }
    let want = set_of(&mut normal, "n", &below);
    assert_eq!(want.len(), older.len());
    assert_eq!(set_of(&mut refusing, "n", &below), want);
}

/// Property: one filter with an `until` below `before` refuses its whole `REQ`; `until` 0 is refused, `until` with
/// `ids` is served, a `since` above its `until` is refused below `before` and served (empty) at it; the connection
/// serves the next request after each refusal. Source of truth: the normal relay beside it.
#[test]
fn refuse_old_any_filter() {
    let rt = running();
    let (corpus, before) = refuse_old_corpus();
    let old = corpus.iter().find(|e| e.created_at < before - 1).unwrap();
    let handle = spawn_beside(&rt, corpus.clone(), 1, vec![Hostile::RefuseOld { before }]);
    let (mut normal, mut ws) = (connect(&handle, 0), connect(&handle, 1));
    let next = |ws: &mut Ws, normal: &mut Ws| {
        let f = [json!({"limit": 3})];
        assert_eq!(answer(ws, "next", &f), answer(normal, "next", &f));
    };
    for filters in [
        vec![json!({"until": before}), json!({"until": before - 1})],
        vec![json!({"until": before - 1, "kinds": [1]}), json!({})],
        vec![json!({"until": 0})],
        vec![json!({"since": before + 5, "until": before - 1})],
    ] {
        refused_old(&mut ws, "r", &filters);
        next(&mut ws, &mut normal);
    }
    for filters in [
        vec![json!({"until": before - 1, "ids": [wire::hex(&old.id.0)]})],
        vec![json!({"until": 0, "ids": [wire::hex(&old.id.0)]})],
        vec![json!({"since": before + 5, "until": before})],
    ] {
        let want = answer(&mut normal, "s", &filters);
        assert_eq!(answer(&mut ws, "s", &filters), want, "{filters:?}");
        next(&mut ws, &mut normal);
    }
    let served = answer(
        &mut ws,
        "i",
        &[json!({"until": before - 1, "ids": [wire::hex(&old.id.0)]})],
    );
    assert_eq!(served.len(), 1);
    assert_eq!(handle.counters(1).reqs.len(), 4 + 3 + 7 + 1);
}

/// The corpus in the order NIP-01 gives a `REQ` answer, computed here: `created_at` descending, then id ascending.
fn newest_order(corpus: &[Event]) -> Vec<Event> {
    let mut sorted = corpus.to_vec();
    sorted.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
    sorted
}

/// Property: `PageCap { events: 500 }` gives a broad `REQ` the newest 500 events then `EOSE`, with no `limit` and
/// with `limit` 5,000, and the newest 100 for `limit` 100. Source of truth: the corpus sorted here.
#[test]
fn page_cap_cuts_broad_answers() {
    let rt = running();
    let corpus = fixtures::synthetic(2_000);
    let sorted = newest_order(&corpus);
    let handle = spawn(&rt, corpus, vec![Hostile::PageCap { events: 500 }]);
    let mut ws = connect(&handle, 0);
    assert_eq!(req(&mut ws, "a", &json!({})), sorted[..500]);
    assert_eq!(req(&mut ws, "b", &json!({"limit": 5_000})), sorted[..500]);
    assert_eq!(req(&mut ws, "c", &json!({"limit": 100})), sorted[..100]);
    let kind1: Vec<Event> = sorted
        .iter()
        .filter(|e| e.kind == Kind(1))
        .cloned()
        .collect();
    assert!(kind1.len() > 500);
    assert_eq!(req(&mut ws, "k", &json!({"kinds": [1]})), kind1[..500]);
}

/// Property: `CloseAfter { bodies: 3 }` gives a connection three events by `ids`, over its requests, then closes in
/// place of the fourth; a filter without `ids` counts none, and the next connection gets three again. With `bodies` 0
/// the first one closes it, and a request for an id that the relay does not hold gets its `EOSE`. Source of truth: the
/// corpus.
#[test]
fn close_after_some_bodies() {
    let rt = running();
    let sorted = newest_order(&fixtures::synthetic(5));
    let modes = [3, 0].map(|bodies| Hostile::CloseAfter { bodies });
    let handle = spawn(&rt, sorted.clone(), modes.to_vec());
    for _ in 0..2 {
        let mut ws = connect(&handle, 0);
        assert_eq!(req(&mut ws, "all", &json!({})), sorted);
        let first = ids_filter(sorted[..2].iter().map(|e| &e.id));
        assert_eq!(req(&mut ws, "a", &first), sorted[..2]);
        let all = ids_filter(sorted.iter().map(|e| &e.id));
        send(&mut ws, &json!(["REQ", "b", all]));
        let third = text(&mut ws);
        assert_eq!(
            verdict(raw_event(&third, "b"), &[]).unwrap().event(),
            &sorted[0]
        );
        closes(&mut ws);
    }
    let mut ws = connect(&handle, 1);
    let absent = ids_filter([&EventId([7; 32])]);
    assert!(req(&mut ws, "x", &absent).is_empty());
    send(&mut ws, &json!(["REQ", "y", ids_filter([&sorted[0].id])]));
    closes(&mut ws);
}

/// Property: on the same relay a filter with 600 `ids` gets all 600, `COUNT` gives 2,000, and the NIP-77 set has
/// all 2,000 ids. Source of truth: the corpus.
#[test]
fn page_cap_leaves_ids_count_and_set() {
    let rt = running();
    let corpus = fixtures::synthetic(2_000);
    let handle = spawn(&rt, corpus.clone(), vec![Hostile::PageCap { events: 500 }]);
    let mut ws = connect(&handle, 0);
    let wanted: Vec<&EventId> = corpus.iter().step_by(3).take(600).map(|e| &e.id).collect();
    assert_eq!(wanted.len(), 600);
    let got = req(&mut ws, "i", &ids_filter(wanted.iter().copied()));
    assert_eq!(got.len(), 600);
    assert_eq!(ids_of(&got), wanted.into_iter().copied().collect());
    send(&mut ws, &json!(["COUNT", "c", {}]));
    assert_eq!(json(&mut ws), json!(["COUNT", "c", {"count": 2_000}]));
    assert_eq!(set_of(&mut ws, "n", &json!({})), ids_of(&corpus));
}

/// Property: `events` 0 gives a broad filter an immediate `EOSE` and still lets every live event through; two
/// overlapping broad filters of one `REQ` are each cut at N and the answer has each event once; two subscriptions
/// of one connection are each cut on their own. Source of truth: the corpus sorted here.
#[test]
fn page_cap_hostile_edges() {
    let rt = running();
    let corpus = fixtures::synthetic(1_000);
    let sorted = newest_order(&corpus);
    let modes = vec![
        Hostile::PageCap { events: 0 },
        Hostile::PageCap { events: 100 },
    ];
    let handle = spawn(&rt, corpus, modes);

    let mut ws = connect(&handle, 0);
    send(&mut ws, &json!(["REQ", "live", {}]));
    assert!(until_eose(&mut ws, "live").is_empty());
    for e in fixtures::synthetic_at(3, SYNTHETIC_BASE + 10_000) {
        handle.publish(0, e.clone());
        let got = verdict(raw_event(&text(&mut ws), "live"), &[]).unwrap();
        assert_eq!(got.event(), &e);
    }

    let mut ws = connect(&handle, 1);
    let kind1: Vec<&Event> = sorted.iter().filter(|e| e.kind == Kind(1)).collect();
    let tagged: Vec<&Event> = sorted.iter().filter(|e| !e.tags.is_empty()).collect();
    let mut want: BTreeSet<EventId> = kind1[..100].iter().map(|e| e.id).collect();
    want.extend(tagged[..100].iter().map(|e| e.id));
    assert!(want.len() < 200, "the two filters overlap");
    send(
        &mut ws,
        &json!(["REQ", "two", {"kinds": [1]}, {"#t": ["replay"]}]),
    );
    let got: Vec<EventId> = until_eose(&mut ws, "two")
        .iter()
        .map(|m| verdict(raw_event(m, "two"), &[]).unwrap().event().id)
        .collect();
    assert_eq!(got.len(), want.len());
    assert_eq!(got.into_iter().collect::<BTreeSet<_>>(), want);

    send(&mut ws, &json!(["REQ", "a", {}]));
    send(&mut ws, &json!(["REQ", "b", {"kinds": [1]}]));
    let a: Vec<Event> = until_eose(&mut ws, "a")
        .iter()
        .map(|m| verdict(raw_event(m, "a"), &[]).unwrap().event().clone())
        .collect();
    let b: Vec<Event> = until_eose(&mut ws, "b")
        .iter()
        .map(|m| verdict(raw_event(m, "b"), &[]).unwrap().event().clone())
        .collect();
    assert_eq!(a, sorted[..100]);
    let kind1: Vec<Event> = kind1[..100].iter().map(|e| (*e).clone()).collect();
    assert_eq!(b, kind1);
}

/// Property: `RateLimitedIds` refuses each `REQ` whose filters all have `ids` with `CLOSED rate-limited:` and the
/// wait as a fourth element, or with 3 elements without one, and keeps the refused `REQ` in its log; a `REQ`
/// without `ids` or with one broad filter beside an `ids` one, `COUNT` and `NEG-OPEN` get on the same connection
/// the answers of a normal relay. Source of truth: the normal relay beside it.
#[test]
fn refuse_ids_only() {
    let rt = running();
    let corpus = fixtures::synthetic(40);
    let modes = vec![
        Hostile::Refuse(Refusal::RateLimitedIds {
            retry_ms: Some(3_600_000),
        }),
        Hostile::Refuse(Refusal::RateLimitedIds { retry_ms: None }),
    ];
    let handle = spawn_beside(&rt, corpus.clone(), 1, modes);
    let mut normal = connect(&handle, 0);
    let by_ids = ids_filter([&corpus[3].id, &corpus[7].id]);
    for (relay, wait) in [(1, Some("3600000")), (2, None)] {
        let mut ws = connect(&handle, relay);
        for (sub, filters) in [
            ("i", vec![by_ids.clone()]),
            ("i", vec![by_ids.clone()]),
            ("e", vec![json!({"ids": []})]),
            (
                "two",
                vec![by_ids.clone(), json!({"ids": [], "kinds": [1]})],
            ),
        ] {
            let mut msg = vec![json!("REQ"), json!(sub)];
            msg.extend(filters);
            send(&mut ws, &Value::Array(msg));
            let closed = json(&mut ws);
            let mut want = vec![json!("CLOSED"), json!(sub)];
            want.push(closed[2].clone());
            want.extend(wait.map(|w| json!(w)));
            assert_eq!(closed, Value::Array(want), "relay {relay}");
            assert!(closed[2].as_str().unwrap().starts_with("rate-limited:"));
            nothing_more(&mut ws);
        }
        for filters in [
            vec![json!({"limit": 5})],
            vec![by_ids.clone(), json!({"kinds": [7]})],
        ] {
            let want = answer(&mut normal, "s", &filters);
            assert!(!want.is_empty());
            assert_eq!(answer(&mut ws, "s", &filters), want, "relay {relay}");
        }
        send(&mut ws, &json!(["COUNT", "c", {}]));
        assert_eq!(json(&mut ws), json!(["COUNT", "c", {"count": 40}]));
        assert_eq!(set_of(&mut ws, "n", &json!({})), ids_of(&corpus));
        let counters = handle.counters(relay);
        let subs: Vec<&str> = counters.reqs.iter().map(|r| r.sub.as_str()).collect();
        assert_eq!(subs, ["i", "i", "e", "two", "s", "s"]);
        assert_eq!(counters.requests.len(), 8);
    }
}

/// Whether `HideFromSet` and `AuthIds { hide: true }` leave the event out, by the rule of their doc: an id whose
/// first byte is even.
fn even_first_byte(e: &Event) -> bool {
    e.id.0[0].is_multiple_of(2)
}

/// Sends a `REQ` and checks that its one answer is the `CLOSED auth-required:` of `AuthIds`, with 3 elements.
fn refused_auth(ws: &mut Ws, sub: &str, filters: &[Value]) {
    let mut msg = vec![json!("REQ"), json!(sub)];
    msg.extend(filters.iter().cloned());
    send(ws, &Value::Array(msg));
    let closed = json(ws);
    assert_eq!(closed.as_array().unwrap().len(), 3, "{closed}");
    assert_eq!((&closed[0], &closed[1]), (&json!("CLOSED"), &json!(sub)));
    assert!(closed[2].as_str().unwrap().starts_with("auth-required:"));
    nothing_more(ws);
}

/// Normal relay 0, then `AuthIds` without and with `hide` as NIP-77 relays, then `AuthIds { hide: true }` as a paged
/// relay.
fn spawn_auth_ids(rt: &Runtime, corpus: Vec<Event>) -> Handle {
    rt.block_on(Server::spawn(Config {
        corpus,
        relays: 1,
        rate: Rate::off(),
        hostile: vec![
            Hostile::AuthIds { hide: false },
            Hostile::AuthIds { hide: true },
            Hostile::AuthIds { hide: true },
        ],
        classes: vec![
            crate::Class::Nip77(crate::Nip77::default()),
            crate::Class::Nip77(crate::Nip77::default()),
            crate::Class::Nip77(crate::Nip77::default()),
            crate::Class::Paged,
        ],
        served_log: None,
    }))
    .unwrap()
}

/// Property: `AuthIds` sends no `AUTH` challenge and answers each `REQ` whose filters all have `ids` (hidden ids,
/// `ids: []`, two such filters) with one `CLOSED auth-required:` and no `EVENT` or `EOSE`, on a NIP-77 and a paged
/// relay; the subscription is not open after it, also when its id was open before, so a live event that its
/// broad filter matched reaches only the other open subscription; each refused `REQ` is counted. Source of truth: a
/// live subscription beside it that gets the event.
#[test]
fn auth_ids_refuses_by_id() {
    let rt = running();
    let corpus = fixtures::synthetic(40);
    let hidden = corpus.iter().find(|e| even_first_byte(e)).unwrap();
    let shown = corpus.iter().find(|e| !even_first_byte(e)).unwrap();
    let handle = spawn_auth_ids(&rt, corpus.clone());
    // Shown by every relay: its id starts with an odd byte.
    let live = (0..)
        .map(|n| {
            let content = format!("late event {n}");
            fixtures::signed(
                &fixtures::keys()[2],
                SYNTHETIC_BASE + 50,
                Kind(1),
                Vec::new(),
                content,
            )
        })
        .find(|e| !even_first_byte(e))
        .unwrap();
    for relay in 1..=3 {
        let mut ws = connect(&handle, relay);
        // No challenge: the first message is the pong.
        nothing_more(&mut ws);
        send(&mut ws, &json!(["REQ", "live", {"limit": 0}]));
        assert!(until_eose(&mut ws, "live").is_empty());
        send(&mut ws, &json!(["REQ", "again", {"limit": 0}]));
        assert!(until_eose(&mut ws, "again").is_empty());
        for (sub, filters) in [
            ("i", vec![ids_filter([&hidden.id])]),
            ("i", vec![ids_filter([&shown.id])]),
            ("e", vec![json!({"ids": []})]),
            (
                "two",
                vec![ids_filter([&shown.id]), json!({"ids": [], "kinds": [1]})],
            ),
            ("again", vec![ids_filter([&hidden.id, &shown.id])]),
        ] {
            refused_auth(&mut ws, sub, &filters);
        }
        handle.publish(relay, live.clone());
        let got = verdict(raw_event(&text(&mut ws), "live"), &[]).unwrap();
        assert_eq!(got.event(), &live, "relay {relay}");
        nothing_more(&mut ws);
        let counters = handle.counters(relay);
        let subs: Vec<&str> = counters.reqs.iter().map(|r| r.sub.as_str()).collect();
        assert_eq!(subs, ["live", "again", "i", "i", "e", "two", "again"]);
        assert_eq!(counters.eoses, 2, "relay {relay}");
    }
}

/// Property: every other request gets from `AuthIds` the answer of its class: without `hide`, a broad `REQ`, a `REQ`
/// with a broad filter beside an `ids` one, `COUNT` and the NIP-77 set equal those of a normal relay; with `hide`,
/// the broad `REQ`, `COUNT` and the set hold exactly the events whose id starts with an odd byte, and the `REQ` with
/// an `ids` filter beside a broad one still gets the hidden events it names, so a client that holds the corpus has
/// have ids; the paged relay answers `COUNT` with `CLOSED` and `NEG-OPEN` with `NEG-ERR`. Source of truth: the
/// normal relay beside it, and the first byte of each id read here.
#[test]
fn auth_ids_serves_the_rest() {
    let rt = running();
    let corpus = fixtures::synthetic(60);
    let all = ids_of(&corpus);
    let shown: BTreeSet<EventId> = corpus
        .iter()
        .filter(|e| !even_first_byte(e))
        .map(|e| e.id)
        .collect();
    let hidden: BTreeSet<EventId> = all.difference(&shown).copied().collect();
    assert!(!shown.is_empty() && !hidden.is_empty());
    let handle = spawn_auth_ids(&rt, corpus.clone());
    let mut normal = connect(&handle, 0);
    let mixed = [ids_filter(&hidden), json!({"kinds": [7]})];

    let mut open = connect(&handle, 1);
    for filters in [vec![json!({})], vec![json!({"limit": 5})], mixed.to_vec()] {
        let want = answer(&mut normal, "s", &filters);
        assert!(!want.is_empty());
        assert_eq!(answer(&mut open, "s", &filters), want, "{filters:?}");
    }
    for ws in [&mut normal, &mut open] {
        send(ws, &json!(["COUNT", "c", {}]));
        assert_eq!(json(ws), json!(["COUNT", "c", {"count": 60}]));
    }
    assert_eq!(set_of(&mut open, "n", &json!({})), all);

    for relay in [2, 3] {
        let mut ws = connect(&handle, relay);
        assert_eq!(
            ids_of(&req(&mut ws, "b", &json!({}))),
            shown,
            "relay {relay}"
        );
        let kind7: BTreeSet<EventId> = corpus
            .iter()
            .filter(|e| e.kind == Kind(7) && !even_first_byte(e))
            .map(|e| e.id)
            .collect();
        let got: BTreeSet<EventId> = answer(&mut ws, "x", &mixed)
            .iter()
            .map(|m| verdict(raw_event(m, "x"), &[]).unwrap().event().id)
            .collect();
        assert_eq!(
            got,
            hidden.union(&kind7).copied().collect(),
            "relay {relay}"
        );
        send(&mut ws, &json!(["COUNT", "c", {}]));
        let count = json(&mut ws);
        if relay == 2 {
            assert_eq!(count, json!(["COUNT", "c", {"count": shown.len()}]));
            assert_eq!(set_of(&mut ws, "n", &json!({})), shown);
        } else {
            assert_eq!(count[0], "CLOSED");
            send(&mut ws, &json!(["NEG-OPEN", "n", {}, "61"]));
            assert_eq!(json(&mut ws)[0], "NEG-ERR");
        }
        nothing_more(&mut ws);
    }
}
