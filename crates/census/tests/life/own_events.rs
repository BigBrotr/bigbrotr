//! The own events of NIP-66 on the engines of compose.yaml (docs/spec/nip66.md#own-events, #enable): the rounds of the
//! census sign them from its stored rows, and the deliverer sends them to replay relays, which verify each event that
//! they take. The rows are read with SQL and the events from what the relays received. Two clocks that the test moves:
//! that of the rounds, and one of the deliverer.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use bigbrotr_census::canary::Canary;
use bigbrotr_census::cycle::{self, SLICE_MS};
use bigbrotr_census::discover::Options;
use bigbrotr_census::nip66::{Limits, Publish};
use bigbrotr_census::own::{self, Monitor, Route};
use bigbrotr_census::places::{Places, Vantage};
use bigbrotr_core::sign::{Signer, Template};
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::{Event, Kind, PubKey};
use bigbrotr_replay::{Handle, Hostile, Server};
use bigbrotr_store::Store;
use bigbrotr_store::testkit::Manual;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::cycle::{replay, rounds, url};
use crate::world::*;

/// The key of the publication in these tests, and that of the write probe.
const KEY: u8 = 7;
const PROBE: u8 = 8;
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
        relays: relays.iter().map(|r| ((*r).clone(), Limits::default())).collect(),
        geohash_precision: 4,
        ..Publish::default()
    }
}

/// The deliverer of the events of `keys` to `relays`, as a run of its own on `clock`.
async fn deliver(w: &World, clock: &Manual, keys: &[u8], relays: &[&RelayUrl]) -> JoinHandle<()> {
    let net = w.dialer().await;
    let store = w.db.store_as("census").await;
    let clock = clock.clone();
    let routes = [Route {
        keys: keys.iter().map(|k| key(*k)).collect(),
        relays: relays.iter().map(|r| (*r).clone()).collect(),
    }];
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
    let event = own::signed(&signer(KEY), template, format!("{kind}:{d}"), life);
    let relays: Vec<String> = relays.iter().map(|r| r.as_str().to_owned()).collect();
    assert!(store.put_own_event(&event, &relays).await.unwrap());
    event.event
}

/// The stored events of `key` by address.
async fn stored(w: &World, of: PubKey) -> BTreeMap<String, Event> {
    let rows = w
        .db
        .postgres()
        .query("SELECT addr, event FROM own_events WHERE pubkey = $1", &[&&of.0[..]])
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
    assert!(rests.is_ok(), "the line does not rest until {at}: {:?}", *clock.deadline().borrow());
}

fn received(net: &Handle, relay: usize) -> Vec<Vec<u8>> {
    net.counters(relay).events.iter().map(Event::to_json).collect()
}

// Property: a judged round signs one 30166 of the relay that is up, from the rows that the census stored, with the 10166,
// the kind 10002 and the kind 0 of the key, each at its address with a send to the publish relay; a later round of the
// hour and a census that starts again sign none of them again; the next hour gives a newer 30166 in the place of the
// older one, whose send goes with it. An event that says something new takes the place of the old one alone. The probe
// key signs its kind 0 and nothing else. Source of truth: docs/spec/nip66.md#own-events ("One event per address"),
// #cadence, #announcement, #monitor-identity; the document that the replay relay serves; the rows read with SQL.
#[tokio::test]
async fn one_per_address() {
    let mut w = World::new().await;
    let net = Server::spawn(replay(2, Vec::new())).await.unwrap();
    net.set_nip11(0, Some(serde_json::json!({"supported_nips": [1, 77], "name": "up"})));
    let up = w.relay(&url(&net, 0, "up.test"), 0, T0 - MIN).await;
    let out = publish_relay(&w, &net, 1, "out.test");
    w.publish = Some((KEY, settings(&[&out])));
    w.probe = Some(PROBE);
    w.start().await;
    assert!(stored(&w, key(KEY)).await.is_empty(), "nothing is judged yet");
    w.judge(T0 + SLICE_MS).await;

    let report = format!("30166:{}/", up.url);
    let first = stored(&w, key(KEY)).await;
    let addrs: Vec<&str> = first.keys().map(String::as_str).collect();
    assert_eq!(addrs, ["0:", "10002:", "10166:", report.as_str()]);
    let event = &first[&report];
    let has = |tag: &[&str]| {
        let starts = |t: &Vec<String>| t.len() >= tag.len() && t.iter().zip(tag).all(|(a, b)| a == b);
        event.tags.iter().any(starts)
    };
    assert!(has(&["d", &format!("{}/", up.url)]) && has(&["N", "77"]));
    for check in ["open", "read", "nip11"] {
        assert!(has(&["c", check, "ok"]), "{check}: {:?}", event.tags);
    }
    let opened: i64 = w
        .db
        .clickhouse()
        .query("SELECT toUnixTimestamp(at) FROM checks WHERE type = 'open' AND status = 'ok' AND relay = ?")
        .bind(up.id.0)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(event.created_at, opened.cast_unsigned());
    assert_eq!(
        first["10002:"].tags,
        [["r", &format!("{}/", out.as_str()), "write"]]
    );
    let probe = stored(&w, key(PROBE)).await;
    assert_eq!(probe.keys().collect::<Vec<_>>(), ["0:"]);
    assert_eq!(sends(&w).await, vec![(0, None, false); 5]);

    // The first event of the hour stays, also for a census that starts again.
    w.judge(T0 + 2 * SLICE_MS).await;
    w.stop().await;
    w.start().await;
    w.judge(T0 + 3 * SLICE_MS).await;
    assert_eq!(stored(&w, key(KEY)).await, first);

    let mut named = settings(&[&out]);
    named.name = Some("an observatory".to_owned());
    w.stop().await;
    w.publish = Some((KEY, named));
    w.clock.set(T0 + HOUR);
    w.start().await;
    w.judge(T0 + HOUR + SLICE_MS).await;
    let second = stored(&w, key(KEY)).await;
    assert_eq!(second.len(), 4);
    assert!(second[&report].created_at > event.created_at);
    assert!(second["0:"].content.contains("an observatory"));
    for same in ["10002:", "10166:"] {
        assert_eq!(second[same], first[same], "{same}");
    }
    assert_eq!(sends(&w).await, vec![(0, None, false); 5]);
    w.stop().await;
}

// Property: an event that was signed while the relay was down goes out after the census ended with no clean stop and
// started again, with the same id and the same bytes, once, at the time of its next try. A relay that answers
// `OK false` is tried at 1, 5, 30 and 60 min, then every 30 min, on the same bytes, and the row holds its answer; one
// that sends no `OK` too. Source of truth: docs/spec/nip66.md#own-events ("Delivery"); the bytes that the replay relay received,
// the times written here.
#[tokio::test]
async fn retry_same_bytes() {
    let w = World::new().await;
    let net = Server::spawn(replay(1, vec![Hostile::RefuseWrites("blocked: not here")]))
        .await
        .unwrap();
    let out = publish_relay(&w, &net, 0, "out.test");
    let store = w.db.store_as("census").await;
    let bytes = put(&store, 30_166, "wss://a/", T0 / 1_000, &[&out]).await;
    let clock = Manual::new(T0);

    net.kill(0).await;
    let run = deliver(&w, &clock, &[KEY], &[&out]).await;
    rests_until(&clock, T0 + MIN).await;
    assert_eq!(sends(&w).await, [(1, Some("port-closed".to_owned()), false)]);
    run.abort();
    net.restart(0).await.unwrap();

    let clock = Manual::new(T0 + MIN - 1);
    let run = deliver(&w, &clock, &[KEY], &[&out]).await;
    rests_until(&clock, T0 + MIN - 1 + 10_000).await;
    assert_eq!(sends(&w).await[0].0, 1, "a try before its time");
    clock.set(T0 + MIN + 10_000);
    until("the event is sent", async || sends(&w).await[0].2).await;
    let second = put(&store, 0, "", T0 / 1_000, &[&out]).await;
    clock.set(T0 + HOUR);
    until("the next event is sent", async || received(&net, 0).len() > 1).await;
    assert_eq!(received(&net, 0), [bytes, second]);
    run.abort();

    let refuses = publish_relay(&w, &net, 1, "refuses.test");
    let clock = Manual::new(T0);
    put(&store, 30_166, "wss://b/", T0 / 1_000, &[&refuses]).await;
    let run = deliver(&w, &clock, &[KEY], &[&refuses]).await;
    for (tries, minute) in [(1, 1), (2, 5), (3, 30), (4, 60), (5, 90), (6, 120)] {
        rests_until(&clock, T0 + minute * MIN).await;
        let said = Some("blocked: not here".to_owned());
        // By address: the kind 0, then the events of the relays a and b.
        assert_eq!(sends(&w).await[2], (tries, said, false), "minute {minute}");
        clock.set(T0 + minute * MIN);
    }
    run.abort();
}

// Property: 50 due events go to one relay on one connection, at most 10 in a second, in the order of their due time;
// an event whose address a newer one took does not go out. Events of another key and of a relay that the route does
// not name stay. Source of truth: docs/spec/nip66.md#own-events; the upgrades and the events that the replay relay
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
    let clock = Manual::new(T0);
    let none = deliver(&w, &clock, &[PROBE], &[&out]).await;
    rests_until(&clock, T0 + 10_000).await;
    none.abort();
    assert_eq!(net.counters(0).upgrades.len(), 0);

    let first = Instant::now();
    let run = deliver(&w, &clock, &[KEY], &[&out]).await;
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
    until("the next event is sent", async || received(&net, 0).len() > 50).await;
    assert_eq!(received(&net, 0)[50], last);
    assert_eq!(net.counters(0).upgrades.len(), 1);
    assert_eq!(net.counters(1).upgrades.len(), 0);
    run.abort();
}

// Property: a send of a 30166 is not tried from 28,800 s after its `created_at` on, and the event stays in the table;
// a send of a kind 0 of the same age goes out. Source of truth: docs/spec/nip66.md#own-events.
#[tokio::test]
async fn send_gives_up_event_stays() {
    let w = World::new().await;
    let net = Server::spawn(replay(1, Vec::new())).await.unwrap();
    let out = publish_relay(&w, &net, 0, "out.test");
    let store = w.db.store_as("census").await;
    let made = T0 / 1_000;
    put(&store, 30_166, "wss://a/", made, &[&out]).await;
    let younger = put(&store, 30_166, "wss://b/", made + 1, &[&out]).await;
    let profile = put(&store, 0, "", made, &[&out]).await;
    let clock = Manual::new(T0 + SEND_LIFE_S * 1_000);
    let run = deliver(&w, &clock, &[KEY], &[&out]).await;
    until("the two events are sent", async || received(&net, 0).len() == 2).await;
    assert_eq!(received(&net, 0), [profile, younger]);
    until("their answers are written", async || {
        sends(&w).await.iter().filter(|s| s.2).count() == 2
    })
    .await;
    // By address: the kind 0, then the event of the relay a.
    assert_eq!(sends(&w).await[1], (0, None, false));
    assert_eq!(stored(&w, key(KEY)).await.len(), 3);
    run.abort();
}

// Property: a round removes each own 30166 made more than 10,800 s before it, with its sends, and no younger one, no
// event of another kind and none of another key; also a round that signs nothing. Source of truth:
// docs/spec/nip66.md#expiration.
#[tokio::test]
async fn expired_removed() {
    let mut w = World::new().await;
    let net = Server::spawn(replay(1, Vec::new())).await.unwrap();
    let out = publish_relay(&w, &net, 0, "out.test");
    let store = w.db.store_as("census").await;
    let now = T0 / 1_000;
    put(&store, 30_166, "wss://a/", now - 10_801, &[&out]).await;
    put(&store, 30_166, "wss://b/", now - 10_800, &[&out]).await;
    put(&store, 0, "", now - 100_000, &[&out]).await;
    // The first round signs nothing: none is judged before it.
    w.publish = Some((KEY, settings(&[&out])));
    w.start().await;
    let left = stored(&w, key(KEY)).await;
    assert_eq!(left.keys().collect::<Vec<_>>(), ["0:", "30166:wss://b/"]);
    assert_eq!(sends(&w).await.len(), 2);
    w.stop().await;
}

/// A census run of `cycle::run` with the publication `publish` on the clock of the world, which the test moves.
struct Run {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Run {
    async fn start(w: &World, publish: Option<Publish>) -> Run {
        let store = w.db.store_as("census").await;
        let held = cycle::start(&store, &w.clock, w.of).await.unwrap();
        let monitor = publish.map(|p| Monitor::new(signer(KEY), p));
        let net = w.dialer().await.with_publication(monitor);
        let canary: Canary<Hosts> = w.canaries.clone().canary(Hosts::of);
        let (clock, metrics) = (w.clock.clone(), w.metrics.clone());
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let run = cycle::run(
                &store,
                held,
                &net,
                None,
                Places::new(None, None, Vantage::Off),
                Options::default(),
                canary,
                &clock,
                &metrics,
                bigbrotr_store::governor::Every::new(),
                async {
                    let _ = stopped.await;
                },
            );
            run.await.unwrap();
        });
        Run { stop, task }
    }

    /// Moves the clock on until `done`.
    async fn goes_on(&self, w: &World, what: &str, done: impl AsyncFn() -> bool) {
        let first = Instant::now();
        while !done().await {
            assert!(!self.task.is_finished(), "the run ended");
            assert!(first.elapsed() < DEADLINE, "never: {what}");
            w.clock.set(w.clock.now() + 1_000);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn end(self) {
        self.stop.send(()).unwrap();
        self.task.await.unwrap();
    }
}

// Property (`restore::no_send_until_on` and `own_events::enable_rule`): a census whose file does not say
// `enabled = true` signs nothing, tries no send of the events that a restore brought back, and opens no connection to a
// publish relay, while its rounds are judged and stored. With publication on again the relay gets a 30166 of the same relay
// that is newer than the restored one, from the same run. Source of truth: docs/spec/deploy.md#restore, docs/spec/nip66.md#enable;
// the rows read with SQL and the connections that the replay relay counted.
#[tokio::test]
async fn no_send_until_on() {
    let w = World::new().await;
    let net = Server::spawn(replay(2, Vec::new())).await.unwrap();
    let up = w.relay(&url(&net, 0, "up.test"), 0, T0 - MIN).await;
    let out = publish_relay(&w, &net, 1, "out.test");
    let store = w.db.store_as("census").await;
    let d = format!("{}/", up.url);
    put(&store, 30_166, &d, T0 / 1_000 - 7_200, &[&out]).await;
    let restored = stored(&w, key(KEY)).await;

    let stored_rounds = async || rounds(&w).await.len();
    let run = Run::start(&w, None).await;
    run.goes_on(&w, "two rounds are stored", async || stored_rounds().await >= 2).await;
    run.end().await;
    assert_eq!(w.health(&up).await, ("active".to_owned(), "up".to_owned()));
    assert_eq!(stored(&w, key(KEY)).await, restored);
    assert_eq!(sends(&w).await, [(0, None, false)]);
    assert_eq!(net.counters(1).upgrades.len(), 0);

    let run = Run::start(&w, Some(settings(&[&out]))).await;
    let old = restored[&format!("30166:{d}")].created_at;
    run.goes_on(&w, "a newer 30166 arrives", async || {
        let events = net.counters(1).events;
        events.iter().any(|e| e.kind == Kind(30_166) && e.created_at > old)
    })
    .await;
    run.end().await;
}
