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
use bigbrotr_replay::{Handle, Hostile, Server};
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
        relays: relays
            .iter()
            .map(|r| ((*r).clone(), Limits::default()))
            .collect(),
        ..Publish::default()
    }
}

/// A rank of `d`, an event of the NIP-85 publication signed at `T0`.
fn rank(d: &str) -> OwnEvent {
    let template = Template {
        created_at: (T0 / 1_000).cast_unsigned(),
        kind: Kind(30_382),
        tags: vec![vec!["d".to_owned(), d.to_owned()]],
        content: String::new(),
    };
    own::signed(Nip85, &signer(9), template, format!("30382:{d}"), None)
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
    net.set_nip11(
        0,
        Some(serde_json::json!({"supported_nips": [1, 77], "name": "up"})),
    );
    let up = w.relay(&url(&net, 0, "up.test"), 0, T0 - MIN).await;
    let out = publish_relay(&w, &net, 1, "out.test");
    w.publish = Some((KEY, settings(&[&out])));
    w.probe = Some(PROBE);
    w.start().await;
    assert!(
        stored(&w, key(KEY)).await.is_empty(),
        "nothing is judged yet"
    );
    w.judge(T0 + SLICE_MS).await;

    let report = format!("30166:{}/", up.url);
    let first = stored(&w, key(KEY)).await;
    let addrs: Vec<&str> = first.keys().map(String::as_str).collect();
    assert_eq!(addrs, ["0:", "10002:", "10166:", report.as_str()]);
    let event = &first[&report];
    let has = |tag: &[&str]| {
        let starts =
            |t: &Vec<String>| t.len() >= tag.len() && t.iter().zip(tag).all(|(a, b)| a == b);
        event.tags.iter().any(starts)
    };
    assert!(has(&["d", &format!("{}/", up.url)]) && has(&["N", "77"]));
    for check in ["open", "read", "nip11"] {
        assert!(has(&["c", check, "ok"]), "{check}: {:?}", event.tags);
    }
    let opened: u32 = w
        .db
        .clickhouse()
        .query("SELECT toUnixTimestamp(at) FROM checks WHERE type = 'open' AND status = 'ok' AND relay_url_id = ?")
        .bind(up.id.0)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(event.created_at, u64::from(opened));
    assert_eq!(
        first["10002:"].tags,
        [["r", &format!("{}/", out.as_str()), "write"]]
    );
    // The vantage of the round.
    assert!(
        first["10166:"]
            .tags
            .contains(&vec!["g".to_owned(), "u0".to_owned()])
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

// Property (`nip66::no_10002_without_relays`): with no publish relay a judged round signs the 30166, the 10166 and the kind 0
// of the key, with no send, and no kind 10002; with two relays the 10002 lists both, each marked `write`. Source of truth:
// docs/spec/nip66.md#enable (`relays`) and #monitor-identity; the rows read with SQL.
#[tokio::test]
async fn no_10002_without_relays() {
    let mut w = World::new().await;
    let net = Server::spawn(replay(3, Vec::new())).await.unwrap();
    let up = w.relay(&url(&net, 0, "up.test"), 0, T0 - MIN).await;
    let out = [(1, "a.test"), (2, "b.test")].map(|(i, host)| publish_relay(&w, &net, i, host));
    w.publish = Some((KEY, settings(&[])));
    w.start().await;
    w.judge(T0 + SLICE_MS).await;
    let report = format!("30166:{}/", up.url);
    let events = stored(&w, key(KEY)).await;
    let addrs: Vec<&str> = events.keys().map(String::as_str).collect();
    assert_eq!(addrs, ["0:", "10166:", report.as_str()]);
    assert_eq!(sends(&w).await, []);

    w.stop().await;
    w.publish = Some((KEY, settings(&[&out[0], &out[1]])));
    w.clock.set(T0 + HOUR);
    w.start().await;
    w.judge(T0 + HOUR + SLICE_MS).await;
    let list = &stored(&w, key(KEY)).await["10002:"];
    let mut tags = list.tags.clone();
    tags.sort();
    let mut want = out.map(|relay| {
        [
            "r".to_owned(),
            format!("{}/", relay.as_str()),
            "write".to_owned(),
        ]
        .to_vec()
    });
    want.sort();
    assert_eq!(tags, want);
    w.stop().await;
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

// Property: once a clock that was 2 h behind is set right, no event tells a check of the wrong time: the 30166 that are
// signed are those of the relays checked since, at the time of these checks. Source of truth: docs/spec/nip66.md#enable
// ("The clock": `created_at` would be wrong), docs/spec/census.md#clock; the times written here.
#[tokio::test]
async fn a_wrong_time_is_never_signed() {
    let mut w = World::new().await;
    let net = Server::spawn(replay(25, Vec::new())).await.unwrap();
    let out = publish_relay(&w, &net, 24, "out.test");
    hosts_behind(&w, &net, 0, -7_200).await;
    w.publish = Some((KEY, settings(&[&out])));
    w.start().await;
    w.judge(T0 + SLICE_MS).await;
    assert!(stored(&w, key(KEY)).await.is_empty(), "the clock is off");

    // 12 new relays are checked at once and say that the clock is right now. No event tells this round, as the one
    // before it had the wrong clock: each relay has its event after its next point, 25 min later.
    let right = T0 + 2 * HOUR + SLICE_MS;
    say_behind(&w, &net, 0, 0);
    hosts_behind(&w, &net, 12, 0).await;
    w.judge(right).await;
    w.judge(right + SLICE_MS).await;
    let point = T0 + 2 * HOUR + 30 * MIN;
    w.judge(point).await;
    assert!(reports(&w).await.is_empty(), "a relay told early");
    w.judge(point + SLICE_MS).await;
    let signed = reports(&w).await;
    let old: Vec<_> = signed
        .iter()
        .filter(|(_, at)| *at < right / 1_000)
        .collect();
    assert!(old.is_empty(), "signed with a time 2 h ago: {old:?}");
    assert_eq!(signed.len(), 24);
    w.stop().await;
}

// Property: a clock that was 2 h ahead and is set right, so 2 h back, ends the open round: the next one starts at the
// right time, judges also the relays that the wrong time validated, and its events are signed with the right time.
// Source of truth: docs/spec/census.md#clock and docs/spec/deploy.md ("Clock offset": the census signs again after one
// round with the right clock); the times written here.
#[tokio::test]
async fn signs_again_once_the_clock_is_set_back() {
    let mut w = World::new().await;
    let net = Server::spawn(replay(25, Vec::new())).await.unwrap();
    let out = publish_relay(&w, &net, 24, "out.test");
    hosts_behind(&w, &net, 0, 7_200).await;
    w.publish = Some((KEY, settings(&[&out])));
    w.start().await;
    w.judge(T0 + SLICE_MS).await;
    assert!(stored(&w, key(KEY)).await.is_empty(), "the clock is off");

    let right = T0 + SLICE_MS + MIN - 2 * HOUR;
    say_behind(&w, &net, 0, 0);
    hosts_behind(&w, &net, 12, 0).await;
    w.clock.set(right);
    w.opened(T0 + 2 * SLICE_MS - 2 * HOUR).await;
    w.judge(T0 + 2 * SLICE_MS - 2 * HOUR).await;
    let signed = reports(&w).await;
    let of_right = |at: i64| (right / 1_000..=right / 1_000 + 300).contains(&at);
    assert!(signed.iter().all(|(_, at)| of_right(*at)), "{signed:?}");
    assert_eq!(signed.len(), 12);

    // The first 12 have rows of a time that is still to come: no event tells them.
    w.judge(T0 - 90 * MIN).await;
    w.judge(T0 - 90 * MIN + SLICE_MS).await;
    assert_eq!(reports(&w).await.len(), 24);
    for (addr, event) in stored(&w, key(KEY)).await {
        let told = event.tags.iter().filter(|t| t[0] == "c");
        for time in told.filter_map(|t| t.get(3)?.parse::<u64>().ok()) {
            assert!(time <= event.created_at + 300, "{addr}: {:?}", event.tags);
        }
    }
    w.stop().await;
}

// Property: an event that was signed while the relay was down goes out after the census ended with no clean stop and
// started again, with the same id and the same bytes, once, at the time of its next try. A relay that answers
// `OK false` is tried at 1, 5, 30 and 60 min, then every 30 min, on the same bytes, and the row holds its answer.
// Source of truth: docs/spec/nip66.md#own-events ("Delivery"); the bytes that the replay relay received, the times
// written here.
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
    let run = deliver(&w, &clock, &[Nip66], &[&out]).await;
    rests_until(&clock, T0 + MIN).await;
    assert_eq!(
        sends(&w).await,
        [(1, Some("port-closed".to_owned()), false)]
    );
    run.abort();
    net.restart(0).await.unwrap();

    let clock = Manual::new(T0 + MIN - 1);
    let run = deliver(&w, &clock, &[Nip66], &[&out]).await;
    rests_until(&clock, T0 + MIN - 1 + 10_000).await;
    assert_eq!(sends(&w).await[0].0, 1, "a try before its time");
    clock.set(T0 + MIN + 10_000);
    until("the event is sent", async || sends(&w).await[0].2).await;
    let second = put(&store, 0, "", T0 / 1_000, &[&out]).await;
    clock.set(T0 + HOUR);
    until("the next event is sent", async || {
        received(&net, 0).len() > 1
    })
    .await;
    assert_eq!(received(&net, 0), [bytes, second]);
    run.abort();

    let refuses = publish_relay(&w, &net, 1, "refuses.test");
    let clock = Manual::new(T0);
    put(&store, 30_166, "wss://b/", T0 / 1_000, &[&refuses]).await;
    let run = deliver(&w, &clock, &[Nip66], &[&refuses]).await;
    for (tries, minute) in [(1, 1), (2, 5), (3, 30), (4, 60), (5, 90), (6, 120)] {
        rests_until(&clock, T0 + minute * MIN).await;
        let said = Some("blocked: not here".to_owned());
        // By address: the kind 0, then the events of the relays a and b.
        assert_eq!(sends(&w).await[2], (tries, said, false), "minute {minute}");
        clock.set(T0 + minute * MIN);
    }
    run.abort();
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
    let run = deliver(&w, &clock, &[Nip66], &[&out]).await;
    until("the two events are sent", async || {
        received(&net, 0).len() == 2
    })
    .await;
    assert_eq!(received(&net, 0), [younger, profile]);
    until("their answers are written", async || {
        sends(&w).await.iter().filter(|s| s.2).count() == 2
    })
    .await;
    // By address: the kind 0, then the event of the relay a.
    assert_eq!(sends(&w).await[1], (0, None, false));
    assert_eq!(stored(&w, key(KEY)).await.len(), 3);
    run.abort();
}

// Property: a round removes each own 30166 made more than 10,800 s before it, with its sends, of every key and also
// while nothing is published, and no younger one and no event of another kind. Source of truth:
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
    let other = own::signed(
        Nip66,
        &signer(PROBE),
        Template {
            created_at: (now - 10_801).cast_unsigned(),
            kind: Kind(30_166),
            tags: Vec::new(),
            content: String::new(),
        },
        "30166:wss://a/".to_owned(),
        None,
    );
    assert!(store.put_own_event(&other, &[]).await.unwrap());
    w.start().await;
    let left = stored(&w, key(KEY)).await;
    assert_eq!(left.keys().collect::<Vec<_>>(), ["0:", "30166:wss://b/"]);
    assert!(stored(&w, key(PROBE)).await.is_empty());
    assert_eq!(sends(&w).await.len(), 2);
    w.stop().await;
}

// Property: a relay that refuses each event of the ranks still gets those of the monitor when they are due, on the one
// connection: the first rest of the ranks (1 min) and the next one (5 min) hold up no event of the monitor. A relay
// that asks to slow down rests for both. The deliverer has no key of a publication. Source of truth:
// docs/spec/nip66.md#own-events ("Delivery"); the numbers of the events that the relay of the test counted.
#[tokio::test]
async fn a_rest_for_each_publication() {
    let w = World::new().await;
    let store = w.db.store_as("census").await;
    // By number: the first report; the two ranks; a report in their rest; the ranks again; then a relay that is slow.
    let (out, heard) = plays(&w, "ranks.test", |n, _| match n {
        0 | 3 => Some((true, "")),
        6 => Some((false, "rate-limited: slow down")),
        _ => Some((false, "blocked: no ranks here")),
    })
    .await;
    let made = T0 / 1_000;
    let to = [out.as_str().to_owned()];
    for d in ["a", "b"] {
        assert!(store.put_own_event(&rank(d), &to).await.unwrap());
    }
    put(&store, 30_166, "wss://a/", made, &[&out]).await;
    let clock = Manual::new(T0);
    let run = deliver(&w, &clock, &[Nip66, Nip85], &[&out]).await;
    let events = || heard.events.load(SeqCst);
    rests_until(&clock, T0 + 10_000).await;
    assert_eq!(events(), 3, "the report, then the ranks");

    put(&store, 30_166, "wss://b/", made + 1, &[&out]).await;
    clock.set(T0 + 10_000);
    rests_until(&clock, T0 + 20_000).await;
    assert_eq!(events(), 4, "a report while the ranks rest");

    clock.set(T0 + MIN);
    rests_until(&clock, T0 + MIN + 10_000).await;
    assert_eq!(events(), 6, "the ranks after a minute");
    put(&store, 30_166, "wss://c/", made + 2, &[&out]).await;
    clock.set(T0 + MIN + 10_000);
    rests_until(&clock, T0 + 2 * MIN + 10_000).await;
    assert_eq!(events(), 7, "a slow relay rests for both");
    assert_eq!(heard.connections.load(SeqCst), 1);
    run.abort();
}

// Property: a census that signs with another key takes the events of the key before out of the table, with their sends,
// before one goes out, and leaves those of another publication. Source of truth: docs/spec/nip66.md#own-events ("One
// event per address"); the rows read with SQL and the events that the replay relay received.
#[tokio::test]
async fn earlier_key_is_gone() {
    let w = World::new().await;
    let store = w.db.store_as("census").await;
    let out = canonical("wss://out.example/").unwrap();
    let ranks = Template {
        created_at: 1,
        kind: Kind(0),
        tags: Vec::new(),
        content: String::new(),
    };
    let ranks = own::signed(Nip85, &signer(9), ranks, "0:".to_owned(), None);
    let to = [out.as_str().to_owned()];
    assert!(store.put_own_event(&ranks, &to).await.unwrap());
    put(&store, 10_166, "", 1, &[&out]).await;
    put(&store, 0, "", 1, &[&out]).await;
    let left = async |keys: &[u8]| {
        let keys: Vec<[u8; 32]> = keys.iter().map(|k| key(*k).0).collect();
        store.keep_own_keys(Nip66, &keys).await.unwrap()
    };
    assert_eq!(left(&[PROBE, KEY]).await, 0);
    assert_eq!(sends(&w).await.len(), 3);
    assert_eq!(left(&[PROBE]).await, 2);
    assert!(stored(&w, key(KEY)).await.is_empty());
    assert_eq!(stored(&w, key(9)).await.len(), 1);
    assert_eq!(sends(&w).await.len(), 1);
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

// Property: no answer makes a relay get an event again at once: a control character in it, which a text of PostgreSQL
// cannot hold, is written as a space, and a send whose answer cannot be written goes out again by the retry steps.
// Source of truth: docs/spec/nip66.md#own-events ("Delivery"); the events that the relay of the test counted.
#[tokio::test]
async fn every_answer_ends_its_try() {
    let w = World::new().await;
    let store = w.db.store_as("census").await;
    let (out, heard) = plays(&w, "nul.test", |_, _| Some((true, "stored\0here"))).await;
    put(&store, 0, "", T0 / 1_000, &[&out]).await;
    let clock = Manual::new(T0);
    let run = deliver(&w, &clock, &[Nip66], &[&out]).await;
    rests_until(&clock, T0 + 10_000).await;
    assert_eq!(sends(&w).await, [(1, Some("stored here".to_owned()), true)]);
    assert_eq!(heard.events.load(SeqCst), 1);

    w.db.postgres()
        .batch_execute("ALTER TABLE own_event_send ADD CHECK (sent_at IS NULL) NOT VALID")
        .await
        .unwrap();
    put(&store, 0, "x", T0 / 1_000, &[&out]).await;
    let first = T0 + 10_000;
    for (events, now, next) in [
        (2, first, first + MIN),
        (3, first + MIN, first + 5 * MIN),
        (4, first + 5 * MIN, first + 30 * MIN),
    ] {
        clock.set(now);
        rests_until(&clock, next).await;
        assert_eq!(heard.events.load(SeqCst), events);
    }
    run.abort();
}

// Property: a relay that takes a part of each batch and then asks to slow down gets the next batch a minute later each
// time, not by the growing steps of a relay that takes nothing. Source of truth: docs/spec/nip66.md#own-events
// ("Delivery"); the relay of the test takes two events of three.
#[tokio::test]
async fn slow_relay_gets_a_batch_a_minute() {
    let w = World::new().await;
    let store = w.db.store_as("census").await;
    let (out, heard) = plays(&w, "slow.test", |n, _| match n % 3 {
        2 => Some((false, "rate-limited: slow down")),
        _ => Some((true, "")),
    })
    .await;
    for i in 0..60 {
        put(
            &store,
            30_166,
            &format!("wss://r{i:02}/"),
            T0 / 1_000,
            &[&out],
        )
        .await;
    }
    let clock = Manual::new(T0);
    let run = deliver(&w, &clock, &[Nip66], &[&out]).await;
    let mut had = 0;
    for minute in 1..=4 {
        rests_until(&clock, T0 + minute * MIN).await;
        let got = heard.events.load(SeqCst);
        assert!(got > had && got < 60, "minute {minute}: {had} then {got}");
        had = got;
        clock.set(T0 + minute * MIN);
    }
    assert_eq!(heard.connections.load(SeqCst), 1);
    run.abort();
}

// Property: a connection on which a batch got no `OK` is not used again: it can be dead with no word of it. The next
// try, a minute later, opens a new one, and the other publication opens none before. Source of truth: docs/spec/nip66.md#own-events ("Delivery"); the
// connections that the relay of the test counted.
#[tokio::test]
async fn silent_connection_is_left() {
    let w = World::new().await;
    let store = w.db.store_as("census").await;
    let (out, heard) = plays(&w, "silent.test", |n, _| (n > 0).then_some((true, ""))).await;
    put(&store, 0, "", T0 / 1_000, &[&out]).await;
    let to = [out.as_str().to_owned()];
    assert!(store.put_own_event(&rank("a"), &to).await.unwrap());
    let clock = Manual::new(T0);
    let run = deliver(&w, &clock, &[Nip66, Nip85], &[&out]).await;
    rests_until(&clock, T0 + MIN).await;
    let tried = |s: &&(i16, Option<String>, bool)| s.0 > 0;
    let first = sends(&w).await;
    let first: Vec<_> = first.iter().filter(tried).collect();
    assert_eq!(first, [&(1, Some("timeout".to_owned()), false)]);
    clock.set(T0 + MIN);
    until("both are sent", async || {
        sends(&w).await.iter().all(|s| s.2)
    })
    .await;
    assert_eq!(heard.connections.load(SeqCst), 2);
    run.abort();
}

// Property: the delivery leaves the live sockets their part of the connections of a relay, 6 of the 12: with 6 taken it
// opens none, and the event goes out once one of them is back, 5 min later. Source of truth:
// docs/spec/collect.md#limits ("The part of live"); the budget written here and the connections of the relay.
#[tokio::test]
async fn connections_of_the_others_stay() {
    let w = World::new().await;
    let store = w.db.store_as("census").await;
    let (out, heard) = plays(&w, "shared.test", |_, _| Some((true, ""))).await;
    let relay = w.relay(out.as_str(), 0, T0 - MIN).await;
    w.db.postgres()
        .execute(
            "INSERT INTO relay_status (relay_url_id, at, socket, attempts, conns_full) \
             VALUES ($1, $2, 'backoff', 0, $2::timestamptz + interval '30 min')",
            &[&relay.id.0.cast_signed(), &at(T0)],
        )
        .await
        .unwrap();
    put(&store, 0, "", T0 / 1_000, &[&out]).await;
    let clock = Manual::new(T0);
    let run = deliver(&w, &clock, &[Nip66], &[&out]).await;
    rests_until(&clock, T0 + MIN).await;
    assert_eq!(heard.connections.load(SeqCst), 0);
    clock.set(T0 + 5 * MIN);
    until("the event is sent", async || sends(&w).await[0].2).await;
    assert_eq!(heard.connections.load(SeqCst), 1);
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

// own_events::nip85_push_exact_bytes, own_events::nip85_send_never_gives_up. Property: each assertion reaches each listed
// relay once, with the stored bytes, the newest first; a relay that refuses one gets the same bytes at the next step,
// and still 40,000 s after the first try, when a 30166 of that age has given up. Source of truth:
// docs/spec/nip66.md#own-events ("Delivery"); what the replay relays received and the rows of the sends.
#[tokio::test]
async fn nip85_push_exact_bytes() {
    let w = World::new().await;
    let net = Server::spawn(replay(1, vec![Hostile::RefuseWrites("blocked: not here")]))
        .await
        .unwrap();
    let takes = publish_relay(&w, &net, 0, "out.test");
    let refuses = publish_relay(&w, &net, 1, "refuses.test");
    let made = T0 / 1_000;
    let bytes = put_ranks(&w, 3, made, &[&takes, &refuses]).await;
    let clock = Manual::new(T0);
    let run = deliver(&w, &clock, &[Nip85], &[&takes]).await;
    until("the assertions are sent", async || {
        sends(&w).await.iter().filter(|s| s.2).count() == 3
    })
    .await;
    assert_eq!(received(&net, 0), bytes);
    run.abort();

    let store = w.db.store_as("census").await;
    put(&store, 30_166, "wss://a/", made, &[&refuses]).await;
    let clock = Manual::new(T0);
    let run = deliver(&w, &clock, &[Nip66, Nip85], &[&refuses]).await;
    rests_until(&clock, T0 + MIN).await;
    assert_eq!(received(&net, 0), bytes, "a second time");
    let tries = async || -> Vec<i16> {
        let all = sends(&w).await;
        all.iter().filter(|s| !s.2).map(|s| s.0).collect()
    };
    // By address: the 30166, then the three assertions.
    assert_eq!(tries().await, [1, 1, 1, 1]);
    clock.set(T0 + MIN);
    rests_until(&clock, T0 + 5 * MIN).await;
    assert_eq!(tries().await, [2, 2, 2, 2]);
    clock.set(T0 + 40_000_000);
    until("the assertions are tried again", async || {
        tries().await == [2, 3, 3, 3]
    })
    .await;
    run.abort();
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

// own_events::nip85_age_limit_relay. Property: a relay that takes no old assertion, with 2,000 of them due, gets ten,
// then one in 30 minutes; a new assertion reaches it at the next of these times, and ends the bound: ten more come, and
// one in 30 minutes again. So a day has at most 48 of the bound and ten after each of 48 ends, 528. Source of truth:
// docs/spec/nip66.md#own-events; the events that the relay of the test counted.
#[tokio::test]
async fn nip85_age_limit_relay() {
    let w = World::new().await;
    // It takes what this test signs later than `T0`.
    let (out, heard) = plays(&w, "young.test", |_, made| match made > T0 / 1_000 {
        true => Some((true, "")),
        false => Some((false, "invalid: created_at too early")),
    })
    .await;
    put_ranks(&w, 2_000, T0 / 1_000, &[&out]).await;
    let clock = Manual::new(T0);
    let run = deliver(&w, &clock, &[Nip85], &[&out]).await;
    // Some more can be on their way when the tenth answer comes.
    let ten = 10..15;
    let mut before = 0;
    for half_hour in 0..5 {
        let now = T0 + half_hour * 30 * MIN;
        if half_hour == 3 {
            put_ranks(&w, 1, now / 1_000, &[&out]).await;
        }
        clock.set(now);
        rests_until(&clock, now + 30 * MIN).await;
        let more = heard.events.load(SeqCst) - before;
        before += more;
        match half_hour {
            0 => assert!(ten.contains(&more), "{more}"),
            3 => assert!(ten.contains(&(more - 1)), "{more}"),
            _ => assert_eq!(more, 1, "half hour {half_hour}"),
        }
    }
    let taken = sends(&w).await.iter().filter(|s| s.2).count();
    assert_eq!(taken, 1);
    run.abort();
}

// own_events::nip85_empty_list_pushes_nothing. Property: with the publication on and no relay no send of an assertion
// waits, and no connection opens; a relay that the file lists for the first time gets every stored assertion, once, but
// not the last word of an ended view, which goes to the relays of its time; one that took them gets none again after it
// was off the list. Source of truth: docs/spec/nip85.md#serve ("Pushed"); the rows of the sends and the events that the
// replay relays received.
#[tokio::test]
async fn nip85_empty_list_pushes_nothing() {
    let w = World::new().await;
    let net = Server::spawn(replay(2, Vec::new())).await.unwrap();
    let earlier = publish_relay(&w, &net, 0, "earlier.test");
    let now = publish_relay(&w, &net, 1, "now.test");
    let bytes = put_ranks(&w, 3, T0 / 1_000, &[&earlier]).await;
    let word = Template {
        created_at: 1,
        kind: Kind(0),
        tags: Vec::new(),
        content: String::new(),
    };
    let life = Some(T0 / 1_000 + 1_000_000);
    let word = own::signed(Nip85, &signer(8), word, "0:".to_owned(), life);
    let to = [earlier.as_str().to_owned()];
    let put = own_events::put(w.db.postgres(), &word, &to).await;
    assert!(put.unwrap());

    let store = w.db.store_as("census").await;
    let clock = Manual::new(T0);
    let route = own::ranks(&store, &clock, &[]).await;
    assert_eq!((route.publication, route.relays.len()), (Nip85, 0));
    assert_eq!(sends(&w).await, []);
    for _ in 0..2 {
        let route = own::ranks(&store, &clock, std::slice::from_ref(&now)).await;
        let run = deliver(&w, &clock, &[route.publication], &[&now]).await;
        until("the assertions are sent", async || {
            sends(&w).await.iter().filter(|s| s.2).count() == 3
        })
        .await;
        run.abort();
        own::ranks(&store, &clock, &[]).await;
        assert_eq!(sends(&w).await.len(), 3);
    }
    assert_eq!(received(&net, 1), bytes);
    assert_eq!(net.counters(0).upgrades.len(), 0);
}
