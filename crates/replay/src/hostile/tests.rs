//! Each hostile mode against an independent client: the synchronous WebSocket of tungstenite (from
//! tokio-tungstenite) over a std socket, which shares no frame code with replay. Real sockets on 127.0.0.1. The
//! client's verdict on each event is `core`'s: `parse` and `verify::admit`.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::net::TcpStream;

use bigbrotr_core::verify::{Reject, admit};
use bigbrotr_core::{EventId, KindPolicy, Level, Method, Received, RelayId, SessionId};
use serde_json::{Value, json};
use tokio::runtime::Runtime;
use tokio_tungstenite::tungstenite::handshake::client::ClientHandshake;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{self, Message};

use super::*;
use crate::{Config, Handle, Rate, Server};

type Ws = tungstenite::WebSocket<TcpStream>;

/// Client steps that run while the paused clock stands still; they may hand on a socket.
type Blocking = Box<dyn FnOnce(&Handle) -> Option<Ws> + Send>;

/// A read that waits longer than this fails the test instead of hanging the gate. It bounds a hang only; no
/// assertion reads the wall clock.
const READ_LIMIT: Duration = Duration::from_secs(60);

fn spawn(rt: &Runtime, corpus: Vec<Event>, hostile: Vec<Hostile>) -> Handle {
    rt.block_on(Server::spawn(Config {
        corpus,
        relays: 0,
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

fn dial(handle: &Handle, relay: usize) -> TcpStream {
    let tcp = TcpStream::connect(handle.addr(relay)).unwrap();
    tcp.set_read_timeout(Some(READ_LIMIT)).unwrap();
    tcp
}

/// A client with no message or frame limit: `Huge` sends one 64 MiB frame.
fn try_connect(
    handle: &Handle,
    relay: usize,
) -> Result<Ws, Box<tungstenite::HandshakeError<ClientHandshake<TcpStream>>>> {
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

fn send(ws: &mut Ws, msg: &Value) {
    ws.send(Message::text(msg.to_string())).unwrap();
}

/// The next text message, as sent.
fn text(ws: &mut Ws) -> String {
    loop {
        match ws.read().unwrap() {
            Message::Text(t) => return t.as_str().to_owned(),
            Message::Pong(_) => panic!("a pong before the next text message"),
            _ => {}
        }
    }
}

fn json(ws: &mut Ws) -> Value {
    serde_json::from_str(&text(ws)).unwrap()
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
    let r = Received {
        relay: RelayId(0),
        session: SessionId(0),
        method: Method::Req,
        raw: raw.as_bytes().to_vec().into(),
        recv_ms: 0,
    };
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
        challenge: false,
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
    let upgrade = |status, retry_after_s, challenge| {
        Hostile::Refuse(Refusal::Upgrade {
            status,
            retry_after_s,
            challenge,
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
        Hostile::Refuse(Refusal::Notice),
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
}
