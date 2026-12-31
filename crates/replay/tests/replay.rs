//! The replay server against an independent client: the synchronous WebSocket of tungstenite over a std socket,
//! which shares no frame code with replay. Real sockets on 127.0.0.1, no mock.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::net::TcpStream;
use std::process::Command;
use std::time::Duration;

use bigbrotr_core::{Event, EventId, Kind, PubKey};
use bigbrotr_replay::{
    At, Class, Config, Handle, Hostile, Nip77, Over, Pair, Rate, Redirect, ServedLog, Server,
    WriteGate, fixtures,
};
use negentropy::{Id, Negentropy, NegentropyStorageVector};
use proptest::prelude::*;
use proptest::test_runner::TestRunner;
use proptest::{collection, option, sample};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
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

/// Property: from `kill` to `restart`, and from `cut_all` to `restore_all`, a dial to each listener of the network is
/// refused and no other socket of the host binds its port: not the local end of a connect, which takes a freed port
/// with no `SO_REUSEADDR`, nor a listener with `SO_REUSEADDR`; then each listener serves again on its address. The
/// listeners: an own one, the shared one of a `Paths` network, both of `TwoPorts`. Source of truth: the bind and
/// connect results of the operating system, and the corpus.
#[test]
fn killed_ports_stay_held() {
    let rt = runtime();
    let corpus = fixtures::synthetic(3);
    let mut cfg = config(corpus.clone(), 2, Rate::off());
    cfg.hostile = vec![Hostile::TwoPorts(Pair::Same)];
    let ports = vec![vec![(At::Exact("/a".to_owned()), 0)]];
    let handle = rt.block_on(Server::spawn_with_paths(cfg, ports)).unwrap();
    let listeners = [
        (handle.addr(0), "/a"),
        (handle.addr(1), "/"),
        (handle.addr(2), "/"),
        (handle.second_addr(2).unwrap(), "/"),
    ];
    let held = || {
        for (addr, _) in listeners {
            let refused = TcpStream::connect(addr).unwrap_err();
            assert_eq!(
                refused.kind(),
                std::io::ErrorKind::ConnectionRefused,
                "{addr}"
            );
            let stranger = tokio::net::TcpSocket::new_v4().unwrap();
            let taken = stranger.bind(addr).unwrap_err();
            assert_eq!(taken.kind(), std::io::ErrorKind::AddrInUse, "{addr}");
            // A listener with `SO_REUSEADDR`, as `std::net::TcpListener::bind` makes: the probe of
            // `free_on_localhost` in a test beside this one, on a port of 127.0.0.2 that is a held one here.
            let taken = std::net::TcpListener::bind(addr).unwrap_err();
            assert_eq!(taken.kind(), std::io::ErrorKind::AddrInUse, "{addr}");
        }
    };
    let serve = || {
        for (addr, path) in listeners {
            let mut ws = connect_at(addr, path);
            assert_eq!(
                req(&mut ws, "all", &[json!({})]).len(),
                corpus.len(),
                "{addr}{path}"
            );
        }
    };
    for relay in 0..3 {
        rt.block_on(handle.kill(relay));
    }
    held();
    for relay in 0..3 {
        rt.block_on(handle.restart(relay)).unwrap();
    }
    serve();
    rt.block_on(handle.cut_all());
    held();
    rt.block_on(handle.restore_all()).unwrap();
    serve();
    // A restart of a relay that serves changes nothing: its listener stays the one that serves.
    rt.block_on(handle.restart(1)).unwrap();
    serve();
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

    send(&mut ws, &json!(["REQ", "search", {"search": "x"}]));
    assert_eq!(
        recv(&mut ws),
        json!(["CLOSED", "search", "unsupported: filter field search"])
    );
    send(&mut ws, &json!(["REQ", "tags", {"#ee": ["00"]}]));
    assert_eq!(
        recv(&mut ws),
        json!(["CLOSED", "tags", "unsupported: filter field #ee"])
    );
    send(&mut ws, &json!(["PUBLISH", {}]));
    assert_eq!(
        recv(&mut ws),
        json!(["NOTICE", "error: no verb and subscription id"])
    );
    send(&mut ws, &json!(["EVENT", {}]));
    assert_eq!(
        recv(&mut ws),
        json!(["OK", "", false, "invalid: the event does not verify"])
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

/// Property: a test of another crate makes, with `fixtures::signed` and a key of `fixtures::keys`, a signed event
/// of the kind, time, tags and content it asks: a kind 30078 event, and events of strings that NIP-01 must escape
/// (quotes, backslashes, every control byte, U+2028, a 64 KiB content of escapes, an empty tag). Each has the
/// fields asked and the author of its key, passes `verify::stored` and the parser of core, and is the same on a
/// second call; one byte more of content is `BadId`, the signature of another event is `BadSig`. Source of truth:
/// `core::verify`, which `crates/core/tests/differential.rs` checks against the `nostr` crate on JSON escapes and
/// U+2028, and `serde_json`, which shares no code with core, for the strings that the JSON of the event holds.
#[test]
fn signed_makes_the_event_asked() {
    use bigbrotr_core::verify::{Reject, stored};

    let keys = fixtures::keys();
    let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
    let controls: String = (0u8..0x20).chain([0x7f]).map(char::from).collect();
    let hostile = format!("\"quoted\" \\ / {controls} \u{2028}\u{2029} e\u{301} \u{1f9ea}");
    let cases = [
        (
            Kind(30078),
            fixtures::SYNTHETIC_BASE,
            vec![s(&["d", "bigbrotr/test"]), s(&["p", &"ab".repeat(32)])],
            "app data".to_owned(),
        ),
        (
            Kind(30078),
            u64::MAX,
            vec![
                s(&["d", &hostile]),
                s(&[&controls, "\\\""]),
                s(&[]),
                s(&[""]),
            ],
            hostile.clone(),
        ),
        (
            Kind(u16::MAX),
            0,
            Vec::new(),
            "\"\\\u{0}\u{1f}".repeat(16 << 10),
        ),
    ];
    assert_eq!(cases[2].3.len(), 64 << 10);
    for (i, (kind, created_at, tags, content)) in cases.into_iter().enumerate() {
        let key = &keys[i % keys.len()];
        let e = fixtures::signed(key, created_at, kind, tags.clone(), content.clone());
        assert_eq!(stored(&e), Ok(()), "case {i}");
        assert_eq!(
            (e.kind, e.created_at, &e.tags, &e.content),
            (kind, created_at, &tags, &content),
            "case {i}"
        );
        assert_eq!(
            e.pubkey.0,
            key.x_only_public_key().0.to_byte_array(),
            "case {i}"
        );
        let json = e.to_json();
        assert_eq!(bigbrotr_core::parse(&json).unwrap().event, e, "case {i}");
        let v: Value = serde_json::from_slice(&json).unwrap();
        assert_eq!(
            (&v["tags"], &v["content"]),
            (&json!(tags), &json!(content)),
            "case {i}"
        );
        assert_eq!(fixtures::signed(key, created_at, kind, tags, content), e);

        let mut longer = e.clone();
        longer.content.push(' ');
        assert_eq!(stored(&longer), Err(Reject::BadId), "case {i}");
        let mut other = e;
        other.sig = fixtures::signed(&keys[i + 1], 0, kind, Vec::new(), String::new()).sig;
        assert_eq!(stored(&other), Err(Reject::BadSig), "case {i}");
    }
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
        count: true,
        ..Nip77::default()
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
        count: true,
        ..Nip77::default()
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

/// The `User-Agent` of every request of the tests of the v0.5 modes.
const AGENT: &str = "replay-test/1 (+agent)";

/// The relays of `hostile`, after no normal relay.
fn spawn_hostile(
    rt: &tokio::runtime::Runtime,
    corpus: Vec<Event>,
    hostile: Vec<Hostile>,
) -> Handle {
    let mut cfg = config(corpus, 0, Rate::off());
    cfg.hostile = hostile;
    rt.block_on(Server::spawn(cfg)).unwrap()
}

/// A WebSocket client on `path` of the listener `addr`, with `User-Agent: AGENT`.
fn connect_at(addr: std::net::SocketAddr, path: &str) -> Ws {
    let mut request = format!("ws://{addr}{path}").into_client_request().unwrap();
    request
        .headers_mut()
        .insert("user-agent", AGENT.parse().unwrap());
    tungstenite::client(request, dial(addr)).unwrap().0
}

/// One answer of an HTTP request written and read by hand: the status, the headers (names in lower case) and the
/// body, whose length is the `content-length`.
struct Answer {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Answer {
    fn document(&self) -> Value {
        assert_eq!(self.status, 200);
        assert_eq!(self.headers["content-type"], "application/nostr+json");
        serde_json::from_slice(&self.body).unwrap()
    }
}

/// A NIP-11 GET of `path` on the listener `addr`, by hand over a std socket; the relay closes the socket after
/// its answer.
fn nip11_get(addr: std::net::SocketAddr, path: &str) -> Answer {
    use std::io::{Read, Write};
    let mut tcp = dial(addr);
    let head = format!(
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nAccept: application/nostr+json\r\nUser-Agent: {AGENT}\r\n\r\n"
    );
    tcp.write_all(head.as_bytes()).unwrap();
    let mut all = Vec::new();
    tcp.read_to_end(&mut all).unwrap();
    let end = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = std::str::from_utf8(&all[..end]).unwrap();
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers: HashMap<String, String> = lines
        .map(|l| {
            let (n, v) = l.split_once(':').unwrap();
            (n.trim().to_ascii_lowercase(), v.trim().to_owned())
        })
        .collect();
    let body = all[end + 4..].to_vec();
    assert_eq!(headers["content-length"], body.len().to_string());
    Answer {
        status,
        headers,
        body,
    }
}

/// An event signed here by the secret key `[secret; 32]`, with secp256k1 directly: the replay fixtures are not the
/// source of truth of these tests.
fn sign(secret: u8, created_at: u64, kind: u16, tags: &[&[&str]], content: &str) -> Event {
    let key = secp256k1::Keypair::from_secret_bytes([secret; 32]).unwrap();
    let mut event = Event {
        id: EventId([0; 32]),
        pubkey: PubKey(key.x_only_public_key().0.to_byte_array()),
        created_at,
        kind: Kind(kind),
        tags: tags
            .iter()
            .map(|t| t.iter().map(|s| (*s).to_owned()).collect())
            .collect(),
        content: content.to_owned(),
        sig: [0; 64],
    };
    event.id = event.computed_id();
    event.sig = secp256k1::schnorr::sign_no_aux_rand(&event.id.0, &key).to_byte_array();
    event
}

fn event_json(e: &Event) -> Value {
    serde_json::from_slice(&e.to_json()).unwrap()
}

/// Writes the event and returns the `OK` answer: accepted, and the text.
fn write(ws: &mut Ws, e: &Event) -> (bool, String) {
    send(ws, &json!(["EVENT", event_json(e)]));
    let ok = recv(ws);
    assert_eq!(
        (&ok[0], &ok[1]),
        (&json!("OK"), &json!(hex(&e.id.0))),
        "{ok}"
    );
    (ok[2].as_bool().unwrap(), ok[3].as_str().unwrap().to_owned())
}

/// The challenge of the `AUTH` message that a relay sends first on a connection.
fn challenge(ws: &mut Ws) -> String {
    let msg = recv(ws);
    assert_eq!(msg[0], "AUTH", "{msg}");
    msg[1].as_str().unwrap().to_owned()
}

/// Answers the challenge with a kind 22242 event of the key `[secret; 32]`; the relay takes it.
fn authenticate(ws: &mut Ws, secret: u8, challenge: &str) {
    let auth = sign(
        secret,
        fixtures::SYNTHETIC_BASE,
        22242,
        &[&["relay", "ws://replay"], &["challenge", challenge]],
        "",
    );
    send(ws, &json!(["AUTH", event_json(&auth)]));
    let ok = recv(ws);
    assert_eq!((&ok[0], &ok[2]), (&json!("OK"), &json!(true)), "{ok}");
}

fn ids_filter(events: &[&Event]) -> Value {
    json!({"ids": events.iter().map(|e| hex(&e.id.0)).collect::<Vec<_>>()})
}

/// The first `NEG-MSG` a relay answers to the `NEG-OPEN` of a client with an empty set, as sent.
fn first_neg_reply(ws: &mut Ws) -> Value {
    let mut empty = NegentropyStorageVector::new();
    empty.seal().unwrap();
    let mut client = Negentropy::owned(empty, 0).unwrap();
    send(
        ws,
        &json!(["NEG-OPEN", "n", {}, hex(&client.initiate().unwrap())]),
    );
    let reply = recv(ws);
    assert_eq!(reply[0], "NEG-MSG", "{reply}");
    send(ws, &json!(["NEG-CLOSE", "n"]));
    reply
}

/// Property: a `CatchAll` relay serves the same ids on `/`, `/a/b` and `/bb-<16 hex>`, every event of its corpus;
/// a NIP-11 GET gets the document only at `/` and 404 elsewhere, and two documents differ only in
/// `limitation.created_at_lower_limit`; a normal relay serves its document on any path, and 404 without one.
/// Source of truth: the corpus, and the HTTP answers parsed here by hand.
#[test]
fn catch_all() {
    let rt = runtime();
    let corpus = fixtures::synthetic(40);
    let mut cfg = config(corpus.clone(), 1, Rate::off());
    cfg.hostile = vec![Hostile::CatchAll {
        nip11_root_only: true,
        volatile_limit: true,
    }];
    let handle = rt.block_on(Server::spawn(cfg)).unwrap();
    let base = json!({"name": "catch-all", "limitation": {"max_limit": 500}});
    handle.set_nip11(1, Some(base.clone()));
    let all: HashSet<EventId> = corpus.iter().map(|e| e.id).collect();
    for path in ["/", "/a/b", "/bb-0123456789abcdef"] {
        let mut ws = connect_at(handle.addr(1), path);
        let got = req(&mut ws, "all", &[json!({})]);
        assert_eq!(got.len(), all.len(), "{path}");
        assert_eq!(got.into_iter().collect::<HashSet<_>>(), all, "{path}");
    }
    let first = nip11_get(handle.addr(1), "/").document();
    let second = nip11_get(handle.addr(1), "/").document();
    let limit = |d: &Value| d["limitation"]["created_at_lower_limit"].as_u64().unwrap();
    assert_ne!(limit(&first), limit(&second));
    for mut doc in [first, second] {
        doc["limitation"]
            .as_object_mut()
            .unwrap()
            .remove("created_at_lower_limit");
        assert_eq!(doc, base);
    }
    for path in ["/a/b", "/bb-0123456789abcdef", "/a?x=/"] {
        let answer = nip11_get(handle.addr(1), path);
        assert_eq!(answer.status, 404, "{path}");
    }

    assert_eq!(nip11_get(handle.addr(0), "/").status, 404);
    let plain = json!({"name": "plain"});
    handle.set_nip11(0, Some(plain.clone()));
    assert_eq!(nip11_get(handle.addr(0), "/a/b").document(), plain);
}

/// Property: a `TwoPorts` relay of one relay gives the same ids, the same NIP-77 first reply and the same NIP-11
/// document on both listeners; the split variant gives each listener other ids, together the corpus; the
/// challenge variant sends an `AUTH` challenge on the second listener only. Source of truth: the corpus and the
/// first message of each connection.
#[test]
fn two_ports() {
    let rt = runtime();
    let corpus = fixtures::synthetic(60);
    let modes = [Pair::Same, Pair::Split, Pair::AuthSecond];
    let handle = spawn_hostile(&rt, corpus.clone(), modes.map(Hostile::TwoPorts).to_vec());
    let all: HashSet<EventId> = corpus.iter().map(|e| e.id).collect();
    for (relay, pair) in modes.into_iter().enumerate() {
        let doc = json!({"name": format!("{pair:?}")});
        handle.set_nip11(relay, Some(doc.clone()));
        let second = handle.second_addr(relay).unwrap();
        assert_ne!(second, handle.addr(relay));
        let mut ids = Vec::new();
        let mut neg = Vec::new();
        for (port, addr) in [handle.addr(relay), second].into_iter().enumerate() {
            let mut ws = connect_at(addr, "/");
            if pair == Pair::AuthSecond && port == 1 {
                challenge(&mut ws);
            }
            // A connection without a challenge gets nothing before the answer to its first message.
            let got = req(&mut ws, "all", &[json!({})]);
            ids.push(got.into_iter().collect::<HashSet<_>>());
            neg.push(first_neg_reply(&mut ws));
            assert_eq!(nip11_get(addr, "/").document(), doc);
        }
        if pair == Pair::Split {
            assert!(ids[0].is_disjoint(&ids[1]));
            assert!(!ids[0].is_empty() && !ids[1].is_empty());
            assert_eq!(&ids[0] | &ids[1], all);
            assert_ne!(neg[0], neg[1]);
        } else {
            assert_eq!((&ids[0], &ids[1]), (&all, &all), "{pair:?}");
            assert_eq!(neg[0], neg[1], "{pair:?}");
        }
    }
}

/// Property: on an `AuthorOnly` relay a kind 30078 written after AUTH by key K is served by `ids` only to K: an
/// anonymous connection and one authenticated as another key get `EOSE` with no event; a newer version under the
/// same `d` replaces it, and the older one written again is a duplicate. Source of truth: the events signed here
/// and the NIP-01 rule of addressable events.
#[test]
fn author_only_read_back() {
    let rt = runtime();
    let handle = spawn_hostile(&rt, fixtures::synthetic(10), vec![Hostile::AuthorOnly]);
    let at = fixtures::SYNTHETIC_BASE + 5_000;
    let first = sign(1, at, 30078, &[&["d", "probe"]], "first");
    let newer = sign(1, at + 1, 30078, &[&["d", "probe"]], "newer");
    let mut k = connect_at(handle.addr(0), "/");
    let c = challenge(&mut k);
    authenticate(&mut k, 1, &c);
    assert_eq!(write(&mut k, &first), (true, String::new()));
    assert_eq!(req(&mut k, "r", &[ids_filter(&[&first])]), vec![first.id]);

    let mut anonymous = connect_at(handle.addr(0), "/");
    challenge(&mut anonymous);
    let mut other = connect_at(handle.addr(0), "/");
    let c = challenge(&mut other);
    authenticate(&mut other, 2, &c);
    for ws in [&mut anonymous, &mut other] {
        assert!(req(ws, "r", &[ids_filter(&[&first])]).is_empty());
    }

    assert_eq!(write(&mut k, &newer), (true, String::new()));
    let (accepted, text) = write(&mut k, &first);
    assert!(accepted && text.starts_with("duplicate:"), "{text}");
    let both = ids_filter(&[&first, &newer]);
    assert_eq!(
        req(&mut k, "r", std::slice::from_ref(&both)),
        vec![newer.id]
    );
    for ws in [&mut anonymous, &mut other] {
        assert!(req(ws, "r", std::slice::from_ref(&both)).is_empty());
    }
}

/// Property: a `WriteAuth` relay serves reads and answers every `EVENT` with `OK false` and `auth-required:`,
/// also after AUTH, and its NIP-11 document has `limitation.auth_required: true`; the variant sends a challenge
/// first and answers every `REQ` with only `EOSE`. Source of truth: the corpus and the answers of the Design of the
/// mode.
#[test]
fn write_auth() {
    let rt = runtime();
    let corpus = fixtures::synthetic(20);
    let modes = vec![
        Hostile::WriteAuth { challenge: false },
        Hostile::WriteAuth { challenge: true },
    ];
    let handle = spawn_hostile(&rt, corpus.clone(), modes);
    let note = sign(3, fixtures::SYNTHETIC_BASE + 9_000, 1, &[], "note");
    for (relay, challenged) in [(0, false), (1, true)] {
        let mut ws = connect_at(handle.addr(relay), "/");
        let c = challenged.then(|| challenge(&mut ws));
        let all = req(&mut ws, "all", &[json!({})]);
        assert_eq!(all.len(), if challenged { 0 } else { corpus.len() });
        let (accepted, text) = write(&mut ws, &note);
        assert!(!accepted && text.starts_with("auth-required:"), "{text}");
        if let Some(c) = c {
            authenticate(&mut ws, 3, &c);
            let (accepted, text) = write(&mut ws, &note);
            assert!(!accepted && text.starts_with("auth-required:"), "{text}");
            assert!(req(&mut ws, "all", &[json!({})]).is_empty());
        }
        let doc = nip11_get(handle.addr(relay), "/").document();
        assert_eq!(doc, json!({"limitation": {"auth_required": true}}));
    }
}

/// Property: an `AuthRead` relay sends an `AUTH` challenge first and answers each `REQ` of a connection that did not
/// authenticate, the one of the census `read` check and one by `ids`, with one `CLOSED auth-required:` and no `EVENT`
/// or `EOSE`; the subscription is not open after it, so a live event published then reaches none of them. After AUTH
/// with a key of no event, the same connection gets the corpus and the live event. Source of truth: the corpus and
/// the event signed here, the `CLOSED` and `auth-required:` of NIP-01 and NIP-42, and the `read` check of
/// docs/spec/census.md#checks (`["REQ", <sub>, {"limit":1}]`).
#[test]
fn auth_read() {
    let rt = runtime();
    let corpus = fixtures::synthetic(20);
    let handle = spawn_hostile(&rt, corpus.clone(), vec![Hostile::AuthRead]);
    let mut ws = connect_at(handle.addr(0), "/");
    let c = challenge(&mut ws);
    for (sub, filter) in [
        ("read", json!({"limit": 1})),
        ("id", ids_filter(&[&corpus[3]])),
    ] {
        send(&mut ws, &json!(["REQ", sub, filter]));
        let closed = recv(&mut ws);
        assert_eq!(closed.as_array().unwrap().len(), 3, "{closed}");
        assert_eq!((&closed[0], &closed[1]), (&json!("CLOSED"), &json!(sub)));
        assert!(
            closed[2].as_str().unwrap().starts_with("auth-required:"),
            "{closed}"
        );
    }
    let live = sign(9, fixtures::SYNTHETIC_BASE + 9_000, 1, &[], "live");
    handle.publish(0, live.clone());
    // The pong closes the answer: an `EVENT` of an open subscription would come before it.
    ws.send(Message::Ping(b"p".to_vec().into())).unwrap();
    assert!(matches!(ws.read().unwrap(), Message::Pong(p) if p.as_ref() == b"p"));
    authenticate(&mut ws, 9, &c);
    let mut want: Vec<EventId> = corpus.iter().map(|e| e.id).collect();
    want.push(live.id);
    assert_eq!(sorted(req(&mut ws, "all", &[json!({})])), sorted(want));
}

/// Property: an `AuthReadOwn` relay refuses a `REQ` and a `NEG-OPEN` before AUTH with `auth-required:`. After AUTH it
/// serves both, with a direct message only when its author is the key, as `AuthorOnly`. A `RefuseOpen` relay refuses a
/// `NEG-OPEN` with an open filter with `blocked:` and serves one that names kinds. Source of truth: the corpus signed
/// here, and docs/spec/collect.md#restricted.
#[test]
fn refused_neg() {
    let rt = runtime();
    let mut corpus = fixtures::synthetic(3);
    let notes = corpus.iter().filter(|e| e.kind.0 == 1).count();
    corpus.push(sign(9, fixtures::SYNTHETIC_BASE, 4, &[], "message"));
    let handle = spawn_hostile(&rt, corpus, vec![Hostile::AuthReadOwn, Hostile::RefuseOpen]);
    let neg = |ws: &mut Ws, filter: &Value| {
        let got = reconcile(ws, "n", filter, &[]);
        got.map(|s| s.need.len())
            .map_err(|e| e[2].as_str().unwrap().split(':').next().unwrap().to_owned())
    };
    let open = json!({});
    for (key, seen) in [(9, 4), (8, 3)] {
        let mut ws = connect_at(handle.addr(0), "/");
        let c = challenge(&mut ws);
        send(&mut ws, &json!(["REQ", "r", open]));
        assert_eq!(recv(&mut ws)[0], json!("CLOSED"));
        assert_eq!(neg(&mut ws, &open), Err("auth-required".to_owned()));
        authenticate(&mut ws, key, &c);
        assert_eq!(req(&mut ws, "all", std::slice::from_ref(&open)).len(), seen);
        assert_eq!(neg(&mut ws, &open), Ok(seen));
    }
    let mut ws = connect_at(handle.addr(1), "/");
    assert_eq!(neg(&mut ws, &open), Err("blocked".to_owned()));
    assert_eq!(neg(&mut ws, &json!({"kinds": [1]})), Ok(notes));
}

/// Property: a `KindAllowList` relay takes a kind 1 write and then serves it, answers a kind 30078 write with
/// `OK false` and `blocked:` and does not serve it, and adds `limitation.restricted_writes: false` to its NIP-11
/// document, keeping the other fields. Source of truth: the events signed here and the Design of the mode.
#[test]
fn kind_allow_list() {
    let rt = runtime();
    let handle = spawn_hostile(&rt, fixtures::synthetic(5), vec![Hostile::KindAllowList]);
    handle.set_nip11(
        0,
        Some(json!({"name": "kinds", "limitation": {"max_limit": 100}})),
    );
    let at = fixtures::SYNTHETIC_BASE + 9_000;
    let note = sign(4, at, 1, &[], "note");
    let app = sign(4, at, 30078, &[&["d", "probe"]], "app");
    let mut ws = connect_at(handle.addr(0), "/");
    assert_eq!(write(&mut ws, &note), (true, String::new()));
    let (accepted, text) = write(&mut ws, &app);
    assert!(!accepted && text.starts_with("blocked:"), "{text}");
    assert_eq!(
        req(&mut ws, "r", &[ids_filter(&[&note, &app])]),
        vec![note.id]
    );
    let doc = nip11_get(handle.addr(0), "/").document();
    let want =
        json!({"name": "kinds", "limitation": {"max_limit": 100, "restricted_writes": false}});
    assert_eq!(doc, want);
}

/// Property: a `RefuseWrites` relay answers each write with `OK false` and its text and holds nothing. A `LateRead` relay
/// answers `OK true`, serves the event to no reader before `Handle::index`, and serves it then by `ids`. Both count each
/// `EVENT` that came. Source of truth: the events signed here.
#[test]
fn refused_and_late_writes() {
    let rt = runtime();
    let text = "blocked: not on the list";
    let modes = vec![Hostile::RefuseWrites(text), Hostile::LateRead];
    let handle = spawn_hostile(&rt, Vec::new(), modes);
    let (e, _) = probe_event(6);
    let read = |relay: usize| {
        let mut reader = connect_at(handle.addr(relay), "/");
        req(&mut reader, "id", &[ids_filter(&[&e])])
    };
    for (relay, answer) in [(0, (false, text.to_owned())), (1, (true, String::new()))] {
        let mut writer = connect_at(handle.addr(relay), "/");
        assert_eq!(write(&mut writer, &e), answer);
        assert_eq!(read(relay), []);
        handle.index(relay);
        assert_eq!(handle.counters(relay).events, std::slice::from_ref(&e));
    }
    assert_eq!(read(0), []);
    assert_eq!(read(1), [e.id]);
}

/// The three forms of `NoReadChallenge` that the read-back of the write probe meets.
const NO_READ_CHALLENGE: [(WriteGate, bool); 3] = [
    (WriteGate::Open, true),
    (WriteGate::Open, false),
    (WriteGate::AfterAuth, false),
];

fn no_read_challenge(rt: &tokio::runtime::Runtime) -> Handle {
    let modes = NO_READ_CHALLENGE.map(|(write, serve)| Hostile::NoReadChallenge { write, serve });
    spawn_hostile(rt, fixtures::synthetic(5), modes.to_vec())
}

/// The kind 30078 event of key `[secret; 32]` that the write probe writes, and the filter of its address.
fn probe_event(secret: u8) -> (Event, Value) {
    let e = sign(
        secret,
        fixtures::SYNTHETIC_BASE + 9_000,
        30078,
        &[&["d", "probe"]],
        "probe",
    );
    let address = json!({"kinds": [30078], "authors": [hex(&e.pubkey.0)], "#d": ["probe"]});
    (e, address)
}

/// Property: in each form of `NoReadChallenge` the NIP-11 document lists 42 in `supported_nips`, beside the NIPs
/// of the document set by the test and once, and a connection that only reads gets no `AUTH` frame: two `REQ`s each
/// get their answer and `EOSE` as the first frames of the socket (`req` fails on any other frame). Source of truth:
/// the documents set here and the frame order of NIP-01.
#[test]
fn no_read_challenge_reader() {
    let rt = runtime();
    let handle = no_read_challenge(&rt);
    handle.set_nip11(0, Some(json!({"supported_nips": [1, 42]})));
    handle.set_nip11(1, Some(json!({"name": "nrc", "supported_nips": [1, 11]})));
    let want = [
        json!({"supported_nips": [1, 42]}),
        json!({"name": "nrc", "supported_nips": [1, 11, 42]}),
        json!({"supported_nips": [42]}),
    ];
    for (relay, want) in want.into_iter().enumerate() {
        assert_eq!(nip11_get(handle.addr(relay), "/").document(), want);
        let mut ws = connect_at(handle.addr(relay), "/");
        let serve = NO_READ_CHALLENGE[relay].1;
        let all = req(&mut ws, "all", &[json!({})]);
        assert_eq!(all.len(), if serve { 5 } else { 0 }, "{relay}");
        assert_eq!(
            req(&mut ws, "one", &[json!({"limit": 1})]).len(),
            all.len().min(1)
        );
    }
}

/// Property: an `Open` `NoReadChallenge` relay takes a kind 30078 `EVENT` with `OK true` as the first answer, no
/// `AUTH` frame before it; with `serve` a second, anonymous connection gets the event by `ids` and by its address,
/// without `serve` an `EOSE` with no event for both filters. Source of truth: the event signed here and its NIP-01
/// address; a `#d` of another value matches nothing.
#[test]
fn no_read_challenge_open() {
    let rt = runtime();
    let handle = no_read_challenge(&rt);
    let (e, address) = probe_event(6);
    for (relay, serve) in [(0, true), (1, false)] {
        let mut writer = connect_at(handle.addr(relay), "/");
        assert_eq!(write(&mut writer, &e), (true, String::new()));
        let mut reader = connect_at(handle.addr(relay), "/");
        let want = if serve { vec![e.id] } else { Vec::new() };
        assert_eq!(req(&mut reader, "id", &[ids_filter(&[&e])]), want);
        assert_eq!(
            req(&mut reader, "addr", std::slice::from_ref(&address)),
            want
        );
        let mut other = address.clone();
        other["#d"] = json!(["other"]);
        assert!(req(&mut reader, "other", &[other]).is_empty());
    }
}

/// Property: an `AfterAuth` `NoReadChallenge` relay sends one `AUTH` challenge with the first `EVENT` and then
/// `OK false` `auth-required:`; an AUTH event for another challenge gets `OK false` and the `EVENT` stays refused
/// with no second challenge; after a valid AUTH by its author the same `EVENT` gets `OK true`; a second connection
/// gets an `EOSE` with no event by `ids` and by address and no `AUTH` frame. Source of truth: the events signed here
/// and the NIP-42 answers of the Design of the mode.
#[test]
fn no_read_challenge_after_auth() {
    let rt = runtime();
    let handle = no_read_challenge(&rt);
    let (e, address) = probe_event(7);
    let mut ws = connect_at(handle.addr(2), "/");
    send(&mut ws, &json!(["EVENT", event_json(&e)]));
    let c = challenge(&mut ws);
    let ok = recv(&mut ws);
    assert_eq!((&ok[0], &ok[2]), (&json!("OK"), &json!(false)), "{ok}");
    assert!(
        ok[3].as_str().unwrap().starts_with("auth-required:"),
        "{ok}"
    );

    let wrong = sign(
        7,
        fixtures::SYNTHETIC_BASE,
        22242,
        &[&["relay", "ws://replay"], &["challenge", "another"]],
        "",
    );
    send(&mut ws, &json!(["AUTH", event_json(&wrong)]));
    let ok = recv(&mut ws);
    assert_eq!((&ok[0], &ok[2]), (&json!("OK"), &json!(false)), "{ok}");
    let (accepted, text) = write(&mut ws, &e);
    assert!(!accepted && text.starts_with("auth-required:"), "{text}");

    authenticate(&mut ws, 7, &c);
    assert_eq!(write(&mut ws, &e), (true, String::new()));
    let mut reader = connect_at(handle.addr(2), "/");
    assert!(req(&mut reader, "id", &[ids_filter(&[&e])]).is_empty());
    assert!(req(&mut reader, "addr", &[address]).is_empty());
}

/// Property: a normal relay takes a valid write and serves it, by `ids` and live to an open subscription; the same
/// event again is `duplicate:`; an ephemeral event goes live and is not stored; a replaceable event keeps only its
/// newest version; a wrong signature gets `OK false` with `invalid:`. Source of truth: the NIP-01 rules applied
/// here to events signed here.
#[test]
fn event_writes_follow_nip01() {
    let rt = runtime();
    let handle = rt
        .block_on(Server::spawn(config(
            fixtures::synthetic(5),
            1,
            Rate::off(),
        )))
        .unwrap();
    let at = fixtures::SYNTHETIC_BASE + 9_000;
    let note = sign(5, at, 1, &[], "note");
    let ephemeral = sign(5, at, 20_001, &[], "now");
    let (meta, meta_newer) = (sign(5, at, 0, &[], "{}"), sign(5, at + 1, 0, &[], "{}"));
    let mut reader = connect_at(handle.addr(0), "/");
    assert!(req(&mut reader, "live", &[json!({"since": at})]).is_empty());
    let mut ws = connect_at(handle.addr(0), "/");
    for e in [&note, &ephemeral, &meta_newer] {
        assert_eq!(write(&mut ws, e), (true, String::new()));
        let (sub, live) = event_of(&recv(&mut reader)).unwrap();
        assert_eq!((sub.as_str(), live.id), ("live", e.id));
    }
    for e in [&note, &meta] {
        let (accepted, text) = write(&mut ws, e);
        assert!(accepted && text.starts_with("duplicate:"), "{text}");
    }
    let mut forged = note.clone();
    forged.content = "changed".to_owned();
    forged.id = forged.computed_id();
    let (accepted, text) = write(&mut ws, &forged);
    assert!(!accepted && text.starts_with("invalid:"), "{text}");
    let asked = ids_filter(&[&note, &ephemeral, &meta, &meta_newer, &forged]);
    let mut got = req(&mut ws, "r", &[asked]);
    got.sort_unstable();
    assert_eq!(got, sorted(vec![note.id, meta_newer.id]));
}

/// Property: a `Rebind` relay answers a NIP-11 GET with 302 to `http://10.0.0.5/`; the chain variant serves 4
/// redirects on its own listener, then the document; the counters hold the path and the `User-Agent` of every
/// HTTP request, the WebSocket upgrades included. Source of truth: the requests made here, in order.
#[test]
fn nip11_redirect() {
    let rt = runtime();
    let modes = vec![
        Hostile::Rebind(Redirect::To("http://10.0.0.5/".to_owned())),
        Hostile::Rebind(Redirect::Chain(4)),
    ];
    let handle = spawn_hostile(&rt, fixtures::synthetic(5), modes);
    let doc = json!({"name": "chain end"});
    handle.set_nip11(1, Some(doc.clone()));

    let answer = nip11_get(handle.addr(0), "/");
    assert_eq!(answer.status, 302);
    assert_eq!(answer.headers["location"], "http://10.0.0.5/");
    let mut ws = connect_at(handle.addr(0), "/ws");
    assert_eq!(req(&mut ws, "r", &[json!({"limit": 1})]).len(), 1);

    let prefix = format!("http://{}", handle.addr(1));
    let mut path = "/".to_owned();
    let mut paths = vec![path.clone()];
    let answer = loop {
        let answer = nip11_get(handle.addr(1), &path);
        if answer.status != 302 {
            break answer;
        }
        path = answer.headers["location"]
            .strip_prefix(&prefix)
            .unwrap()
            .to_owned();
        paths.push(path.clone());
    };
    assert_eq!(answer.document(), doc);
    assert_eq!(paths, ["/", "/hop/1", "/hop/2", "/hop/3", "/hop/4"]);

    let seen = |relay| -> Vec<(String, String)> {
        handle
            .counters(relay)
            .http
            .iter()
            .map(|r| (r.path.clone(), r.header("user-agent").unwrap().to_owned()))
            .collect()
    };
    let agent = |p: &str| (p.to_owned(), AGENT.to_owned());
    assert_eq!(seen(0), [agent("/"), agent("/ws")]);
    assert_eq!(seen(1), paths.iter().map(|p| agent(p)).collect::<Vec<_>>());
}

/// Property: an `EVENT` write gets the answer of the mode its connection opened with, not the mode of the relay at
/// the write: a socket opened before `set_hostile(WriteAuth)` still takes a kind 1 while a new one gets
/// `auth-required:`, and a socket opened under `KindAllowList` still gets `blocked:` for kind 30078 after
/// `set_hostile(None)` while a new one takes it. Source of truth: the events signed here and the order of the calls.
#[test]
fn write_mode_is_the_mode_of_the_connection() {
    let rt = runtime();
    let handle = rt
        .block_on(Server::spawn(config(Vec::new(), 1, Rate::off())))
        .unwrap();
    let at = fixtures::SYNTHETIC_BASE + 9_000;
    let mut before = connect_at(handle.addr(0), "/");
    handle
        .set_hostile(0, Some(Hostile::WriteAuth { challenge: false }))
        .unwrap();
    let mut after = connect_at(handle.addr(0), "/");
    let (accepted, text) = write(&mut after, &sign(5, at, 1, &[], "after"));
    assert!(!accepted && text.starts_with("auth-required:"), "{text}");
    assert_eq!(
        write(&mut before, &sign(5, at, 1, &[], "before")),
        (true, String::new())
    );

    handle.set_hostile(0, Some(Hostile::KindAllowList)).unwrap();
    let mut listed = connect_at(handle.addr(0), "/");
    handle.set_hostile(0, None).unwrap();
    let mut plain = connect_at(handle.addr(0), "/");
    let (accepted, text) = write(&mut listed, &sign(5, at, 30078, &[&["d", "a"]], "a"));
    assert!(!accepted && text.starts_with("blocked:"), "{text}");
    assert_eq!(
        write(&mut plain, &sign(5, at, 30078, &[&["d", "b"]], "b")),
        (true, String::new())
    );
}

/// Property: the `LimitConn` proxy counts every open TCP connection of one address, a NIP-11 GET too, until its
/// answer goes out: with one socket open a GET gets the document and leaves its place before the client can read
/// the answer, so a second socket still gets 101; with two open, a GET gets 503 without `Retry-After`, like the
/// third upgrade. The relay records each request that reached it with its path and `User-Agent`. Source of truth:
/// the order of the connections and nginx `limit_conn`, which answers 503.
#[test]
fn limit_conn_counts_nip11_gets() {
    let rt = runtime();
    let mode = Hostile::LimitConn {
        per_address: 2,
        over: Over::Http503,
    };
    let handle = spawn_hostile(&rt, fixtures::synthetic(5), vec![mode]);
    let doc = json!({"name": "limited"});
    handle.set_nip11(0, Some(doc.clone()));
    let addr = handle.addr(0);
    let mut first = connect_at(addr, "/");
    assert_eq!(nip11_get(addr, "/info").document(), doc);
    let mut second = connect_at(addr, "/");
    for ws in [&mut first, &mut second] {
        assert_eq!(req(ws, "all", &[json!({})]).len(), 5);
    }
    let over = nip11_get(addr, "/info");
    assert_eq!(over.status, 503);
    assert!(!over.headers.contains_key("retry-after"));
    let mut third = format!("ws://{addr}/").into_client_request().unwrap();
    third
        .headers_mut()
        .insert("user-agent", AGENT.parse().unwrap());
    match tungstenite::client(third, dial(addr)) {
        Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Http(r))) => {
            assert_eq!(r.status(), 503);
        }
        other => panic!("{:?}", other.map(|_| ())),
    }
    let http = handle.counters(0).http;
    let seen: Vec<(&str, Option<&str>)> = http
        .iter()
        .map(|r| (r.path.as_str(), r.header("user-agent")))
        .collect();
    let (ws, get) = (("/", Some(AGENT)), ("/info", Some(AGENT)));
    assert_eq!(seen, vec![ws, get, ws, get, ws]);
}

/// Property: a `LimitConn` relay gives the place of a closed socket back before its close frame goes out: a client
/// at the limit that closed one socket and read the close frame of the relay opens another at once, and both
/// sockets serve. Source of truth: the limit of the mode and the order of the connections.
#[test]
fn limit_conn_frees_the_place_of_a_closed_socket() {
    let rt = runtime();
    let mode = Hostile::LimitConn {
        per_address: 2,
        over: Over::Http503,
    };
    let handle = spawn_hostile(&rt, fixtures::synthetic(5), vec![mode]);
    let addr = handle.addr(0);
    let mut first = connect_at(addr, "/");
    let mut second = connect_at(addr, "/");
    first.close(None).unwrap();
    while !matches!(first.read().unwrap(), Message::Close(_)) {}
    let mut third = connect_at(addr, "/");
    for ws in [&mut second, &mut third] {
        assert_eq!(req(ws, "all", &[json!({})]).len(), 5);
    }
}

/// Property: `cut_all` closes both listeners of a `TwoPorts` relay and `restore_all` opens both again on the same
/// addresses, each serving the corpus; `set_hostile` takes `TwoPorts` only on a relay that has the second listener.
/// Source of truth: the corpus and the addresses read before the cut.
#[test]
fn two_ports_cut_and_back() {
    let rt = runtime();
    let corpus = fixtures::synthetic(8);
    let mut cfg = config(corpus.clone(), 1, Rate::off());
    cfg.hostile = vec![Hostile::TwoPorts(Pair::Same)];
    let handle = rt.block_on(Server::spawn(cfg)).unwrap();
    let ports = [handle.addr(1), handle.second_addr(1).unwrap()];
    rt.block_on(handle.cut_all());
    for addr in ports {
        let refused = TcpStream::connect(addr).unwrap_err();
        assert_eq!(
            refused.kind(),
            std::io::ErrorKind::ConnectionRefused,
            "{addr}"
        );
    }
    rt.block_on(handle.restore_all()).unwrap();
    assert_eq!(handle.second_addr(1), Some(ports[1]));
    for addr in ports {
        let mut ws = connect_at(addr, "/");
        assert_eq!(
            req(&mut ws, "all", &[json!({})]).len(),
            corpus.len(),
            "{addr}"
        );
    }

    let refused = handle
        .set_hostile(0, Some(Hostile::TwoPorts(Pair::Same)))
        .unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::InvalidInput);
    handle
        .set_hostile(1, Some(Hostile::TwoPorts(Pair::Split)))
        .unwrap();
}

/// Property: the served log names a relay on a shared listener by the URL the client dialled, with the path of the
/// request: the own path of a relay at an exact path, the path below the path of a relay. So the copies of two relays
/// on one port stay apart. Source of truth: `Handle::url` of each relay, the dialled URL and the corpus served.
#[test]
fn served_log_names_the_path() {
    let corpus = fixtures::synthetic(5);
    let path = log_path("replay-paths.log");
    let mut cfg = config(corpus.clone(), 2, Rate::off());
    cfg.served_log = Some(ServedLog::create(&path).unwrap());
    let rt = runtime();
    let ports = vec![vec![
        (At::Exact("/a".to_owned()), 0),
        (At::Below("/b".to_owned()), 1),
    ]];
    let handle = rt.block_on(Server::spawn_with_paths(cfg, ports)).unwrap();
    let mut a = connect(&handle, 0);
    assert_eq!(req(&mut a, "s", &[json!({})]).len(), corpus.len());
    // Once this answer is in, the lines of every earlier frame are written.
    assert!(req(&mut a, "sync", &[json!({"limit": 0})]).is_empty());
    let urls: HashSet<String> = served_lines(&path).into_iter().map(|l| l.0).collect();
    assert_eq!(urls, HashSet::from([handle.url(0)]));
    assert!(handle.url(0).ends_with("/a") && handle.url(1).ends_with("/b"));

    let mut b = connect_at(handle.addr(1), "/b/bb-0123456789abcdef");
    assert_eq!(req(&mut b, "s", &[json!({})]).len(), corpus.len());
    assert!(req(&mut b, "sync", &[json!({"limit": 0})]).is_empty());
    let below = format!("ws://{}/b/bb-0123456789abcdef", handle.addr(1));
    let lines = served_lines(&path);
    let urls: HashSet<String> = lines.iter().map(|l| l.0.clone()).collect();
    assert_eq!(urls, HashSet::from([handle.url(0), below.clone()]));
    assert_eq!(lines.iter().filter(|l| l.0 == below).count(), corpus.len());
}

/// The loopback address of `spawn_on_*`: not 127.0.0.1, where the engines of the gate are.
const OTHER_LOOPBACK: std::net::Ipv4Addr = std::net::Ipv4Addr::new(127, 0, 0, 2);

/// Fresh networks a `spawn_on_*` test tries before it fails.
const ATTEMPTS: usize = 5;

/// Whether port `port` of 127.0.0.1 is free: a bind there fails while anything listens on 127.0.0.1 or 0.0.0.0 at
/// that port, so a relay of ours there is seen. A false is ambiguous: other tests run in parallel and hold ephemeral
/// ports of 127.0.0.1. The check sends no byte, so it never changes the counters of a relay of another test.
fn free_on_localhost(port: u16) -> bool {
    match std::net::TcpListener::bind(("127.0.0.1", port)) {
        Ok(_) => true,
        Err(e) => {
            assert_eq!(e.kind(), std::io::ErrorKind::AddrInUse, "127.0.0.1:{port}");
            false
        }
    }
}

/// Runs `attempt` until it returns true, at most `ATTEMPTS` times, and returns the number of runs. Each run spawns a
/// fresh network, so its ports are new: a port of 127.0.0.1 that a stranger holds by chance does not come back on
/// each run, but a relay of ours that listens on 127.0.0.1 or 0.0.0.0 makes every run return false.
fn on_free_ports(mut attempt: impl FnMut() -> bool) -> usize {
    (1..=ATTEMPTS)
        .find(|_| attempt())
        .unwrap_or_else(|| panic!("a port of 127.0.0.1 was in use in each of {ATTEMPTS} networks"))
}

/// Property: relays started on 127.0.0.2 answer a WebSocket upgrade there; no relay listens on their port of
/// 127.0.0.1 or 0.0.0.0; `Handle::addr` and `Handle::urls` name 127.0.0.2; an address that is not loopback is
/// refused. Source of truth: the address given to `spawn_on`, the corpus, and a bind on 127.0.0.1.
#[test]
fn spawn_on_binds_the_address() {
    let rt = runtime();
    let corpus = fixtures::synthetic(6);
    on_free_ports(|| {
        let handle = rt
            .block_on(Server::spawn_on(
                OTHER_LOOPBACK,
                config(corpus.clone(), 2, Rate::off()),
            ))
            .unwrap();
        (0..2).all(|relay| {
            let addr = handle.addr(relay);
            assert_eq!(addr.ip(), OTHER_LOOPBACK);
            assert_eq!(handle.urls()[relay], format!("ws://{addr}"));
            let mut ws = connect(&handle, relay);
            assert_eq!(req(&mut ws, "all", &[json!({})]).len(), corpus.len());
            free_on_localhost(addr.port())
        })
    });

    for ip in [
        std::net::Ipv4Addr::UNSPECIFIED,
        std::net::Ipv4Addr::new(10, 0, 0, 1),
    ] {
        let refused = rt
            .block_on(Server::spawn_on(ip, config(Vec::new(), 1, Rate::off())))
            .err()
            .unwrap();
        assert_eq!(refused.kind(), std::io::ErrorKind::InvalidInput, "{ip}");
    }
}

/// Property: on 127.0.0.2 every listener of the network is there: the shared port of a `Paths` network, both
/// listeners of `TwoPorts`, and each relay after `Handle::restart` and `restore_all`; each serves the corpus, and no
/// relay listens on its port of 127.0.0.1 or 0.0.0.0. Source of truth: the address given to `spawn_with_paths_on`,
/// the corpus, and a bind on 127.0.0.1.
#[test]
fn spawn_on_every_listener() {
    let rt = runtime();
    let corpus = fixtures::synthetic(6);
    let check = |handle: &Handle| {
        assert_eq!(handle.url(0), format!("ws://{}/a", handle.addr(0)));
        let listeners = [
            (handle.addr(0), "/a"),
            (handle.addr(1), "/"),
            (handle.addr(2), "/"),
            (handle.second_addr(2).unwrap(), "/"),
        ];
        listeners.into_iter().all(|(addr, path)| {
            assert_eq!(addr.ip(), OTHER_LOOPBACK, "{addr}{path}");
            let mut ws = connect_at(addr, path);
            assert_eq!(req(&mut ws, "all", &[json!({})]).len(), corpus.len());
            free_on_localhost(addr.port())
        })
    };
    on_free_ports(|| {
        let mut cfg = config(corpus.clone(), 2, Rate::off());
        cfg.hostile = vec![Hostile::TwoPorts(Pair::Same)];
        let ports = vec![vec![(At::Exact("/a".to_owned()), 0)]];
        let handle = rt
            .block_on(Server::spawn_with_paths_on(OTHER_LOOPBACK, cfg, ports))
            .unwrap();
        if !check(&handle) {
            return false;
        }
        let before = handle.addr(1);
        rt.block_on(handle.kill(1));
        rt.block_on(handle.restart(1)).unwrap();
        assert_eq!(handle.addr(1), before);
        if !check(&handle) {
            return false;
        }
        rt.block_on(handle.cut_all());
        rt.block_on(handle.restore_all()).unwrap();
        check(&handle)
    });
}

/// Property: `free_on_localhost` is false while a listener holds the port on 127.0.0.1 or on 0.0.0.0, and
/// `on_free_ports` passes when such a stranger is there only in the first run, as a test beside it can be. Source of
/// truth: the listeners of this test and the count of runs.
#[test]
fn on_free_ports_retries_a_stranger() {
    for ip in [
        std::net::Ipv4Addr::LOCALHOST,
        std::net::Ipv4Addr::UNSPECIFIED,
    ] {
        let stranger = std::net::TcpListener::bind((ip, 0)).unwrap();
        assert!(
            !free_on_localhost(stranger.local_addr().unwrap().port()),
            "{ip}"
        );
    }
    let mut runs = 0;
    let used = on_free_ports(|| {
        runs += 1;
        if runs > 1 {
            return true;
        }
        let stranger = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        free_on_localhost(stranger.local_addr().unwrap().port())
    });
    assert_eq!(used, 2);
}

/// Sends a ping and returns the text messages before its pong. The relay answers in the order it reads, so the pong
/// comes after every frame that a message sent before the ping caused, and after the served-log lines of each one.
fn until_pong(ws: &mut Ws, payload: u8) -> Vec<Value> {
    ws.send(Message::Ping(vec![payload].into())).unwrap();
    let mut got = Vec::new();
    loop {
        match ws.read().unwrap() {
            Message::Text(text) => got.push(serde_json::from_str(text.as_str()).unwrap()),
            Message::Pong(p) if p.as_ref() == [payload] => return got,
            _ => {}
        }
    }
}

/// The subscription and the id of each message, each one an `EVENT`.
fn copies(msgs: &[Value]) -> Vec<(String, EventId)> {
    msgs.iter()
        .map(|m| {
            let (sub, e) = event_of(m).unwrap_or_else(|| panic!("not EVENT: {m}"));
            (sub, e.id)
        })
        .collect()
}

/// A `NoEose` relay that holds `stored`, after no normal relay.
fn no_eose(rt: &tokio::runtime::Runtime, stored: &[Event], log: Option<ServedLog>) -> Handle {
    let mut cfg = config(stored.to_vec(), 0, Rate::off());
    cfg.hostile = vec![Hostile::NoEose];
    cfg.served_log = log;
    rt.block_on(Server::spawn(cfg)).unwrap()
}

/// The ids of the `n` newest events, in NIP-01 order: newest first, the lowest id first within one second.
fn newest(events: &[Event], n: usize) -> Vec<EventId> {
    let mut all: Vec<&Event> = events.iter().collect();
    all.sort_by_key(|e| (std::cmp::Reverse(e.created_at), e.id));
    all.iter().take(n).map(|e| e.id).collect()
}

/// Property: a `NoEose` relay answers a `REQ` with `limit` 2 with the 2 newest of its 3 stored events and no
/// `EOSE`, and the subscription then gets each published event once, in the order published. Source of truth: the
/// NIP-01 order of the stored events, computed here, the events published here, and the pong after each step: a
/// pong comes after every frame that the earlier messages caused, so an `EOSE` or a second copy would come before it.
#[test]
fn no_eose_sends_stored_then_live() {
    let all = fixtures::synthetic(6);
    let (stored, later) = all.split_at(3);
    let rt = runtime();
    let handle = no_eose(&rt, stored, None);
    let mut ws = connect(&handle, 0);
    send(&mut ws, &json!(["REQ", "n", {"limit": 2}]));
    let first = until_pong(&mut ws, 1);
    let n = |ids: Vec<EventId>| {
        ids.into_iter()
            .map(|id| ("n".to_owned(), id))
            .collect::<Vec<_>>()
    };
    assert_eq!(copies(&first), n(newest(stored, 2)));

    for e in later {
        handle.publish(0, e.clone());
    }
    let live = until_pong(&mut ws, 2);
    assert_eq!(copies(&live), n(later.iter().map(|e| e.id).collect()));

    let counters = handle.counters(0);
    assert_eq!(counters.eoses, 0);
    assert_eq!(counters.reqs.len(), 1);
    assert_eq!(counters.reqs[0].sub, "n");
    assert_eq!(counters.reqs[0].filters[0].limit, Some(2));
}

/// Property: on a relay set to `NoEose` at run time, a `REQ` with `limit` 0 gets no stored event and each published
/// event; after its `CLOSE` a published event no longer goes to it, while a second subscription of the socket gets
/// it. Source of truth: the events published here and the pong after each step.
#[test]
fn no_eose_limit_zero_gets_live_only() {
    let all = fixtures::synthetic(6);
    let (stored, later) = all.split_at(3);
    let rt = runtime();
    let handle = rt
        .block_on(Server::spawn(config(stored.to_vec(), 1, Rate::off())))
        .unwrap();
    handle.set_hostile(0, Some(Hostile::NoEose)).unwrap();
    let mut ws = connect(&handle, 0);
    send(&mut ws, &json!(["REQ", "z", {"limit": 0}]));
    assert!(until_pong(&mut ws, 1).is_empty());
    handle.publish(0, later[0].clone());
    handle.publish(0, later[1].clone());
    let live = until_pong(&mut ws, 2);
    assert_eq!(
        copies(&live),
        [("z".to_owned(), later[0].id), ("z".to_owned(), later[1].id)]
    );

    send(&mut ws, &json!(["CLOSE", "z"]));
    send(
        &mut ws,
        &json!(["REQ", "other", {"ids": [hex(&later[2].id.0)], "limit": 0}]),
    );
    assert!(until_pong(&mut ws, 3).is_empty());
    handle.publish(0, later[2].clone());
    assert_eq!(
        copies(&until_pong(&mut ws, 4)),
        [("other".to_owned(), later[2].id)]
    );
    let counters = handle.counters(0);
    assert_eq!((counters.eoses, counters.closes), (0, 1));
}

/// Property: a `NoEoseOf` relay sends no `EOSE` to the subscriptions whose id starts with its `sub`, and one to each
/// other; both get their stored event. Source of truth: the event published here and the pong after each step.
#[test]
fn no_eose_of_one_subscription() {
    let stored = fixtures::synthetic(1);
    let rt = runtime();
    let mut cfg = config(stored.clone(), 0, Rate::off());
    cfg.hostile = vec![Hostile::NoEoseOf { sub: "gap" }];
    let handle = rt.block_on(Server::spawn(cfg)).unwrap();
    let mut ws = connect(&handle, 0);
    for (n, sub, eose) in [(1, "gap", false), (2, "live", true), (3, "gap-1", false)] {
        send(&mut ws, &json!(["REQ", sub, {"limit": 1}]));
        let mut answer = until_pong(&mut ws, n);
        if eose {
            assert_eq!(answer.pop(), Some(json!(["EOSE", sub])));
        }
        assert_eq!(copies(&answer), [(sub.to_owned(), stored[0].id)]);
    }
}

/// Property: the served log of a `NoEose` relay has one line per copy sent: the stored answer with method `req`, the
/// published events with method `live`, and no other line. Source of truth: the copies the client read, each
/// classified by whether the test published it, and the pong after them, which comes after their log lines.
#[test]
fn no_eose_in_the_served_log() {
    let all = fixtures::synthetic(6);
    let (stored, later) = all.split_at(3);
    let path = log_path("replay-no-eose.log");
    let rt = runtime();
    let handle = no_eose(&rt, stored, Some(ServedLog::create(&path).unwrap()));
    let url = handle.url(0);
    let mut ws = connect(&handle, 0);
    send(&mut ws, &json!(["REQ", "n", {"limit": 2}]));
    let mut got = copies(&until_pong(&mut ws, 1));
    for e in later {
        handle.publish(0, e.clone());
    }
    got.extend(copies(&until_pong(&mut ws, 2)));
    assert_eq!(got.len(), 5);

    let published: HashSet<EventId> = later.iter().map(|e| e.id).collect();
    let mut want: Vec<Line> = got
        .into_iter()
        .map(|(_, id)| {
            let method = if published.contains(&id) {
                "live"
            } else {
                "req"
            };
            (url.clone(), id, method.to_owned())
        })
        .collect();
    let mut lines = served_lines(&path);
    lines.sort();
    want.sort();
    assert_eq!(lines, want);
    assert_eq!(handle.counters(0).served_log_failures, 0);
}

/// `bigbrotr-replay serve` (docs/spec/code.md#replay-serve).
mod serve {
    use bigbrotr_replay::serve::{Args, start};

    use super::*;

    /// A file `name` with a line for each of `lines`.
    fn file(name: &str, lines: &[Vec<u8>]) -> std::path::PathBuf {
        let path = log_path(name);
        std::fs::write(&path, lines.join(&b'\n')).unwrap();
        path
    }

    /// Property: each relay of a file of events gives every one of them to a paged `REQ`, to a NIP-77 session, to
    /// `COUNT` and to a subscription that stays open, and the served log lists each copy that left. Source of truth:
    /// the events signed here, and the messages that the client reads.
    #[test]
    fn events_file() {
        let events = fixtures::synthetic(3);
        let served_log = log_path("replay-serve-events.log");
        let args = Args {
            events: file(
                "replay-serve-events.jsonl",
                &events.iter().map(Event::to_json).collect::<Vec<_>>(),
            ),
            relays: 2,
            listen: (std::net::Ipv4Addr::LOCALHOST, 0).into(),
            served_log: Some(served_log.clone()),
        };
        let rt = runtime();
        let handle = rt.block_on(start(&args)).unwrap();
        let all = sorted(events.iter().map(|e| e.id).collect());
        let oldest_of_two = events.iter().map(|e| e.created_at).max().unwrap() - 1;
        let mut want = Vec::new();
        for relay in 0..2 {
            let url = handle.url(relay);
            assert_eq!(url, format!("ws://{}/r{relay}", handle.addr(0)));
            let mut ws = connect(&handle, relay);
            let mut page = req(&mut ws, "page", &[json!({"limit": 2})]);
            page.extend(req(
                &mut ws,
                "next",
                &[json!({"until": oldest_of_two - 1, "limit": 2})],
            ));
            assert_eq!(sorted(page), all);
            assert_eq!(sorted(req(&mut ws, "stays", &[json!({})])), all);
            assert_eq!(
                sorted(reconcile(&mut ws, "neg", &json!({}), &[]).unwrap().need),
                all
            );
            // Its answer comes after the log lines of each frame before it.
            send(&mut ws, &json!(["COUNT", "count", {}]));
            assert_eq!(recv(&mut ws)[2]["count"], 3);
            for method in ["req", "req", "neg"] {
                want.extend(all.iter().map(|id| (url.clone(), *id, method.to_owned())));
            }
        }
        let mut got = served_lines(&served_log);
        got.sort();
        want.sort();
        assert_eq!(got, want);
    }

    /// Property: a line that is no event, or whose event has another signature, ends the command with exit 2 and the
    /// number of the line, and no relay starts. Source of truth: the lines made here.
    #[test]
    fn bad_line() {
        let events = fixtures::synthetic(2);
        let mut other = events[1].clone();
        other.sig = events[0].sig;
        for (name, line, why) in [
            ("sig", other.to_json(), "bad_sig"),
            ("text", b"no event".to_vec(), "bad_json"),
        ] {
            let lines = [events[0].to_json(), line];
            let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr-replay"))
                .args(["serve", "--listen", "127.0.0.1:0", "--events"])
                .arg(file(&format!("replay-serve-{name}.jsonl"), &lines))
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(2));
            let said = String::from_utf8(out.stderr).unwrap();
            assert!(said.ends_with(&format!(", line 2: {why}\n")), "{said}");
            assert_eq!(said.lines().count(), 1, "{said}");
        }
    }
}
