//! The replay server against an independent client: the synchronous WebSocket of tungstenite over a std socket,
//! which shares no frame code with replay. Real sockets on 127.0.0.1, no mock.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::net::TcpStream;
use std::process::Command;
use std::time::Duration;

use bigbrotr_core::{Event, EventId};
use bigbrotr_replay::{Class, Config, Handle, Nip77, Rate, ServedLog, Server, fixtures};
use negentropy::{Id, Negentropy, NegentropyStorageVector};
use proptest::prelude::*;
use proptest::test_runner::TestRunner;
use proptest::{collection, option, sample};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::{self, Message};

type Ws = tungstenite::WebSocket<TcpStream>;

/// A read that waits longer than this fails the test instead of hanging the gate. It bounds a hang only; no
/// assertion reads the wall clock.
const READ_LIMIT: Duration = Duration::from_secs(60);

fn dial(addr: std::net::SocketAddr) -> TcpStream {
    let tcp = TcpStream::connect(addr).unwrap();
    tcp.set_nodelay(true).unwrap();
    tcp.set_read_timeout(Some(READ_LIMIT)).unwrap();
    tcp
}

fn config(corpus: Vec<Event>, relays: usize, rate: Rate) -> Config {
    Config {
        corpus,
        relays,
        rate,
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    }
}

fn connect(handle: &Handle, relay: usize) -> Ws {
    tungstenite::client(handle.url(relay), dial(handle.addr(relay)))
        .unwrap()
        .0
}

fn send(ws: &mut Ws, msg: &Value) {
    ws.send(Message::text(msg.to_string())).unwrap();
}

/// The next relay message, as JSON.
fn recv(ws: &mut Ws) -> Value {
    loop {
        if let Message::Text(text) = ws.read().unwrap() {
            return serde_json::from_str(text.as_str()).unwrap();
        }
    }
}

/// An `EVENT` message: its subscription and the event, read back by the strict parser of core.
fn event_of(msg: &Value) -> Option<(String, Event)> {
    if msg[0] != "EVENT" {
        return None;
    }
    let event = bigbrotr_core::parse(msg[2].to_string().as_bytes())
        .unwrap()
        .event;
    Some((msg[1].as_str().unwrap().to_owned(), event))
}

/// Sends a `REQ` and returns the ids of the events before its `EOSE`.
fn req(ws: &mut Ws, sub: &str, filters: &[Value]) -> Vec<EventId> {
    let mut msg = vec![json!("REQ"), json!(sub)];
    msg.extend_from_slice(filters);
    send(ws, &Value::Array(msg));
    let mut ids = Vec::new();
    loop {
        let msg = recv(ws);
        if msg == json!(["EOSE", sub]) {
            return ids;
        }
        let (got, event) = event_of(&msg).unwrap_or_else(|| panic!("not EVENT or EOSE: {msg}"));
        assert_eq!(got, sub);
        ids.push(event.id);
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Runtime::new().unwrap()
}

/// Up to `max - 1` values, each one of `pool` or, one time in `pool.len() + 1`, a value no event has.
fn list(pool: &[[u8; 32]], max: usize) -> impl Strategy<Value = Vec<[u8; 32]>> + use<> {
    let mut values = pool.to_vec();
    values.push([0xee; 32]);
    collection::vec(sample::select(values), 0..max)
}

/// The same filter with its values, for the reference and for the wire.
#[derive(Clone, Debug)]
struct RefFilter {
    ids: Option<Vec<[u8; 32]>>,
    authors: Option<Vec<[u8; 32]>>,
    kinds: Option<Vec<u16>>,
    since: Option<u64>,
    until: Option<u64>,
    limit: Option<usize>,
}

impl RefFilter {
    /// Every field present half of the time; the lists may be empty; the times reach past both ends of the
    /// corpus. A field shrinks to absent, a list to fewer values.
    fn strategy(
        ids: &[[u8; 32]],
        authors: &[[u8; 32]],
        seconds: u64,
    ) -> impl Strategy<Value = Self> + use<> {
        const KINDS: [u16; 5] = [0, 1, 6, 7, 1111];
        let second = fixtures::SYNTHETIC_BASE - 5..fixtures::SYNTHETIC_BASE + seconds + 5;
        (
            option::of(list(ids, 6)),
            option::of(list(authors, 4)),
            option::of(collection::vec(sample::select(KINDS.to_vec()), 0..3)),
            option::of(second.clone()),
            option::of(second),
            option::of(0..40usize),
        )
            .prop_map(|(ids, authors, kinds, since, until, limit)| RefFilter {
                ids,
                authors,
                kinds,
                since,
                until,
                limit,
            })
    }

    /// A filter refuses an event when one of its present fields rejects it.
    fn matches(&self, e: &Event) -> bool {
        let refused = self.ids.as_ref().is_some_and(|l| !l.contains(&e.id.0))
            || self
                .authors
                .as_ref()
                .is_some_and(|l| !l.contains(&e.pubkey.0))
            || self.kinds.as_ref().is_some_and(|l| !l.contains(&e.kind.0))
            || self.since.is_some_and(|t| e.created_at < t)
            || self.until.is_some_and(|t| e.created_at > t);
        !refused
    }

    fn to_json(&self) -> Value {
        let mut f = serde_json::Map::new();
        let hexes = |l: &Vec<[u8; 32]>| json!(l.iter().map(|b| hex(b)).collect::<Vec<_>>());
        if let Some(ids) = &self.ids {
            f.insert("ids".into(), hexes(ids));
        }
        if let Some(authors) = &self.authors {
            f.insert("authors".into(), hexes(authors));
        }
        if let Some(kinds) = &self.kinds {
            f.insert("kinds".into(), json!(kinds));
        }
        if let Some(t) = self.since {
            f.insert("since".into(), json!(t));
        }
        if let Some(t) = self.until {
            f.insert("until".into(), json!(t));
        }
        if let Some(n) = self.limit {
            f.insert("limit".into(), json!(n));
        }
        Value::Object(f)
    }
}

/// NIP-01 over a list: per filter the newest matching events (lowest id first in one second) up to its limit;
/// the answer is the union, newest first, each event once.
fn reference(corpus: &[Event], filters: &[RefFilter]) -> Vec<EventId> {
    let mut sorted: Vec<&Event> = corpus.iter().collect();
    sorted.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.0.cmp(&b.id.0)));
    let mut chosen = HashSet::new();
    for f in filters {
        let matching = sorted.iter().filter(|e| f.matches(e));
        chosen.extend(matching.take(f.limit.unwrap_or(usize::MAX)).map(|e| e.id));
    }
    sorted
        .iter()
        .map(|e| e.id)
        .filter(|id| chosen.contains(id))
        .collect()
}

/// Property: for 1,000 generated REQs of one to three filters over ids, authors, kinds, since, until and limit,
/// the answer before EOSE holds each matching event once, in NIP-01 order. Source of truth: `reference`, a filter
/// written here over the same Vec<Event>.
#[test]
fn req_returns_each_matching_event_once() {
    const N: usize = 300;
    let corpus = fixtures::synthetic(N);
    let seconds: HashSet<u64> = corpus.iter().map(|e| e.created_at).collect();
    assert!(
        seconds.len() < N,
        "the corpus needs events in one second to test the order of ties"
    );
    let ids: Vec<[u8; 32]> = corpus.iter().map(|e| e.id.0).collect();
    let mut authors: Vec<[u8; 32]> = corpus.iter().map(|e| e.pubkey.0).collect();
    authors.sort_unstable();
    authors.dedup();

    let rt = runtime();
    let handle = rt
        .block_on(Server::spawn(config(corpus.clone(), 1, Rate::off())))
        .unwrap();
    // One server and one socket for every case, so the closure of the runner borrows them through cells.
    let ws = RefCell::new(connect(&handle, 0));
    let sizes = RefCell::new(HashSet::new());
    let cases = Cell::new(0usize);
    let filters = collection::vec(
        RefFilter::strategy(&ids, &authors, u64::try_from(N).unwrap()),
        1..=3,
    );
    // A runner, not the proptest! macro: the body of the macro runs once per case, and one server and one
    // socket serve every case. source_file keeps the saved failures of code.md#unit.
    let mut runner = TestRunner::new(ProptestConfig {
        cases: 1000,
        source_file: Some(file!()),
        ..ProptestConfig::default()
    });
    let result = runner.run(&filters, |filters| {
        let case = cases.get();
        cases.set(case + 1);
        let json: Vec<Value> = filters.iter().map(RefFilter::to_json).collect();
        let sub = format!("s{case}");
        let mut ws = ws.borrow_mut();
        let got = req(&mut ws, &sub, &json);
        send(&mut ws, &json!(["CLOSE", sub]));
        prop_assert_eq!(&got, &reference(&corpus, &filters), "REQ {:?}", json);
        sizes.borrow_mut().insert(got.len());
        Ok(())
    });
    if let Err(e) = result {
        panic!("{e}");
    }
    // The cases reach empty, small and large answers, so the order and the limits are tested.
    let sizes = sizes.into_inner();
    assert!(
        sizes.contains(&0) && sizes.iter().any(|&n| n > 50),
        "{sizes:?}"
    );
    // One socket keeps the order: once this answer is in, the server has read the last CLOSE. The runner
    // also replays saved failures, so the count of cases is read, not assumed.
    let mut ws = ws.into_inner();
    assert!(req(&mut ws, "last", &[json!({"limit": 0})]).is_empty());
    let counters = handle.counters(0);
    let cases = cases.get();
    assert!(cases >= 1000, "{cases}");
    let closes = u64::try_from(cases).unwrap();
    assert_eq!(
        (counters.reqs.len(), counters.eoses, counters.closes),
        (cases + 1, closes + 1, closes)
    );
}

/// Reads `EVENT` messages as (subscription, id) until `last` arrives; the order is the order on the socket.
fn events_until(ws: &mut Ws, last: (&str, EventId)) -> Vec<(String, EventId)> {
    let mut got = Vec::new();
    loop {
        let msg = recv(ws);
        let (sub, event) = event_of(&msg).unwrap_or_else(|| panic!("not EVENT: {msg}"));
        let done = sub == last.0 && event.id == last.1;
        got.push((sub, event.id));
        if done {
            return got;
        }
    }
}

/// Property: an event published after EOSE goes to each open subscription of that relay with a filter that matches
/// it, and to no other subscription, of that relay or of another. Source of truth: the filters, chosen here so that
/// each subscription matches exactly one of the two published events E and F; "b" has two filters and only its
/// first matches E. Each socket keeps the order of
/// the pushes, so the message F proves that E was not sent before it.
#[test]
fn live_push_reaches_open_subscriptions() {
    let all = fixtures::synthetic(60);
    let (corpus, extra) = all.split_at(20);
    let e = extra[0].clone();
    let f = extra
        .iter()
        .find(|f| f.kind != e.kind && f.pubkey != e.pubkey)
        .unwrap()
        .clone();
    let rt = runtime();
    let handle = rt
        .block_on(Server::spawn(config(corpus.to_vec(), 2, Rate::off())))
        .unwrap();
    let kinds = |x: &Event| json!({"kinds": [x.kind.0], "limit": 0});

    let mut one = connect(&handle, 0);
    assert!(req(&mut one, "a", &[kinds(&e)]).is_empty());
    assert!(req(&mut one, "c", &[json!({"ids": [hex(&f.id.0)], "limit": 0})]).is_empty());
    let mut two = connect(&handle, 0);
    assert!(
        req(
            &mut two,
            "b",
            &[
                json!({"authors": [hex(&e.pubkey.0)], "limit": 0}),
                json!({"ids": [hex(&[0xee; 32])], "limit": 0}),
            ]
        )
        .is_empty()
    );
    assert!(req(&mut two, "d", &[kinds(&f)]).is_empty());
    let mut other = connect(&handle, 1);
    assert!(req(&mut other, "x", &[kinds(&e)]).is_empty());
    assert!(req(&mut other, "y", &[kinds(&f)]).is_empty());

    handle.publish(0, e.clone());
    handle.publish(0, f.clone());
    handle.publish(1, f.clone());

    let pair = |sub: &str, x: &Event| (sub.to_owned(), x.id);
    assert_eq!(
        events_until(&mut one, ("c", f.id)),
        [pair("a", &e), pair("c", &f)]
    );
    assert_eq!(
        events_until(&mut two, ("d", f.id)),
        [pair("b", &e), pair("d", &f)]
    );
    assert_eq!(events_until(&mut other, ("y", f.id)), [pair("y", &f)]);

    let pushed: Vec<_> = handle.pushed().iter().map(|p| (p.relay, p.id)).collect();
    assert_eq!(pushed, [(0, e.id), (0, f.id), (1, f.id)]);
    // A published event is stored: a later REQ on its relay finds it, on the other relay not.
    let by_id = [json!({"ids": [hex(&e.id.0)]})];
    assert_eq!(req(&mut one, "again", &by_id), [e.id]);
    assert!(req(&mut other, "again", &by_id).is_empty());
    assert_eq!(handle.counters(0).reqs.len(), 5);
}

/// Property: `Rate::live(10.0)` pushes 600 events in the first 60 seconds of a paused tokio clock, one each
/// 100 ms, in corpus order, and a subscription opened before the first tick receives each of them. Source of
/// truth: the period 1 / 10 s and the corpus order. No wait on the wall clock: the paused clock moves only when
/// the runtime is idle, and the test waits on the 600th event.
#[test]
fn live_rate_is_kept() {
    let corpus = fixtures::synthetic(1000);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    rt.block_on(async {
        let handle = Server::spawn(config(corpus.clone(), 1, Rate::live(10.0)))
            .await
            .unwrap();
        let (addr, url) = (handle.addr(0), handle.url(0));
        // The paused clock does not move while a blocking task runs, so the subscription is open before the first
        // tick.
        let mut ws = tokio::task::spawn_blocking(move || {
            let mut ws = tungstenite::client(url, dial(addr)).unwrap().0;
            assert!(req(&mut ws, "live", &[json!({"limit": 0})]).is_empty());
            ws
        })
        .await
        .unwrap();
        assert_eq!(tokio::time::Instant::now(), handle.started());

        let last = corpus[599].id;
        let (tx, rx) = tokio::sync::oneshot::channel();
        // A plain thread, not a blocking task: the clock must move while it reads.
        std::thread::spawn(move || {
            let _ = tx.send(events_until(&mut ws, ("live", last)));
        });
        let got = rx.await.unwrap();

        let first: Vec<(String, EventId)> = corpus[..600]
            .iter()
            .map(|e| ("live".to_owned(), e.id))
            .collect();
        assert_eq!(got, first);
        let pushed = handle.pushed();
        for (k, p) in pushed[..600].iter().enumerate() {
            let tick = Duration::from_millis(100) * u32::try_from(k + 1).unwrap();
            assert_eq!(
                (p.relay, p.id, p.at),
                (0, corpus[k].id, handle.started() + tick)
            );
        }
        assert_eq!(pushed[599].at - handle.started(), Duration::from_secs(60));
    });
}

/// Property: after `kill` a dial to the relay fails and its open connection ends; after `restart` the same URL
/// serves the same events. Source of truth: the corpus ids.
#[test]
fn kill_and_restart_keep_the_url() {
    let corpus = fixtures::synthetic(50);
    let mut want: Vec<EventId> = corpus.iter().map(|e| e.id).collect();
    want.sort_unstable();
    let rt = runtime();
    let handle = rt
        .block_on(Server::spawn(config(corpus, 1, Rate::off())))
        .unwrap();
    let url = handle.url(0);
    let all = |ws: &mut Ws| {
        let mut ids = req(ws, "all", &[json!({})]);
        ids.sort_unstable();
        ids
    };
    let mut before = connect(&handle, 0);
    assert_eq!(all(&mut before), want);

    rt.block_on(handle.kill(0));
    let refused = TcpStream::connect(handle.addr(0)).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::ConnectionRefused);
    match before.read() {
        Ok(Message::Close(_)) => {}
        Err(tungstenite::Error::Io(e))
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            panic!("the open connection does not end: {e}")
        }
        Err(_) => {}
        Ok(other) => panic!("the open connection ends, got {other:?}"),
    }

    rt.block_on(handle.restart(0)).unwrap();
    assert_eq!(handle.url(0), url);
    let mut after = connect(&handle, 0);
    assert_eq!(all(&mut after), want);
    // A ping gets its pong and is counted.
    after.send(Message::Ping(b"p".to_vec().into())).unwrap();
    assert!(matches!(after.read().unwrap(), Message::Pong(p) if p.as_ref() == b"p"));
    assert_eq!(handle.counters(0).pings, 1);
}

/// Property: `NOTICE` and `CLOSED` carry the chosen text; a closed subscription gets no live event; a filter
/// field replay does not serve, or a message it does not read, is refused, never answered broader. Source of
/// truth: the texts and the messages sent here.
#[test]
fn notice_and_closed_carry_the_text() {
    let all = fixtures::synthetic(30);
    let (corpus, extra) = all.split_at(20);
    let rt = runtime();
    let handle = rt
        .block_on(Server::spawn(config(corpus.to_vec(), 1, Rate::off())))
        .unwrap();
    let mut ws = connect(&handle, 0);
    assert!(req(&mut ws, "gone", &[json!({"limit": 0})]).is_empty());

    handle.notice(0, "a chosen notice");
    assert_eq!(recv(&mut ws), json!(["NOTICE", "a chosen notice"]));
    handle.closed(0, "rate-limited: a chosen reason");
    assert_eq!(
        recv(&mut ws),
        json!(["CLOSED", "gone", "rate-limited: a chosen reason"])
    );

    send(&mut ws, &json!(["REQ", "tags", {"#e": ["00"]}]));
    assert_eq!(
        recv(&mut ws),
        json!(["CLOSED", "tags", "unsupported: filter field #e"])
    );
    send(&mut ws, &json!(["EVENT", {}]));
    assert_eq!(
        recv(&mut ws),
        json!(["NOTICE", "error: no verb and subscription id"])
    );

    // "gone" is closed: the published event reaches only the subscription opened after it.
    assert!(req(&mut ws, "open", &[json!({"limit": 0})]).is_empty());
    handle.publish(0, extra[0].clone());
    assert_eq!(
        events_until(&mut ws, ("open", extra[0].id)),
        [("open".to_owned(), extra[0].id)]
    );
    // A copy for "gone" would come before the answer of this REQ, and `req` refuses it.
    assert!(req(&mut ws, "probe", &[json!({"limit": 0})]).is_empty());
}

/// Property: replay shares no code with net (rule 6 of docs/spec/code.md#dependency-rules) and the binary never
/// links replay. Source of truth: the edges `cargo metadata` reads from the manifests.
#[test]
fn has_no_net_edge() {
    let out = Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let meta: Value = serde_json::from_slice(&out.stdout).unwrap();
    let deps = |name: &str| -> Vec<(String, Value)> {
        let pkg = meta["packages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == name)
            .unwrap_or_else(|| panic!("no package {name}"));
        pkg["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| (d["name"].as_str().unwrap().to_owned(), d["kind"].clone()))
            .collect()
    };
    let replay = deps("bigbrotr-replay");
    assert!(
        replay.iter().any(|(n, _)| n == "bigbrotr-core"),
        "the check reads the edges"
    );
    assert!(
        replay.iter().all(|(n, _)| n != "bigbrotr-net"),
        "bigbrotr-replay -> bigbrotr-net (any kind)"
    );
    let binary = deps("bigbrotr");
    assert!(
        !binary
            .iter()
            .any(|(n, kind)| n == "bigbrotr-replay" && kind.is_null()),
        "bigbrotr -> bigbrotr-replay as a normal dependency"
    );
}

/// Property: a file of events, one per line, gives the events back. Source of truth: the events written.
#[test]
fn from_jsonl_reads_each_line() {
    let events = fixtures::synthetic(5);
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-from-jsonl.jsonl");
    let mut text = Vec::new();
    for e in &events {
        text.extend_from_slice(&e.to_json());
        text.extend_from_slice(b"\n\n");
    }
    std::fs::write(&path, &text).unwrap();
    assert_eq!(fixtures::from_jsonl(&path).unwrap(), events);
    text.extend_from_slice(b"{\"id\":1}\n");
    std::fs::write(&path, &text).unwrap();
    let err = fixtures::from_jsonl(&path).unwrap_err().to_string();
    assert!(err.ends_with(":11: missing_field"), "{err}");
}

/// One masked client frame of at most 125 bytes, as RFC 6455 section 5.2 lays it out.
fn masked_frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
    const MASK: [u8; 4] = [0x37, 0xfa, 0x21, 0x3d];
    let mut out = vec![
        u8::from(fin) << 7 | opcode,
        0x80 | u8::try_from(payload.len()).unwrap(),
    ];
    out.extend_from_slice(&MASK);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ MASK[i % 4]));
    out
}

/// Property: a control frame between two fragments of a text message does not end that message (RFC 6455
/// sections 5.4 and 5.5.3: control frames may come inside a fragmented message, and a pong may come unasked).
/// Source of truth: the RFC and the corpus: the REQ split around a pong is answered as if sent whole.
#[test]
fn control_frame_between_fragments_keeps_the_message() {
    use std::io::Write;
    let corpus = fixtures::synthetic(5);
    let newest = corpus
        .iter()
        .min_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.0.cmp(&b.id.0)))
        .unwrap()
        .id;
    let rt = runtime();
    let handle = rt
        .block_on(Server::spawn(config(corpus, 1, Rate::off())))
        .unwrap();
    let mut ws = connect(&handle, 0);
    let mut frames = masked_frame(false, 0x1, br#"["REQ""#);
    frames.extend(masked_frame(true, 0xa, b""));
    frames.extend(masked_frame(true, 0x0, br#","s",{"limit":1}]"#));
    ws.get_mut().write_all(&frames).unwrap();

    let msg = recv(&mut ws);
    let (sub, event) = event_of(&msg).unwrap_or_else(|| panic!("not EVENT: {msg}"));
    assert_eq!((sub.as_str(), event.id), ("s", newest));
    assert_eq!(recv(&mut ws), json!(["EOSE", "s"]));
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// What one reconciliation gave the client.
#[derive(Debug, Default)]
struct Synced {
    have: Vec<EventId>,
    need: Vec<EventId>,
    /// The length of each negentropy message of the relay, before hex.
    frames: Vec<usize>,
}

/// Drives one NIP-77 reconciliation with the negentropy crate as the client, over the local set `local`
/// (`created_at`, id), with no client frame limit. Returns the `NEG-ERR` message when the relay refuses.
fn reconcile(
    ws: &mut Ws,
    sub: &str,
    filter: &Value,
    local: &[(u64, EventId)],
) -> Result<Synced, Value> {
    let mut set = NegentropyStorageVector::new();
    for (at, id) in local {
        set.insert(*at, Id::from_byte_array(id.0)).unwrap();
    }
    set.seal().unwrap();
    let mut client = Negentropy::owned(set, 0).unwrap();
    let init = client.initiate().unwrap();
    send(ws, &json!(["NEG-OPEN", sub, filter, hex(&init)]));
    let mut synced = Synced::default();
    loop {
        let msg = recv(ws);
        match msg[0].as_str().unwrap() {
            "NEG-ERR" => return Err(msg),
            "NEG-MSG" => assert_eq!(msg[1], sub),
            _ => panic!("not NEG-MSG or NEG-ERR: {msg}"),
        }
        let frame = unhex(msg[2].as_str().unwrap());
        synced.frames.push(frame.len());
        let (mut have, mut need) = (Vec::new(), Vec::new());
        let next = client
            .reconcile_with_ids(&frame, &mut have, &mut need)
            .unwrap();
        synced
            .have
            .extend(have.iter().map(|id| EventId(id.to_bytes())));
        synced
            .need
            .extend(need.iter().map(|id| EventId(id.to_bytes())));
        match next {
            Some(next) => send(ws, &json!(["NEG-MSG", sub, hex(&next)])),
            None => {
                send(ws, &json!(["NEG-CLOSE", sub]));
                return Ok(synced);
            }
        }
    }
}

/// One line of the served log: relay URL, id, method.
type Line = (String, EventId, String);

/// Reads the served log written by replay; each line has four fields and a time in ms after 2020.
fn served_lines(path: &std::path::Path) -> Vec<Line> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            assert_eq!(f.len(), 4, "{line}");
            assert!(f[3].parse::<u64>().unwrap() > 1_577_836_800_000, "{line}");
            let id = EventId(unhex(f[1]).try_into().unwrap());
            (f[0].to_owned(), id, f[2].to_owned())
        })
        .collect()
}

fn log_path(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(name)
}

fn sorted(mut ids: Vec<EventId>) -> Vec<EventId> {
    ids.sort_unstable();
    ids
}

/// Property: a reconciliation driven by the negentropy crate as the client, with a local set that differs from
/// the relay's set in the window by 1,000 ids each way, gives exactly those ids as need and have; the relay's
/// events outside the window take no part; every need id is logged `neg`, and every logged id is in the relay's
/// set. Source of truth: the two id sets, built here from the corpus.
#[test]
fn neg_matches_reference() {
    let all = fixtures::synthetic(6000);
    let (since, until) = (
        fixtures::SYNTHETIC_BASE + 1000,
        fixtures::SYNTHETIC_BASE + 5000,
    );
    let in_window: Vec<&Event> = all
        .iter()
        .filter(|e| (since..=until).contains(&e.created_at))
        .collect();
    // Only the local set has `only_local`; only the relay has `only_relay`.
    let only_local: Vec<EventId> = in_window[..1000].iter().map(|e| e.id).collect();
    let only_relay: Vec<EventId> = in_window[1000..2000].iter().map(|e| e.id).collect();
    let corpus: Vec<Event> = all
        .iter()
        .filter(|e| !only_local.contains(&e.id))
        .cloned()
        .collect();
    let local: Vec<(u64, EventId)> = in_window
        .iter()
        .filter(|e| !only_relay.contains(&e.id))
        .map(|e| (e.created_at, e.id))
        .collect();
    assert!(local.len() > 2000 && all.len() > in_window.len());

    let path = log_path("replay-neg-reference.log");
    let mut cfg = config(corpus, 1, Rate::off());
    cfg.served_log = Some(ServedLog::create(&path).unwrap());
    let rt = runtime();
    let handle = rt.block_on(Server::spawn(cfg)).unwrap();
    let mut ws = connect(&handle, 0);
    let window = json!({"since": since, "until": until});
    let synced = reconcile(&mut ws, "n", &window, &local).unwrap();
    assert_eq!(sorted(synced.need.clone()), sorted(only_relay.clone()));
    assert_eq!(sorted(synced.have), sorted(only_local.clone()));
    assert!(synced.frames.len() > 1, "{:?}", synced.frames);

    // Once this answer is in, the lines of every earlier frame are written.
    assert!(req(&mut ws, "sync", &[json!({"limit": 0})]).is_empty());
    let logged: HashSet<EventId> = served_lines(&path)
        .into_iter()
        .map(|(url, id, method)| {
            assert_eq!(
                (url.as_str(), method.as_str()),
                (handle.url(0).as_str(), "neg")
            );
            id
        })
        .collect();
    let relay_set: HashSet<EventId> = in_window
        .iter()
        .map(|e| e.id)
        .filter(|id| !only_local.contains(id))
        .collect();
    assert!(synced.need.iter().all(|id| logged.contains(id)));
    assert!(logged.is_subset(&relay_set));
}

/// Property: a `NEG-OPEN` whose set is above `max_sync` gets `NEG-ERR blocked`, one at `max_sync` is served; no
/// negentropy message of the relay is above `frame_max`, and a set larger than one frame still reconciles;
/// `COUNT` gives the count of the events that match any filter, `limit` not counted; a relay of class `paged`
/// answers `NEG-OPEN` with `NEG-ERR` and `COUNT` with `CLOSED`; a `frame_max` below 4,096 is refused. Source of
/// truth: the limits set here (strfry's `maxSyncEvents` and frame, docs/spec/collect.md#nip77) and counts of the
/// corpus.
#[test]
fn neg_limits() {
    let corpus = fixtures::synthetic(1000);
    let limits = Nip77 {
        max_sync: 300,
        frame_max: 4096,
    };
    let mut cfg = config(corpus.clone(), 2, Rate::off());
    cfg.classes = vec![Class::Nip77(limits), Class::Paged];
    let rt = runtime();
    let handle = rt.block_on(Server::spawn(cfg)).unwrap();
    let mut ws = connect(&handle, 0);

    let ids =
        |n: usize| json!({"ids": corpus[..n].iter().map(|e| hex(&e.id.0)).collect::<Vec<_>>()});
    let blocked = reconcile(&mut ws, "big", &ids(301), &[]).unwrap_err();
    assert_eq!(
        blocked,
        json!(["NEG-ERR", "big", "blocked: too many query results"])
    );
    let at_limit = reconcile(&mut ws, "max", &ids(300), &[]).unwrap();
    assert_eq!(
        sorted(at_limit.need),
        sorted(corpus[..300].iter().map(|e| e.id).collect())
    );
    // 300 ids are 9,600 bytes: more than one frame of 4,096.
    assert!(at_limit.frames.len() > 2, "{:?}", at_limit.frames);
    assert!(
        at_limit.frames.iter().all(|&n| n <= 4096),
        "{:?}",
        at_limit.frames
    );
    let window =
        json!({"since": fixtures::SYNTHETIC_BASE, "until": fixtures::SYNTHETIC_BASE + 500});
    let in_window = corpus
        .iter()
        .filter(|e| e.created_at <= fixtures::SYNTHETIC_BASE + 500)
        .count();
    assert!(in_window > 300);
    assert_eq!(
        reconcile(&mut ws, "window", &window, &[]).unwrap_err()[2],
        "blocked: too many query results"
    );

    let kind1 = corpus.iter().filter(|e| e.kind.0 == 1).count();
    let early = corpus
        .iter()
        .filter(|e| e.kind.0 == 1 || e.created_at <= fixtures::SYNTHETIC_BASE + 500)
        .count();
    send(&mut ws, &json!(["COUNT", "c1", {"kinds": [1], "limit": 5}]));
    assert_eq!(recv(&mut ws), json!(["COUNT", "c1", {"count": kind1}]));
    send(&mut ws, &json!(["COUNT", "c2", {"kinds": [1]}, window]));
    assert_eq!(recv(&mut ws), json!(["COUNT", "c2", {"count": early}]));
    assert!(kind1 > 5 && early > kind1 && early < corpus.len());

    let mut paged = connect(&handle, 1);
    let refused = reconcile(&mut paged, "n", &json!({}), &[]).unwrap_err();
    assert_eq!(
        refused,
        json!(["NEG-ERR", "n", "error: NIP-77 is not served"])
    );
    send(&mut paged, &json!(["COUNT", "c", {}]));
    assert_eq!(
        recv(&mut paged),
        json!(["CLOSED", "c", "unsupported: COUNT"])
    );
    // A NEG-MSG with no open reconciliation, and one that is not hex.
    send(&mut ws, &json!(["NEG-MSG", "none", "61"]));
    assert_eq!(
        recv(&mut ws),
        json!(["NEG-ERR", "none", "closed: no open reconciliation"])
    );
    send(&mut ws, &json!(["NEG-MSG", "none", "6Z"]));
    assert_eq!(
        recv(&mut ws),
        json!(["NEG-ERR", "none", "error: no negentropy message in hex"])
    );

    let mut small = config(corpus, 1, Rate::off());
    small.classes = vec![Class::Nip77(Nip77 {
        max_sync: 10,
        frame_max: 4095,
    })];
    let err = rt.block_on(Server::spawn(small)).err().unwrap();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
}

/// Reads one connection's messages until the `EOSE` of `last`, and returns the copies it got as served-log lines:
/// an `EVENT` before the `EOSE` of its subscription is `req`, after it `live`.
fn copies_until(ws: &mut Ws, url: &str, open: &mut HashMap<String, bool>, last: &str) -> Vec<Line> {
    let mut got = Vec::new();
    loop {
        let msg = recv(ws);
        if msg[0] == "EOSE" {
            let sub = msg[1].as_str().unwrap();
            open.insert(sub.to_owned(), true);
            if sub == last {
                return got;
            }
            continue;
        }
        let (sub, event) = event_of(&msg).unwrap_or_else(|| panic!("not EVENT or EOSE: {msg}"));
        let method = if open.get(&sub).copied().unwrap_or(false) {
            "live"
        } else {
            "req"
        };
        got.push((url.to_owned(), event.id, method.to_owned()));
    }
}

/// Property: for live, paged `REQ` and NIP-77 sessions on two relays, the served log holds one line per copy the
/// client received and per id the client was announced, with the relay, the id and the method, and no other line.
/// The NIP-77 client has an empty local set, so every announced id is a need id. Source of truth: the messages the
/// client read, classified here by their place before or after `EOSE`, and the need list of the negentropy crate.
#[test]
fn served_log_is_exact() {
    let all = fixtures::synthetic(400);
    let (corpus, extra) = all.split_at(300);
    let path = log_path("replay-served-exact.log");
    let mut cfg = config(corpus.to_vec(), 2, Rate::off());
    cfg.served_log = Some(ServedLog::create(&path).unwrap());
    let rt = runtime();
    let handle = rt.block_on(Server::spawn(cfg)).unwrap();
    let (url0, url1) = (handle.url(0), handle.url(1));
    let mut want = Vec::new();

    // Relay 0: a page, then a live subscription that also matches the page's filter, then live pushes.
    let mut a = connect(&handle, 0);
    let mut open = HashMap::new();
    send(&mut a, &json!(["REQ", "page", {"limit": 50}]));
    want.extend(copies_until(&mut a, &url0, &mut open, "page"));
    send(&mut a, &json!(["REQ", "kind1", {"kinds": [1], "limit": 0}]));
    want.extend(copies_until(&mut a, &url0, &mut open, "kind1"));
    for e in &extra[..20] {
        handle.publish(0, e.clone());
    }
    // A REQ on the same socket: its EOSE comes after every live copy, and after the log lines of each of them.
    send(&mut a, &json!(["REQ", "sync", {"limit": 0}]));
    want.extend(copies_until(&mut a, &url0, &mut open, "sync"));
    assert!(want.iter().any(|l| l.2 == "live") && want.iter().any(|l| l.2 == "req"));

    // Relay 1: a NIP-77 session over a window, then a page by kind.
    let mut b = connect(&handle, 1);
    let window =
        json!({"since": fixtures::SYNTHETIC_BASE + 100, "until": fixtures::SYNTHETIC_BASE + 250});
    let synced = reconcile(&mut b, "neg", &window, &[]).unwrap();
    assert!(synced.need.len() > 100);
    want.extend(
        synced
            .need
            .iter()
            .map(|id| (url1.clone(), *id, "neg".to_owned())),
    );
    let mut open = HashMap::new();
    send(&mut b, &json!(["REQ", "k7", {"kinds": [7], "limit": 30}]));
    want.extend(copies_until(&mut b, &url1, &mut open, "k7"));
    send(&mut b, &json!(["REQ", "sync", {"limit": 0}]));
    want.extend(copies_until(&mut b, &url1, &mut open, "sync"));

    let mut got = served_lines(&path);
    got.sort();
    want.sort();
    assert_eq!(got.len(), want.len());
    assert_eq!(got, want);
    assert_eq!(handle.counters(0).served_log_failures, 0);

    // A log that cannot be written (/dev/full: every write fails with ENOSPC) counts each frame whose lines are
    // lost, and the copies still go out.
    let mut full = config(corpus.to_vec(), 1, Rate::off());
    full.served_log = Some(ServedLog::create(std::path::Path::new("/dev/full")).unwrap());
    let handle = rt.block_on(Server::spawn(full)).unwrap();
    let mut c = connect(&handle, 0);
    assert_eq!(req(&mut c, "five", &[json!({"limit": 5})]).len(), 5);
    assert_eq!(handle.counters(0).served_log_failures, 5);
}
