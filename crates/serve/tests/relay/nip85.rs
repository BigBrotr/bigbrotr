//! The NIP-85 events of the installation on the relay (docs/spec/nip85.md#serve): the floor set in one answer, its
//! places, and what a key with no assertion gets.

use std::cmp::Reverse;
use std::net::SocketAddr;
use std::time::Duration;

use bigbrotr_core::Event;
use bigbrotr_core::sign::{Signer, Template};
use bigbrotr_serve::relay::Limits;
use bigbrotr_store::pg::rows::own_events::{self, OwnEvent, Publication};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};
use tokio::net::TcpSocket;

use super::own::{MONITOR, full, hex_id, publish, relay, relay_with, signed, store};
use super::sync::set_of;
use super::tail::epoch;
use super::{Client, common};
use crate::record::{T0, acknowledge, arrive, database, run};

const SERVICE: u8 = 0x85;
/// The service key of the view before.
const ENDED: u8 = 0x84;
const BUSY: &str = "rate-limited: floor set busy";
/// Twice the kinds of a set of one page, and more versions than one read by their addresses takes.
const KEYS: usize = 2_100;

/// The subject number `n`.
fn subject(n: usize) -> String {
    format!("{n:064x}")
}

fn event(key: u8, kind: u16, at: u64, tags: &[&[&str]], content: &str) -> Event {
    let tags = tags.iter().map(|tag| tag.iter().map(|v| (*v).to_owned()));
    let template = Template {
        created_at: at,
        kind: bigbrotr_core::Kind(kind),
        tags: tags.map(Iterator::collect).collect(),
        content: content.to_owned(),
    };
    Signer::from_secret([key; 32])
        .unwrap()
        .sign(template, [7; 32])
}

fn assertion(n: usize, at: u64, rank: &str, content: &str) -> Event {
    let tags: [&[&str]; 2] = [&["d", &subject(n)], &["rank", rank]];
    event(SERVICE, 30_382, at, &tags, content)
}

/// The deletion of the assertion of subject `n`.
fn deletion(n: usize, at: u64) -> Event {
    let service = hex::encode(event(SERVICE, 0, 0, &[], "").pubkey.0);
    let a = format!("30382:{service}:{}", subject(n));
    event(SERVICE, 5, at, &[&["a", &a], &["k", "30382"]], "")
}

/// Puts `events` at their addresses, as the signing of maintain does.
async fn sign(db: &TempDb, events: &[(String, &Event)]) {
    let rows = events
        .iter()
        .map(|(addr, event)| OwnEvent::of(Publication::Nip85, event, addr.clone(), None));
    let rows: Vec<OwnEvent> = rows.collect();
    let taken = own_events::put_all(db.postgres(), &rows, &[])
        .await
        .unwrap();
    assert_eq!(taken, u64::try_from(events.len()).unwrap());
}

fn at(n: usize) -> String {
    format!("30382:{}", subject(n))
}

/// `events` as an answer has them: newest first, the lower id first in one second.
fn answer(mut events: Vec<&Event>) -> Vec<String> {
    events.sort_by_key(|e| (Reverse(e.created_at), e.id));
    events.into_iter().map(hex_id).collect()
}

/// The view of `KEYS` subjects: 50 have an assertion of the second run, the others all one second.
struct World {
    db: TempDb,
    floor: Vec<Event>,
    /// Of subjects that have left the floor set.
    deletions: Vec<Event>,
    profile: Event,
}

impl World {
    fn all(&self) -> Vec<&Event> {
        let rest = self.deletions.iter().chain([&self.profile]);
        self.floor.iter().chain(rest).collect()
    }
}

async fn world() -> World {
    let db = database().await;
    let (first, second) = (T0 + 86_400, T0 + 2 * 86_400);
    let of = |n: usize| if n < 50 { second } else { first };
    let world = World {
        floor: (0..KEYS).map(|n| assertion(n, of(n), "7", "")).collect(),
        deletions: (KEYS..KEYS + 3).map(|n| deletion(n, second)).collect(),
        profile: event(SERVICE, 0, second, &[], "{}"),
        db,
    };
    let World {
        db,
        floor,
        deletions,
        profile,
    } = &world;
    let mut rows: Vec<(String, &Event)> = (0..).map(at).zip(floor).collect();
    rows.extend((KEYS..).map(at).zip(deletions));
    rows.push(("0:".to_owned(), profile));
    sign(db, &rows).await;
    publish(db, &signed(MONITOR, 10_166, T0 + 1_000, None, "x")).await;
    world
}

/// The key that signs for `key`, in hex.
fn key(key: u8) -> String {
    hex::encode(event(key, 0, 0, &[], "").pubkey.0)
}

/// The events of the answer of `filters`, each with its bytes, and the message after them.
async fn texts(client: &mut Client, filters: &[Value]) -> (Vec<String>, Value) {
    client.ask("REQ", filters).await;
    let mut texts = Vec::new();
    loop {
        let text = client.text().await.unwrap();
        match text.strip_prefix(r#"["EVENT","s","#) {
            Some(event) => texts.push(event.strip_suffix(']').unwrap().to_owned()),
            None => {
                client.send(&json!(["CLOSE", "s"])).await;
                return (texts, serde_json::from_str(&text).unwrap());
            }
        }
    }
}

// Property (`nip85::floor_set_complete`): a filter of the service key with no `limit` gets the whole floor set in one
// answer, each event with its stored bytes, also where more than a page of them has one second; a `limit` gives the
// newest, at most 500; a filter that names another author too has the default `limit`. `COUNT` and NIP-77 have the same
// set. Source of truth: the events signed here and docs/spec/nip85.md#serve.
#[tokio::test(flavor = "multi_thread")]
async fn floor_set_complete() {
    let w = world().await;
    let mut client = Client::open(relay(&w.db, full(), true).await).await;
    let service = key(SERVICE);
    let floor = json!({ "authors": [service], "kinds": [30382] });
    let (got, end) = texts(&mut client, std::slice::from_ref(&floor)).await;
    let mut want: Vec<&Event> = w.floor.iter().collect();
    want.sort_by_key(|e| (Reverse(e.created_at), e.id));
    let bytes = want.iter().map(|e| String::from_utf8(e.to_json()).unwrap());
    assert!(got == bytes.collect::<Vec<_>>(), "{} events", got.len());
    assert_eq!(end, json!(["EOSE", "s", ["finish"]]));

    let floor_ids = answer(want);
    let since = T0 + 2 * 86_400;
    let changed = w.floor.iter().filter(|e| e.created_at >= since).collect();
    for (more, want) in [
        (json!({}), answer(w.all())),
        (json!({ "kinds": [30382], "since": since }), answer(changed)),
        (
            json!({ "kinds": [5] }),
            answer(w.deletions.iter().collect()),
        ),
        (json!({ "kinds": [0] }), vec![hex_id(&w.profile)]),
    ] {
        let mut filter = more;
        filter["authors"] = json!([service]);
        let (got, end) = client.req(std::slice::from_ref(&filter)).await;
        assert!(got == want, "{filter}: {} events", got.len());
        assert_eq!(end[2], json!(["finish"]), "{filter}");
        let n = json!(["COUNT", "s", { "count": want.len() }]);
        assert_eq!(client.count(std::slice::from_ref(&filter)).await, n);
        let mut ids = want;
        ids.sort_unstable();
        assert!(set_of(&mut client, &filter).await == ids, "{filter}");
    }
    for (more, n) in [
        (json!({ "limit": 10 }), 10),
        (json!({ "limit": 5_000 }), 500),
        (json!({ "authors": [service, "44".repeat(32)] }), 100),
    ] {
        let mut filter = floor.clone();
        for (name, value) in more.as_object().unwrap() {
            filter[name] = value.clone();
        }
        let (got, end) = client.req(std::slice::from_ref(&filter)).await;
        assert!(got == floor_ids[..n], "{filter}: {} events", got.len());
        assert_eq!(end[2], json!(["more"]), "{filter}");
    }
}

// Property (`nip85::no_event_below_floor`): a subject with no assertion gets no event and no refusal: one below the floor,
// one of no graph, a value that is no key, and one that has left the floor set, whose old assertion a relay gave back to
// the record. What the record has of the key, copies and another version, is in no answer to a filter that names the key,
// alone or beside another author, whose events are there: neither an event more nor one less. Source of truth:
// docs/spec/nip85.md#serve, docs/spec/api.md#archive-relay ("Own events") and the events of this test.
#[tokio::test(flavor = "multi_thread")]
async fn no_event_below_floor() {
    let w = world().await;
    let gone = assertion(KEYS, T0 + 86_400, "9", "");
    let newer = assertion(60, T0 + 5 * 86_400, "9", "");
    let of_another = signed(0x44, 1, T0 + 2 * 86_400, None, "x");
    store(
        &w.db,
        &[
            &gone,
            &newer,
            &of_another,
            &w.floor[60],
            &w.floor[70],
            &w.deletions[0],
            &w.profile,
        ],
    )
    .await;
    run(
        &w.db,
        &format!(
            "INSERT INTO current SELECT 30382, unhex('{}'), '{}', ({}, bitNot(toFixedString(unhex('{}'), 32))), 2",
            key(SERVICE),
            subject(60),
            newer.created_at,
            hex_id(&newer)
        ),
    )
    .await;
    let mut client = Client::open(relay(&w.db, full(), true).await).await;
    let of = |values: &[&str]| json!({ "authors": [key(SERVICE)], "kinds": [30382], "#d": values });
    let upper = subject(0xabc).to_uppercase();
    for value in [
        &subject(KEYS + 9),
        &"ee".repeat(32),
        "x",
        "",
        &upper,
        &subject(KEYS),
    ] {
        let (got, end) = client.req(&[of(&[value])]).await;
        assert_eq!(
            (got.len(), &end),
            (0, &json!(["EOSE", "s", ["finish"]])),
            "{value}"
        );
    }
    let asked = [&subject(3), &subject(70), &subject(KEYS + 9), &subject(60)];
    let (got, _) = client.req(&[of(&asked.map(String::as_str))]).await;
    let [three, sixty, seventy] = [3, 60, 70].map(|n| &w.floor[n]);
    assert_eq!(got, answer(vec![three, sixty, seventy]));
    // each id of the set is served by its id
    let by_id = json!({ "ids": [hex_id(sixty), hex_id(seventy)] });
    let (got, _) = client.req(std::slice::from_ref(&by_id)).await;
    assert_eq!(got, answer(vec![sixty, seventy]));

    let whole = json!({ "authors": [key(SERVICE)] });
    let beside = json!({ "authors": [key(SERVICE), hex::encode(of_another.pubkey.0)] });
    for (filter, more, most) in [
        (whole, vec![], usize::MAX),
        (beside, vec![&of_another], 100),
    ] {
        let mut want = answer([w.all(), more].concat());
        let n = json!(["COUNT", "s", { "count": want.len() }]);
        assert_eq!(client.count(std::slice::from_ref(&filter)).await, n);
        let all = [filter.clone(), json!({ "kinds": [30_383] })];
        assert_eq!(client.count(&all).await, n, "with a filter beside it");
        let (got, _) = client.req(std::slice::from_ref(&filter)).await;
        let first = &want[..want.len().min(most)];
        assert!(got == first, "{filter}: {} events", got.len());
        want.sort_unstable();
        assert!(set_of(&mut client, &filter).await == want, "{filter}");
    }
}

/// A floor set of 8 MB, more than the sockets hold: an answer waits for a client that does not read.
async fn long_world() -> (TempDb, Value, usize) {
    const LONG: usize = 2_000;
    let db = database().await;
    let long = "x".repeat(4_000);
    let events: Vec<Event> = (0..LONG).map(|n| assertion(n, T0, "7", &long)).collect();
    let rows: Vec<(String, &Event)> = (0..).map(at).zip(&events).collect();
    sign(&db, &rows).await;
    let floor = json!({ "authors": [key(SERVICE)], "kinds": [30382] });
    (db, floor, LONG)
}

/// A client with the address 10.0.0.`host` whose system takes few bytes that it does not read.
async fn slow_from(host: u8, addr: SocketAddr) -> Client {
    let socket = TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(8 * 1024).unwrap();
    let stream = socket.connect(addr).await.unwrap();
    let from = format!("10.0.0.{host}");
    let headers = [("x-forwarded-for", from.as_str())];
    Client::over(stream, addr, &headers).await.unwrap()
}

// Property (`relay::floor_set_slots`): of three clients of three addresses that ask for the floor set at once two get it,
// whole, and one the reason with the wait; an address with one of the places gets no second one, while a client of
// another address has the free place. The count, the set of NIP-77, the named subjects, a `limit`, the kind 0 and another
// author beside the key need no place. Source of truth: docs/spec/nip85.md#serve ("The places"). A place is held by a
// client that has the first event and does not read on.
#[tokio::test(flavor = "multi_thread")]
async fn floor_set_slots() {
    let start = Limits::START;
    let times = [
        start.floor_set_wait,
        start.floor_set_page,
        start.floor_set_time,
    ];
    assert_eq!(
        (start.floor_sets, times.map(|time| time.as_secs())),
        (2, [10, 30, 300])
    );
    let (db, floor, n) = long_world().await;
    let limits = |floor_sets| Limits {
        floor_sets,
        floor_set_wait: Duration::from_secs(1),
        ..Limits::START
    };
    let addr = relay_with(&db, full(), true, limits(2)).await;
    let ask = async |host: u8| {
        let mut client = slow_from(host, addr).await;
        client.ask("REQ", std::slice::from_ref(&floor)).await;
        let first = client.next().await;
        (client, first)
    };
    let busy = json!(["CLOSED", "s", BUSY, "1000"]);
    let (mut one, first) = ask(1).await;
    assert_eq!(first[0], "EVENT");
    assert_eq!(ask(1).await.1, busy, "a second place for one address");
    let (mut two, first) = ask(2).await;
    assert_eq!(first[0], "EVENT");
    assert_eq!(ask(3).await.1, busy, "a third place");
    for client in [&mut one, &mut two] {
        let (rest, end) = client.events("s").await;
        assert_eq!((rest.len(), &end[0]), (n - 1, &json!("EOSE")));
    }
    // the places are free again
    assert_eq!(ask(3).await.1[0], "EVENT");

    let mut client = Client::open(relay_with(&db, full(), true, limits(0)).await).await;
    let (_, refused) = client.req(std::slice::from_ref(&floor)).await;
    assert_eq!(refused[2], BUSY);
    let count = client.count(std::slice::from_ref(&floor)).await;
    assert_eq!(count[2]["count"], n);
    assert_eq!(set_of(&mut client, &floor).await.len(), n);
    for (name, value, n) in [
        ("#d", json!([subject(1), subject(2)]), 2),
        ("limit", json!(20), 20),
        ("kinds", json!([0]), 0),
        ("authors", json!([key(SERVICE), "44".repeat(32)]), 100),
    ] {
        let mut filter = floor.clone();
        filter[name] = value;
        let (got, end) = client.req(&[filter]).await;
        assert_eq!((got.len(), &end[0]), (n, &json!("EOSE")), "{name}");
    }
}

// Property: a client that does not read the floor set that it asked for loses its place, and its subscription with the
// reason, after the time of a page, and after the time of the whole answer where its pages have more; the connection
// stays, and the next in line gets the set. Source of truth: docs/spec/nip85.md#serve ("The places").
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_client_loses_its_place() {
    let (db, floor, n) = long_world().await;
    let hour = Duration::from_secs(3_600);
    for (page, whole) in [
        (Duration::from_secs(5), hour),
        (hour, Duration::from_secs(5)),
    ] {
        let limits = Limits {
            floor_sets: 1,
            floor_set_wait: Duration::from_secs(60),
            floor_set_page: page,
            floor_set_time: whole,
            ..Limits::START
        };
        let addr = relay_with(&db, full(), true, limits).await;
        let mut slow = slow_from(1, addr).await;
        slow.ask("REQ", std::slice::from_ref(&floor)).await;
        // the first event is there, so it has the place
        assert_eq!(slow.next().await[0], "EVENT");
        let mut other = slow_from(2, addr).await;
        other.ask("REQ", std::slice::from_ref(&floor)).await;
        // the other one has the place now, and holds it until it reads
        assert_eq!(other.next().await[0], "EVENT");
        let (got, end) = slow.events("s").await;
        assert!(got.len() < n - 1, "{}", got.len());
        assert_eq!(end, json!(["CLOSED", "s", "error: slow consumer"]));
        let one = json!({ "authors": [key(SERVICE)], "#d": [subject(1)] });
        assert_eq!(slow.req(&[one]).await.0.len(), 1);
    }
}

// Property: a subscription that got the whole floor set does not get a copy of an event of it when that comes back from a
// relay, also long after its history, and gets an assertion that is newer than the set. Source of truth:
// docs/spec/nip85.md#serve ("The places") and the order in which this test acknowledges the epochs.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_of_the_set_is_not_sent_again() {
    let db = database().await;
    let floor: Vec<Event> = (0..3).map(|n| assertion(n, T0, "7", "")).collect();
    let rows: Vec<(String, &Event)> = (0..).map(at).zip(&floor).collect();
    sign(&db, &rows).await;
    acknowledge(&db, &[epoch(0)]).await;
    let mut client = Client::open(relay(&db, full(), true).await).await;
    client
        .ask("REQ", &[json!({ "authors": [key(SERVICE)] })])
        .await;
    assert_eq!(client.events("s").await.0.len(), 3);

    // the first one is past the time for which a history keeps its ids
    let of_another = signed(0x44, 1, T0, None, "x");
    store(&db, &[&of_another]).await;
    let of = |event: &Event| format!("id = unhex('{}')", hex_id(event));
    arrive(&db, &epoch(60_000).to_string(), &of(&of_another)).await;
    let newer = assertion(1, T0 + 86_400, "8", "");
    store(&db, &[&floor[1], &newer]).await;
    let both = format!("{} OR {}", of(&floor[1]), of(&newer));
    arrive(&db, &epoch(61_000).to_string(), &both).await;
    let event = client.next().await;
    assert_eq!(
        (&event[0], &event[2]["id"]),
        (&json!("EVENT"), &json!(hex_id(&newer)))
    );
    client.send(&json!(["REQ", "t", { "limit": 0 }])).await;
    assert_eq!(client.next().await[0], "EOSE");
}

// Property: a `COUNT` of several filters holds no more ids than a third of the records that the memory of the sessions of
// NIP-77 has room for, and says so; each filter alone is counted in the engine, whatever that memory is. Source of truth:
// docs/spec/api.md#archive-relay ("The memory of the sessions").
#[tokio::test(flavor = "multi_thread")]
async fn a_count_has_the_memory_of_the_sessions() {
    let db = database().await;
    let floor: Vec<Event> = (0..11).map(|n| assertion(n, T0, "7", "")).collect();
    let rows: Vec<(String, &Event)> = (0..).map(at).zip(&floor).collect();
    sign(&db, &rows).await;
    let set = |kinds: &[u16]| json!({ "authors": [key(SERVICE)], "kinds": kinds });
    for (records, answer) in [
        (33, json!(["COUNT", "s", { "count": 11 }])),
        (
            32,
            json!([
                "CLOSED",
                "s",
                "blocked: the filters have more than 10 events together; count them one by one"
            ]),
        ),
    ] {
        let limits = Limits::with_sessions_in(records * 40);
        let addr = relay_with(&db, full(), true, limits).await;
        let mut client = Client::open(addr).await;
        let several = [set(&[30_382]), set(&[5, 30_382])];
        assert_eq!(client.count(&several).await, answer);
        let one = client.count(&several[..1]).await;
        assert_eq!(one[2]["count"], 11);
    }
}

// Property (`relay::nip11_lists_85`): the document lists NIP-85 while events of a service key are stored, and with the
// publication off neither the document nor an answer has any of them. The last events of a view that ended are served.
// Source of truth: docs/spec/nip85.md#serve and #signing ("The end of a view").
#[tokio::test(flavor = "multi_thread")]
async fn nip11_lists_85() {
    let db = database().await;
    let lists = async |addr: SocketAddr| {
        let accept = ["accept: application/nostr+json"];
        let document = common::send(addr, "GET", "/relay", &accept, "").await;
        let document: Value = serde_json::from_slice(&document.body).unwrap();
        assert!(document.get("self").is_none(), "{document}");
        let nips = document["supported_nips"].as_array().unwrap();
        (nips.contains(&json!(85)), nips.contains(&json!(66)))
    };
    assert_eq!(lists(relay(&db, full(), true).await).await, (false, false));

    let vanish = event(ENDED, 62, T0, &[&["relay", "ALL_RELAYS"]], "");
    let last = event(ENDED, 0, T0 + 1, &[], "{}");
    let rows = [("62:".to_owned(), &vanish), ("0:".to_owned(), &last)];
    let until = Some(std::time::SystemTime::now() + Duration::from_secs(3_600));
    let rows = rows.map(|(addr, event)| OwnEvent::of(Publication::Nip85, event, addr, until));
    own_events::put_all(db.postgres(), &rows, &[])
        .await
        .unwrap();
    let addr = relay(&db, full(), true).await;
    assert_eq!(lists(addr).await, (true, false));
    let of_ended = json!({ "authors": [key(ENDED)] });
    let (got, _) = Client::open(addr)
        .await
        .req(std::slice::from_ref(&of_ended))
        .await;
    assert_eq!(got, [hex_id(&last), hex_id(&vanish)]);

    let off = relay(&db, full(), false).await;
    assert_eq!(lists(off).await, (false, false));
    assert_eq!(Client::open(off).await.req(&[of_ended]).await.0, [""; 0]);
}
