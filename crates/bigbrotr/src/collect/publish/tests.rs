//! What goes out, against real engines and relays made here: the record of some relays is written as the checks write it,
//! and the events are read from what the relay of the user received, which checks each signature.

use std::net::Ipv4Addr;

use bigbrotr_core::Event;
use bigbrotr_core::relay_check::{Standing, State};
use bigbrotr_core::url::canonical;
use bigbrotr_net::addr::TokioClock;
use bigbrotr_net::dial::Dns;
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_replay::{Config, Handle, Rate, Server};
use bigbrotr_store::pg::rows::relay_fact::Fact;
use bigbrotr_store::testkit::TempDb;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

use super::*;

const NOW: i64 = 1_798_761_600_000;
const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;
/// The relay that the events are about; nothing connects to it.
const SEEN: &str = "wss://seen.example.com";
const PERSON: &str = "0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f";

/// Every name ends at this machine.
struct Here;

impl Resolve for Here {
    async fn lookup(&self, _: &str) -> Result<Vec<IpAddr>, Dns> {
        Ok(vec![Ipv4Addr::LOCALHOST.into()])
    }
}

struct World {
    db: TempDb,
    pg: Coordination,
    store: Arc<Store>,
    way: Arc<Way<Here>>,
}

impl World {
    async fn new() -> World {
        let db = TempDb::new().await;
        let pg = Coordination::connect(&db.postgres_url()).await.unwrap();
        let store = Arc::new(db.store_as("collect").await);
        let clock = Arc::new(TokioClock::default());
        let way = Arc::new(Way {
            guard: Guard::default(),
            resolver: Arc::new(Here),
            table: Table::new(clock, &NetMetrics::default()),
        });
        World { db, pg, store, way }
    }

    /// A relay that answered a minute before `now_ms` and is known to be one of its own.
    async fn relay(&self, url: &str, state: State, now_ms: i64) -> RelayId {
        let id = self
            .db
            .store()
            .relay_id(&canonical(url).unwrap(), "operator")
            .await
            .unwrap();
        let standing = Standing {
            state,
            until_ms: now_ms + 2 * HOUR,
            answered_ms: Some(now_ms - MINUTE),
            next_ms: now_ms + HOUR,
            ..Standing::new(now_ms - DAY)
        };
        self.pg
            .keep_relay_standings(&[(id, standing)])
            .await
            .unwrap();
        self.sql(&format!(
            "UPDATE relay_url SET counts_as = 'relay' WHERE id = {}",
            id.0
        ))
        .await;
        id
    }

    async fn sql(&self, sql: &str) {
        self.db.postgres().batch_execute(sql).await.unwrap();
    }

    async fn rows(&self, table: &str, values: &str) {
        let sql = format!("INSERT INTO {table} VALUES {values}");
        self.db.clickhouse().query(&sql).execute().await.unwrap();
    }

    async fn publisher(&self, key: u8, to: &[&RelayUrl]) -> Publisher<Here> {
        let monitor = Monitor {
            signer: Arc::new(Signer::from_secret([key; 32]).unwrap()),
            to: to.iter().map(|url| (*url).clone()).collect(),
            served_at: None,
            place: Place::Cell("sr".into()),
            name: None,
            nip05: None,
            contact: None,
            asked: Some(Asked {
                is_all_kinds: true,
                since_s: 0,
            }),
        };
        self.publisher_of(Publish {
            monitor: Some(monitor),
            ranks: None,
        })
        .await
    }

    /// Of a collect that reads every relay but the one on `unread`.
    async fn publisher_of(&self, publish: Publish) -> Publisher<Here> {
        let all = self.db.store().relays().await.unwrap();
        let all = all.into_iter().filter(|r| !r.url.contains("unread"));
        let read: HashMap<RelayId, bool> = all.map(|r| (r.id, true)).collect();
        Publisher {
            publish: Arc::new(publish),
            store: Arc::clone(&self.store),
            pg: Coordination::connect(&self.db.postgres_url())
                .await
                .unwrap(),
            way: Arc::clone(&self.way),
            read: Arc::new(move || read.clone()),
            own_hosts: OwnHosts::new(["home.example.com".to_owned()]),
            places: Arc::new(Places::new(None, None)),
            limits: HashMap::new(),
        }
    }

    /// One round at `now_ms`, and all that is due then is sent.
    async fn round(&self, publisher: &mut Publisher<Here>, now_ms: i64) {
        publisher.round(now_ms - MINUTE, now_ms).await.unwrap();
        for mut line in send::lines(&self.store, &self.way, &publisher.routes()) {
            while line.pass(now_ms).await {}
        }
    }

    async fn count(&self, sql: &str) -> i64 {
        self.db.postgres().query_one(sql, &[]).await.unwrap().get(0)
    }
}

/// Two relays that take events.
async fn takers() -> (Handle, [RelayUrl; 2]) {
    let config = Config {
        corpus: Vec::new(),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    };
    let net = Server::spawn(config).await.unwrap();
    let url = |i| canonical(&format!("ws://taker{i}.example.com:{}", net.addr(i).port())).unwrap();
    let urls = [url(0), url(1)];
    (net, urls)
}

fn tags(event: &Event) -> Vec<String> {
    event.tags.iter().map(|t| t.join(" ")).collect()
}

/// Turned on: the relay that the user named gets who publishes, and an event about each relay that is good, with what the
/// record knows of it. A relay that is not named gets nothing, and nothing says that a relay is down.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_known_goes_out() {
    let w = World::new().await;
    let (net, [named, other]) = takers().await;
    let seen = w.relay(SEEN, State::Online, NOW).await;
    w.relay("wss://login.example.com", State::AuthRequired, NOW)
        .await;
    let fact = |name, value: Value| Fact {
        relay: seen,
        name,
        value: value.to_string(),
        seen_ms: NOW - HOUR,
        is_new: true,
    };
    let document = json!({"name": "a", "pubkey": PERSON, "supported_nips": [1, 11]});
    let facts = [
        fact(
            FactName::Document,
            relay_fact::document(document.to_string().as_bytes()),
        ),
        fact(
            FactName::Country,
            json!({"country": "IT", "lat": 41.9, "lon": 12.5, "accuracy_km": 200}),
        ),
    ];
    super::super::facts::tests::keep(&w.db, &facts).await;
    // Two checks; live and a reading, which are no checks; then nobody looked for a day, 20 days ago it did not answer.
    let (row, mut rows) = (
        |at, kind, answer, state, hours: i64, ms: &str| {
            let time = |ms: i64| format!("fromUnixTimestamp64Milli({ms})");
            format!(
                "({}, {}, '{kind}', '{answer}', '', 'hello 198.51.100.7', '{state}', {}, {}, 1, {ms}, NULL)",
                seen.0,
                time(at),
                time(at),
                time(at + hours * HOUR),
            )
        },
        Vec::new(),
    );
    rows.push(row(
        NOW - 20 * DAY,
        "check",
        "silent",
        "no_answer",
        24,
        "NULL, NULL, NULL, NULL",
    ));
    rows.push(row(
        NOW - 2 * DAY,
        "live",
        "online",
        "online",
        24,
        "NULL, NULL, NULL, NULL",
    ));
    rows.push(row(
        NOW - 2 * HOUR,
        "check",
        "online",
        "online",
        2,
        "20, 30, 50, 40",
    ));
    rows.push(row(
        NOW - HOUR,
        "check",
        "online",
        "online",
        2,
        "20, 30, 70, 60",
    ));
    rows.push(row(
        NOW - MINUTE,
        "reading",
        "online",
        "online",
        2,
        "900, 900, 900, 900",
    ));
    w.rows("relay_checks", &rows.join(", ")).await;
    let count = |number, events| format!("({}, 202701, 0, {number}, {events})", seen.0);
    let counts = [count(7, 1_000), count(8, 234), count(9, 50)];
    w.rows(
        "relay_others_month (relay_id, month, others, number, events)",
        &counts.join(", "),
    )
    .await;
    // The count 9 stopped before its end.
    w.rows(
        "counted (number, day, map, removal, month, wrong, numbers, ended)",
        "(8, 20818, 0, 0, NULL, 0, [(7, 20817), (8, 20818)], now64(3))",
    )
    .await;

    let mut publisher = w.publisher(7, &[&named]).await;
    w.round(&mut publisher, NOW).await;
    let got = net.counters(0).events;
    let about = |url: &str| {
        got.iter()
            .find(|e| tags(e).contains(&format!("d {url}/")))
            .unwrap()
    };
    let mut kinds: Vec<u16> = got.iter().map(|e| e.kind.0).collect();
    kinds.sort_unstable();
    assert_eq!(kinds, [0, 10_002, 10_166, 30_166, 30_166]);
    assert_eq!(net.counters(1).events, []);
    let (event, check) = (about(SEEN), (NOW - HOUR) / 1_000);
    assert_eq!(
        event.created_at,
        u64::try_from((NOW - MINUTE) / 1_000).unwrap()
    );
    let known_since = w.count("SELECT floor(extract(epoch FROM discovered_at))::bigint FROM relay_url WHERE url LIKE '%seen%'").await;
    let want = [
        format!("d {SEEN}/"),
        "n clearnet".into(),
        "rtt-open 100".into(),
        "rtt-read 40".into(),
        "N 1".into(),
        "N 11".into(),
        "g sr2".into(),
        "g sr".into(),
        "g s".into(),
        format!("c open ok {check}"),
        format!("c read ok {check}"),
        format!("c nip11 ok {check}"),
        format!("c geo ok {check}"),
        "L ISO-3166-1".into(),
        "l IT ISO-3166-1".into(),
        "events-found 1234 all 0".into(),
        format!("known-since {known_since}"),
        // Of 30 days two and two hours were looked at, and in one and two hours it was online.
        "online-30-days 0.520 0.069".into(),
    ];
    assert_eq!(tags(event), want);
    assert_eq!(event.content, r#"{"name":"a","supported_nips":[1,11]}"#);
    assert!(tags(about("wss://login.example.com")).contains(&"R auth".to_owned()));

    // Nothing new is known: nothing is said again. An hour later it answered again.
    w.round(&mut publisher, NOW + MINUTE).await;
    assert_eq!(net.counters(0).events.len(), 5);
    w.relay(SEEN, State::Online, NOW + 2 * HOUR + 2 * MINUTE)
        .await;
    w.round(&mut publisher, NOW + 2 * HOUR + 2 * MINUTE).await;
    let again = net.counters(0).events;
    assert_eq!((again.len(), again[5].kind), (6, RELAY));

    // A relay that the user names later gets who publishes; with another key the events of the one before are gone.
    let publisher = w.publisher(7, &[&other]).await;
    publisher.settle(&publisher.routes()).await.unwrap();
    for mut line in send::lines(&w.store, &w.way, &publisher.routes()) {
        while line.pass(NOW).await {}
    }
    assert_eq!(net.counters(1).events.len(), 3);
    let publisher = w.publisher(8, &[&other]).await;
    publisher.settle(&publisher.routes()).await.unwrap();
    assert_eq!(w.count("SELECT count(*) FROM own_events").await, 0);
}

/// No event is about a relay that refuses us or does not answer, that is no relay of its own or was never compared, that is
/// not read, that somebody excluded, that is on a host of the user, or whose address holds a secret. And where nothing says
/// from which place this host looks, no event gives one.
#[tokio::test(flavor = "multi_thread")]
async fn who_has_no_event() {
    let w = World::new().await;
    let (net, [named, _]) = takers().await;
    for (host, state) in [
        ("refuses", State::Refuses),
        ("silent", State::NoAnswer),
        ("unread", State::Online),
        ("home", State::Online),
        ("copy", State::Online),
        ("new", State::Online),
        ("excluded", State::Online),
        ("good", State::Online),
    ] {
        w.relay(&format!("wss://{host}.example.com"), state, NOW)
            .await;
    }
    w.relay(
        &format!("wss://secret.example.com/{PERSON}"),
        State::Online,
        NOW,
    )
    .await;
    w.sql(
        "UPDATE relay_url SET counts_as = 'copy', counts_as_id = (SELECT id FROM relay_url WHERE url LIKE '%good%') \
           WHERE url LIKE '%copy%'; \
         UPDATE relay_url SET counts_as = NULL WHERE url LIKE '%new%'; \
         UPDATE relay_url SET state = 'excluded' WHERE url LIKE '%excluded%'",
    )
    .await;
    let mut publisher = w.publisher(7, &[&named]).await;
    assert!(!publisher.misses_its_place().await);
    let publish = Arc::get_mut(&mut publisher.publish).unwrap();
    publish.monitor.as_mut().unwrap().place = Place::Auto;
    assert!(publisher.misses_its_place().await);
    w.round(&mut publisher, NOW).await;
    let events = net.counters(0).events;
    let who = events.iter().find(|e| e.kind == nip66::MONITOR).unwrap();
    assert!(!tags(who).iter().any(|t| t.starts_with("g ")));
    let about: Vec<&String> = events
        .iter()
        .filter(|e| e.kind == RELAY)
        .flat_map(|e| &e.tags[0][1..])
        .collect();
    assert_eq!(about, ["wss://good.example.com/"]);

    // What is over leaves, also when nothing is published any more.
    let mut off = w.publisher_of(Publish::default()).await;
    w.round(&mut off, NOW + 4 * HOUR).await;
    assert_eq!(
        w.count("SELECT count(*) FROM own_events WHERE kind = 30166")
            .await,
        0
    );
    assert_eq!(net.counters(0).events.len(), events.len());
}

/// Turned off, which it is until somebody turns it on: nothing is signed, and no relay gets a connection.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_goes_out_when_off() {
    let w = World::new().await;
    let (net, _) = takers().await;
    w.relay(SEEN, State::Online, NOW).await;
    let mut off = w.publisher_of(Publish::default()).await;
    off.settle(&off.routes()).await.unwrap();
    w.round(&mut off, NOW).await;
    assert_eq!(w.count("SELECT count(*) FROM own_events").await, 0);
    assert!(net.counters(0).upgrades.is_empty() && net.counters(1).upgrades.is_empty());
}

/// A relay played here: `says` gives the word after `OK true` or `OK false` to each event. The events that it got.
async fn played(says: &'static str) -> (RelayUrl, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!(
        "ws://played.example.com:{}",
        listener.local_addr().unwrap().port()
    );
    let got = Arc::new(std::sync::Mutex::new(Vec::new()));
    let keeps = Arc::clone(&got);
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let Ok(mut ws) = tokio_tungstenite::accept_async(tcp).await else {
                continue;
            };
            while let Some(Ok(Message::Text(text))) = ws.next().await {
                let sent: Value = serde_json::from_str(&text).unwrap();
                let id = sent[1]["id"].as_str().unwrap().to_owned();
                let ok = json!(["OK", id, says.is_empty(), says]);
                keeps.lock().unwrap().push(id);
                let _ = ws.send(Message::text(ok.to_string())).await;
            }
        }
    });
    (canonical(&url).unwrap(), got)
}

/// A relay that refuses all gets one event alone after each rest, and one that asks for less rests at its first word. The
/// same bytes go out again.
#[tokio::test(flavor = "multi_thread")]
async fn who_refuses_is_asked_less() {
    for (says, at_once) in [("blocked: not you", 20), ("rate-limited: slower", 1)] {
        let w = World::new().await;
        let (to, got) = played(says).await;
        for i in 0..20 {
            w.relay(&format!("wss://r{i}.example.com"), State::Online, NOW)
                .await;
        }
        let mut publisher = w.publisher(7, &[&to]).await;
        // Without the three that say who publishes: the count is of events about relays.
        publisher.round(NOW - MINUTE, NOW).await.unwrap();
        w.sql("DELETE FROM own_events WHERE kind <> 30166").await;
        let got = || got.lock().unwrap().clone();
        let mut lines = send::lines(&w.store, &w.way, &publisher.routes());
        let line = &mut lines[0];
        while line.pass(NOW).await {}
        // What was on its way when it asked for less still came.
        assert!(
            (at_once..at_once + 3).contains(&got().len()),
            "{says}: {}",
            got().len()
        );
        let before = got().len();
        assert!(!line.pass(NOW + 30_000).await);
        assert!(line.pass(NOW + 2 * MINUTE).await);
        if at_once > 1 {
            assert_eq!(got().len(), before + 1);
            assert!(got()[..before].contains(&got()[before]));
            assert!(!line.pass(NOW + 4 * MINUTE).await);
        }
        assert_eq!(
            w.count("SELECT count(*) FROM own_event_send WHERE sent_at IS NOT NULL")
                .await,
            0
        );
    }
}
