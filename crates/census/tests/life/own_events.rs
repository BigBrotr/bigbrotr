//! The own events of NIP-66 on the engines of compose.yaml (docs/spec/nip66.md#own-events, #enable): the rounds of the
//! census sign them from its stored rows, and the deliverer sends them to replay relays, which verify each event that
//! they take. The rows are read with SQL and the events from what the relays received. Two clocks that the test moves:
//! that of the rounds, and one of the deliverer.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::time::Duration;

use bigbrotr_census::cycle::SLICE_MS;
use bigbrotr_census::nip66::{Limits, Publish};
use bigbrotr_census::own::{self, Route};
use bigbrotr_core::sign::{Signer, Template};
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::{Event, Kind, PubKey};
use bigbrotr_replay::{Handle, Server};
use bigbrotr_store::Store;
use bigbrotr_store::pg::rows::own_events::Publication::{self, Nip66, Nip85};
use bigbrotr_store::pg::rows::own_events::{self, OwnEvent};
use bigbrotr_store::testkit::Manual;
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use crate::cycle::{replay, url};
use crate::world::*;

/// The key of the publication in these tests, and that of the write probe.
const KEY: u8 = 7;
const SEND_LIFE_S: i64 = 28_800;

fn signer(key: u8) -> Signer {
    Signer::from_secret([key; 32]).unwrap()
}

fn key(key: u8) -> PubKey {
    signer(key).public_key()
}

/// Relay `i` of `net` as a publish relay with the host name `host`.
fn publish_relay(w: &World, net: &Handle, i: usize, host: &str) -> RelayUrl {
    w.hosts.set(host, vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    canonical(&url(net, i, host)).unwrap()
}

fn settings(relays: &[&RelayUrl]) -> Publish {
    Publish {
        relays: relays
            .iter()
            .map(|r| ((*r).clone(), Limits::default()))
            .collect(),
        ..Publish::default()
    }
}

/// The deliverer of the events of `publications` to `relays`, as a run of its own on `clock`.
async fn deliver(
    w: &World,
    clock: &Manual,
    publications: &[Publication],
    relays: &[&RelayUrl],
) -> JoinHandle<()> {
    let net = w.dialer().await;
    let store = w.db.store_as("census").await;
    let clock = clock.clone();
    let routes: Vec<Route> = publications
        .iter()
        .map(|publication| Route {
            publication: *publication,
            relays: relays.iter().map(|r| (*r).clone()).collect(),
        })
        .collect();
    tokio::spawn(async move { own::deliver(&net, &store, &clock, &routes).await })
}

/// An event of `KEY` for the address `kind:d` created at `created_s`, put with its sends to `relays` as the census puts
/// it. Its bytes.
async fn put(store: &Store, kind: u16, d: &str, created_s: i64, relays: &[&RelayUrl]) -> Vec<u8> {
    let template = Template {
        created_at: created_s.cast_unsigned(),
        kind: Kind(kind),
        tags: vec![vec!["d".to_owned(), d.to_owned()]],
        content: String::new(),
    };
    let life = (kind == 30_166).then_some(SEND_LIFE_S);
    let event = own::signed(Nip66, &signer(KEY), template, format!("{kind}:{d}"), life);
    let relays: Vec<String> = relays.iter().map(|r| r.as_str().to_owned()).collect();
    assert!(store.put_own_event(&event, &relays).await.unwrap());
    event.event
}

/// The stored events of `key` by address.
async fn stored(w: &World, of: PubKey) -> BTreeMap<String, Event> {
    let rows =
        w.db.postgres()
            .query(
                "SELECT addr, event FROM own_events WHERE pubkey = $1",
                &[&&of.0[..]],
            )
            .await
            .unwrap();
    rows.iter()
        .map(|r| {
            let event = bigbrotr_core::parse(r.get(1)).unwrap().event;
            assert_eq!(event.pubkey, of);
            (r.get(0), event)
        })
        .collect()
}

/// (attempts, answer, sent) of each send, by address then relay.
async fn sends(w: &World) -> Vec<(i16, Option<String>, bool)> {
    w.db.postgres()
        .query(
            "SELECT s.attempts, s.answer, s.sent_at IS NOT NULL FROM own_event_send s JOIN own_events e ON e.id = s.event \
             ORDER BY e.addr, s.relay_url",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

/// Waits until `done`; the hang guard fails the test.
async fn until(what: &str, done: impl AsyncFn() -> bool) {
    let first = Instant::now();
    while !done().await {
        assert!(first.elapsed() < DEADLINE, "never: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Waits until the one line of the deliverer rests until `at`.
async fn rests_until(clock: &Manual, at: i64) {
    let mut asked = clock.deadline();
    let rests = tokio::time::timeout(DEADLINE, asked.wait_for(|d| *d == Some(at))).await;
    assert!(
        rests.is_ok(),
        "the line does not rest until {at}: {:?}",
        *clock.deadline().borrow()
    );
}

/// The connections and the events that a relay of `plays` got.
#[derive(Default)]
struct Heard {
    connections: AtomicUsize,
    events: AtomicUsize,
}

/// A publish relay with the host name `host` that the test plays: `answer` gives the `OK` of the event with this number
/// over all its connections, from 0 on, and this `created_at`; `None`: it says nothing.
async fn plays(
    w: &World,
    host: &str,
    answer: fn(usize, i64) -> Option<(bool, &'static str)>,
) -> (RelayUrl, Arc<Heard>) {
    w.hosts.set(host, vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let heard = Arc::new(Heard::default());
    let counts = Arc::clone(&heard);
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            counts.connections.fetch_add(1, SeqCst);
            let counts = Arc::clone(&counts);
            tokio::spawn(async move {
                while let Some(Ok(Message::Text(text))) = ws.next().await {
                    let event: serde_json::Value = serde_json::from_str(&text).unwrap();
                    let made = event[1]["created_at"].as_i64().unwrap();
                    let said = answer(counts.events.fetch_add(1, SeqCst), made);
                    if let Some((accepted, message)) = said {
                        let ok = serde_json::json!(["OK", event[1]["id"], accepted, message]);
                        ws.send(Message::text(ok.to_string())).await.unwrap();
                    }
                }
            });
        }
    });
    let url = canonical(&format!("ws://{host}:{port}")).unwrap();
    (url, heard)
}

fn received(net: &Handle, relay: usize) -> Vec<Vec<u8>> {
    net.counters(relay)
        .events
        .iter()
        .map(Event::to_json)
        .collect()
}

/// 12 relays of `net` from the one with the number `from` on, each on a host of its own, registered now: each answers a
/// NIP-11 `GET` with a time that is `off_s` behind the clock of the census.
async fn hosts_behind(w: &World, net: &Handle, from: usize, off_s: i64) {
    say_behind(w, net, from, off_s);
    for i in from..from + 12 {
        net.set_nip11(i, Some(serde_json::json!({"supported_nips": [1]})));
        w.relay(&url(net, i, &format!("h{i}.test")), 0, T0 - MIN)
            .await;
    }
}

/// The 12 hosts from `from` on say from now on a time `off_s` behind the clock of the test.
fn say_behind(w: &World, net: &Handle, from: usize, off_s: i64) {
    for i in from..from + 12 {
        let clock = w.clock.clone();
        let says = move || (clock.now() / 1_000 - off_s).cast_unsigned();
        net.set_date(i, Some(Arc::new(says)));
    }
}

// Property: while the hosts that the census asks say that its clock is 61 s ahead, no own event is signed, and the
// `rounds` rows hold the offset; an event signed before still goes out. At 60 s the next judged round signs what says no
// time of a check, and each 30166 comes with the next check of its relay.
// Source of truth: docs/spec/nip66.md#enable ("The clock"), docs/spec/census.md#clock; the times that the replay relays
// say, the rows read with SQL.
#[tokio::test]
async fn no_signing_when_off() {
    let mut w = World::new().await;
    let net = Server::spawn(replay(25, Vec::new())).await.unwrap();
    let out = publish_relay(&w, &net, 24, "out.test");
    hosts_behind(&w, &net, 0, 61).await;
    w.publish = Some((KEY, settings(&[&out])));
    w.start().await;
    w.judge(T0 + SLICE_MS).await;
    assert!(stored(&w, key(KEY)).await.is_empty(), "the clock is off");

    let store = w.db.store_as("census").await;
    let before = put(&store, 30_166, "wss://before.example/", T0 / 1_000, &[&out]).await;
    let sent = deliver(&w, &Manual::new(w.clock.now()), &[Nip66], &[&out]).await;
    until("the event of before is out", async || {
        received(&net, 24) == [before.clone()]
    })
    .await;
    sent.abort();

    hosts_behind(&w, &net, 12, 60).await;
    w.judge(T0 + 2 * SLICE_MS).await;
    w.judge(T0 + 3 * SLICE_MS).await;
    let signed = stored(&w, key(KEY)).await;
    for addr in ["0:", "10002:", "10166:"] {
        assert!(signed.contains_key(addr), "{addr}");
    }
    assert_eq!(reports(&w).await, []);
    // The next check of each relay is 30 min after the first ones.
    w.judge(T0 + 6 * SLICE_MS).await;
    w.judge(T0 + 7 * SLICE_MS).await;
    assert_eq!(reports(&w).await.len(), 24);
    let offsets: Vec<Option<i64>> =
        w.db.clickhouse()
            .query("SELECT clock_offset_s FROM rounds ORDER BY round")
            .fetch_all()
            .await
            .unwrap();
    assert_eq!(offsets, [61, 61, 60, 60, 60].map(Some));
    w.stop().await;
}

/// The 30166 of `key(KEY)` as they are stored: the host of the relay and the `created_at` of each.
async fn reports(w: &World) -> Vec<(String, i64)> {
    let signed = stored(w, key(KEY)).await;
    let reports = signed.iter().filter(|(a, _)| a.starts_with("30166:ws://h"));
    let host = |a: &str| {
        a["30166:ws://".len()..]
            .split('.')
            .next()
            .unwrap()
            .to_owned()
    };
    reports
        .map(|(a, e)| (host(a), e.created_at.cast_signed()))
        .collect()
}

// Property: 50 due events go to one relay on one connection, at most 10 in a second, the newest first; an event whose
// address a newer one took does not go out. Events of another publication and of a relay that the route does not name
// stay. Source of truth: docs/spec/nip66.md#own-events; the upgrades and the events that the replay relay
// counted; the least time of 50 sends at 10 a second.
#[tokio::test]
async fn ten_a_second() {
    let w = World::new().await;
    let net = Server::spawn(replay(2, Vec::new())).await.unwrap();
    let out = publish_relay(&w, &net, 0, "out.test");
    let other = publish_relay(&w, &net, 1, "other.test");
    let store = w.db.store_as("census").await;
    let now = T0 / 1_000;
    put(&store, 30_166, "wss://r00/", now - 100, &[&out]).await;
    let mut want = Vec::new();
    for i in 0..50 {
        let d = format!("wss://r{i:02}/");
        want.push(put(&store, 30_166, &d, now - 50 + i, &[&out, &other]).await);
    }
    want.reverse();
    let clock = Manual::new(T0);
    let none = deliver(&w, &clock, &[Nip85], &[&out]).await;
    rests_until(&clock, T0 + 10_000).await;
    none.abort();
    assert_eq!(net.counters(0).upgrades.len(), 0);

    let first = Instant::now();
    let run = deliver(&w, &clock, &[Nip66], &[&out]).await;
    until("50 events are sent", async || {
        sends(&w).await.iter().filter(|s| s.2).count() == 50
    })
    .await;
    assert!(first.elapsed() >= Duration::from_millis(50 * 100));
    assert_eq!(received(&net, 0), want);
    // The connection stays open for the next events.
    clock.set(T0 + SLICE_MS);
    let last = put(&store, 0, "", now, &[&out]).await;
    clock.set(T0 + 2 * SLICE_MS);
    until("the next event is sent", async || {
        received(&net, 0).len() > 50
    })
    .await;
    assert_eq!(received(&net, 0)[50], last);
    assert_eq!(net.counters(0).upgrades.len(), 1);
    assert_eq!(net.counters(1).upgrades.len(), 0);
    run.abort();
}

// Property (`restore::no_send_until_on` and `own_events::enable_rule`): the rounds of a census without the publication
// leave the events of an earlier run and their sends as they are, sign none and connect to no publish relay.
// With the publication on again, the round of the next check of the relay signs a newer 30166 in the place of the
// restored one, and that is the event that goes out. Source of truth: docs/spec/deploy.md#restore,
// docs/spec/nip66.md#enable; the rows read with SQL and the events that the replay relay received.
#[tokio::test]
async fn no_send_until_on() {
    let mut w = World::new().await;
    let net = Server::spawn(replay(2, Vec::new())).await.unwrap();
    let up = w.relay(&url(&net, 0, "up.test"), 0, T0 - MIN).await;
    let out = publish_relay(&w, &net, 1, "out.test");
    let store = w.db.store_as("census").await;
    let d = format!("{}/", up.url);
    put(&store, 30_166, &d, T0 / 1_000 - 7_200, &[&out]).await;
    let restored = stored(&w, key(KEY)).await;

    w.start().await;
    w.judge(T0 + SLICE_MS).await;
    w.judge(T0 + 2 * SLICE_MS).await;
    w.stop().await;
    assert_eq!(w.health(&up).await, ("active".to_owned(), "up".to_owned()));
    assert_eq!(stored(&w, key(KEY)).await, restored);
    assert_eq!(sends(&w).await, [(0, None, false)]);
    assert_eq!(net.counters(1).upgrades.len(), 0);

    let now = T0 + 3 * SLICE_MS;
    let point = w.of.point(up.id, HOUR, now, now + HOUR).unwrap();
    let slice = point - point.rem_euclid(SLICE_MS);
    w.publish = Some((KEY, settings(&[&out])));
    w.clock.set(slice);
    w.start().await;
    w.judge(slice + SLICE_MS).await;
    let address = format!("30166:{d}");
    let newer = stored(&w, key(KEY)).await[&address].clone();
    assert!(newer.created_at > restored[&address].created_at);
    w.stop().await;
    let run = deliver(&w, &Manual::new(slice + SLICE_MS), &[Nip66], &[&out]).await;
    until("the four events are sent", async || {
        received(&net, 1).len() == 4
    })
    .await;
    let sent = received(&net, 1);
    assert!(sent.contains(&newer.to_json()));
    assert!(!sent.contains(&restored[&address].to_json()));
    run.abort();
}

/// `n` assertions of the ranking, one a second up to `last_s`, put with their sends to `relays` as maintain puts them.
/// Their bytes, the newest first.
async fn put_ranks(w: &World, n: i64, last_s: i64, relays: &[&RelayUrl]) -> Vec<Vec<u8>> {
    let events: Vec<OwnEvent> = (0..n)
        .map(|i| {
            let d = format!("{last_s}-{i:05}");
            let template = Template {
                created_at: (last_s - i).cast_unsigned(),
                kind: Kind(30_382),
                tags: vec![vec!["d".to_owned(), d.clone()]],
                content: String::new(),
            };
            own::signed(Nip85, &signer(9), template, format!("30382:{d}"), None)
        })
        .collect();
    let relays: Vec<String> = relays.iter().map(|r| r.as_str().to_owned()).collect();
    let put = own_events::put_all(w.db.postgres(), &events, &relays).await;
    assert_eq!(put.unwrap(), u64::try_from(events.len()).unwrap());
    events.into_iter().map(|e| e.event).collect()
}

// own_events::nip85_refusing_relay_bound. Property: after ten answers in a row that refuse, a relay gets one assertion
// in 30 minutes, so 48 in a day, while a report of the monitor goes out at its time on the same line; the first one that
// it takes ends that, and the others follow at once. An answer that asks to slow down is none of the ten: after it the
// steps of a send hold. Source of truth: `DECISIONS.md` ("A relay that refuses every NIP-85 own event"); the events that
// the relays of the test counted.
#[tokio::test]
async fn nip85_refusing_relay_bound() {
    let w = World::new().await;
    let store = w.db.store_as("census").await;
    let (out, heard) = plays(&w, "refuses.test", |n, made| match n {
        _ if made == T0 / 1_000 + 9 => Some((true, "")),
        0..20 => Some((false, "blocked: no ranks here")),
        _ => Some((true, "")),
    })
    .await;
    put_ranks(&w, 40, T0 / 1_000, &[&out]).await;
    let clock = Manual::new(T0);
    let run = deliver(&w, &clock, &[Nip66, Nip85], &[&out]).await;
    let events = || heard.events.load(SeqCst);
    rests_until(&clock, T0 + 10_000).await;
    // Some more can be on their way when the tenth answer comes.
    let first = events();
    assert!((10..15).contains(&first), "{first}");
    put(&store, 30_166, "wss://a/", T0 / 1_000 + 9, &[&out]).await;
    clock.set(T0 + 10_000);
    until("the report is sent", async || events() == first + 1).await;
    // Its answers to these are the last ones that refuse: the next one ends the bound.
    let left = 20 - first - 1;
    for n in 1..=left {
        let now = T0 + i64::try_from(n).unwrap() * 30 * MIN;
        clock.set(now - 10_000);
        rests_until(&clock, now).await;
        assert_eq!(events(), first + n, "a try before half hour {n}");
        clock.set(now);
        until(
            &format!("the try of half hour {n}, after {first}"),
            async || events() > first + n,
        )
        .await;
        rests_until(&clock, now + 10_000).await;
        assert_eq!(events(), first + n + 1, "half hour {n}");
    }
    clock.set(T0 + 24 * HOUR);
    until("the assertions are sent", async || {
        sends(&w).await.iter().all(|s| s.2)
    })
    .await;
    run.abort();

    let (slow, heard) = plays(&w, "slow.test", |n, _| match n {
        0..9 => Some((false, "blocked: not this one")),
        _ => Some((false, "rate-limited: later")),
    })
    .await;
    put_ranks(&w, 40, T0 / 1_000 + 100, &[&slow]).await;
    let clock = Manual::new(T0);
    let run = deliver(&w, &clock, &[Nip85], &[&slow]).await;
    let mut before = 9;
    for minute in [1, 5, 30] {
        rests_until(&clock, T0 + minute * MIN).await;
        let more = heard.events.load(SeqCst) - before;
        assert!((1..5).contains(&more), "minute {minute}: {more}");
        before += more;
        clock.set(T0 + minute * MIN);
    }
    run.abort();
}
