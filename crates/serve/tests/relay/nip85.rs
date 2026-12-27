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
use super::{Client, common};
use crate::record::{T0, database, run};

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
// the record. The copies that came back are no second event, neither in an answer nor in a set. A newer version in the
// record, signed before a restore, takes the place of the own one. Source of truth: docs/spec/nip85.md#serve,
// docs/spec/api.md#archive-relay ("Own events") and the events of this test.
#[tokio::test(flavor = "multi_thread")]
async fn no_event_below_floor() {
    let w = world().await;
    let gone = assertion(KEYS, T0 + 86_400, "9", "");
    let newer = assertion(60, T0 + 5 * 86_400, "9", "");
    store(
        &w.db,
        &[
            &gone,
            &newer,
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
    assert_eq!(got, answer(vec![&w.floor[3], &w.floor[70], &newer]));

    let whole = json!({ "authors": [key(SERVICE)] });
    let mut want: Vec<&Event> = w.all();
    want.retain(|e| e.id != w.floor[60].id);
    want.push(&newer);
    let mut want = answer(want);
    let (got, _) = client.req(std::slice::from_ref(&whole)).await;
    assert!(got == want, "{} events", got.len());
    let n = json!(["COUNT", "s", { "count": want.len() }]);
    assert_eq!(client.count(std::slice::from_ref(&whole)).await, n);
    want.sort_unstable();
    assert!(set_of(&mut client, &whole).await == want);
}

// Property (`relay::floor_set_slots`): of three clients that ask for the floor set at once two get it, and one the reason
// with the wait. What reads the whole set holds a place, a `COUNT` and a NIP-77 set too; the named subjects, a `limit`,
// the kind 0 and another author beside the key need none. Source of truth: docs/spec/nip85.md#serve (2 places, 10 s). The
// reads stand still at a table lock of PostgreSQL until the third client has its answer.
#[tokio::test(flavor = "multi_thread")]
async fn floor_set_slots() {
    assert_eq!(
        (Limits::START.floor_sets, Limits::START.floor_set_wait),
        (2, Duration::from_secs(10))
    );
    let w = world().await;
    let limits = |floor_sets| Limits {
        floor_sets,
        floor_set_wait: Duration::from_secs(1),
        ..Limits::START
    };
    let floor = json!({ "authors": [key(SERVICE)], "kinds": [30382] });
    let addr = relay_with(&w.db, full(), true, limits(2)).await;
    let mut clients = Vec::new();
    for _ in 0..3 {
        clients.push(Client::open(addr).await);
    }
    // the first read, so that nothing but the lock holds the next ones
    clients[0].req(&[json!({ "kinds": [1] })]).await;
    let lock = "BEGIN; LOCK TABLE marked_day IN ACCESS EXCLUSIVE MODE";
    w.db.postgres().batch_execute(lock).await.unwrap();
    for client in &mut clients {
        client.ask("REQ", std::slice::from_ref(&floor)).await;
    }
    let mut running = Vec::new();
    for client in &mut clients {
        running.push(Box::pin(client.events("s")));
    }
    let ((none, refused), _, running) = futures_util::future::select_all(running).await;
    assert_eq!(
        (none.len(), refused),
        (0, json!(["CLOSED", "s", BUSY, "1000"]))
    );
    w.db.postgres().batch_execute("COMMIT").await.unwrap();
    for (got, end) in futures_util::future::join_all(running).await {
        assert_eq!((got.len(), &end[0]), (KEYS, &json!("EOSE")));
    }
    // the places are free again
    assert_eq!(
        clients[0].count(std::slice::from_ref(&floor)).await[2]["count"],
        KEYS
    );

    let mut client = Client::open(relay_with(&w.db, full(), true, limits(0)).await).await;
    let (_, refused) = client.req(std::slice::from_ref(&floor)).await;
    assert_eq!(refused[2], BUSY);
    assert_eq!(client.count(std::slice::from_ref(&floor)).await[2], BUSY);
    client
        .send(&json!(["NEG-OPEN", "n", floor, "6100000200"]))
        .await;
    assert_eq!(client.next().await, json!(["NEG-ERR", "n", BUSY]));
    for (name, value, n) in [
        ("#d", json!([subject(1), subject(2)]), 2),
        ("limit", json!(20), 20),
        ("kinds", json!([0]), 1),
        ("authors", json!([key(SERVICE), "44".repeat(32)]), 100),
    ] {
        let mut filter = floor.clone();
        filter[name] = value;
        assert_eq!(client.req(&[filter]).await.0.len(), n, "{name}");
    }
}

// Property: a client that does not read the floor set that it asked for loses its place after the time of a page, and its
// subscription with the reason; the connection stays. Source of truth: docs/spec/nip85.md#serve and the 8 MB of events of
// this test, more than the sockets hold.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_client_loses_its_place() {
    let db = database().await;
    let long = "x".repeat(4_000);
    let events: Vec<Event> = (0..2_000).map(|n| assertion(n, T0, "7", &long)).collect();
    let rows: Vec<(String, &Event)> = (0..).map(at).zip(&events).collect();
    sign(&db, &rows).await;
    let limits = Limits {
        floor_sets: 1,
        floor_set_wait: Duration::from_secs(60),
        floor_set_page: Duration::from_secs(5),
        ..Limits::START
    };
    let addr = relay_with(&db, full(), true, limits).await;
    let floor = json!({ "authors": [key(SERVICE)], "kinds": [30382] });
    let socket = TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(8 * 1024).unwrap();
    let mut slow = Client::over(socket.connect(addr).await.unwrap(), addr, &[])
        .await
        .unwrap();
    slow.ask("REQ", std::slice::from_ref(&floor)).await;
    // the first event is there, so it has the place
    assert_eq!(slow.next().await[0], "EVENT");
    let mut other = Client::open(addr).await;
    assert_eq!(other.req(std::slice::from_ref(&floor)).await.0.len(), 2_000);
    let (got, end) = slow.events("s").await;
    assert!(got.len() < 1_999, "{}", got.len());
    assert_eq!(end, json!(["CLOSED", "s", "error: slow consumer"]));
    let one = json!({ "authors": [key(SERVICE)], "#d": [subject(1)] });
    assert_eq!(slow.req(&[one]).await.0, [hex_id(&events[1])]);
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

    let to = "wss://push.example.com";
    let vanish = event(ENDED, 62, T0, &[&["relay", to]], "");
    let last = event(ENDED, 0, T0 + 1, &[], "{}");
    let rows = [(format!("62:{to}"), &vanish), ("0:".to_owned(), &last)];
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
