//! The events of the restricted kinds go to a party of them (docs/spec/api.md#restricted-events).

use std::sync::Arc;
use std::time::SystemTime;

use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::sign::Template;
use bigbrotr_core::{Event, Kind, Level};
use bigbrotr_store::pg::rows::marked_day::{self, Locator};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use super::auth::{URL, answer, now, private, prove, signer};
use super::own::{MONITOR, full, hex_id, publish, relay, signed, store};
use super::sync::set_of;
use super::tail::epoch;
use super::{Client, start};
use crate::record::{INS, T0, acknowledge, arrive, database, run};

/// The secrets of the keys of these tests.
const ALICE: u8 = 1;
const BOB: u8 = 2;
const CAROL: u8 = 3;

/// An event of `by` with a `p` tag of each of `to`.
fn event(kind: u16, by: u8, to: &[u8], at: u64) -> Event {
    let p = |key: &u8| vec!["p".to_owned(), hex::encode(signer(*key).public_key().0)];
    let tags = to
        .iter()
        .map(p)
        .chain([vec!["d".to_owned(), at.to_string()]]);
    let event = Template {
        created_at: T0 + at,
        kind: Kind(kind),
        tags: tags.collect(),
        content: "text".to_owned(),
    };
    signer(by).sign(event, [7; 32])
}

/// The ids of `events`, in the order given.
fn ids(events: &[&Event]) -> Vec<String> {
    events.iter().map(|e| hex_id(e)).collect()
}

fn refused(answer: &Value, verb: &str) {
    assert_eq!(answer[0], verb, "{answer}");
    let why = answer[2].as_str().unwrap();
    assert!(
        why.starts_with("auth-required: ") && why.contains("1059"),
        "{why}"
    );
}

async fn add(client: &mut Client, key: u8) {
    let event = answer(&client.challenge, URL, &signer(key), now());
    assert_eq!(prove(client, &event).await, (true, String::new()));
}

/// Two notes, and restricted events between the keys: each has another party.
struct World {
    db: TempDb,
    note: Event,
    to_alice: Event,
    /// `p` tags of Carol, then Alice.
    to_both: Event,
    by_alice: Event,
    /// The data of an application that Alice stored.
    data: Event,
    to_carol: Event,
}

async fn world() -> World {
    let world = World {
        db: database().await,
        note: event(1, BOB, &[ALICE], 10),
        to_alice: event(1059, BOB, &[ALICE], 20),
        to_both: event(1059, BOB, &[CAROL, ALICE], 30),
        by_alice: event(4, ALICE, &[BOB], 40),
        data: event(30078, ALICE, &[], 50),
        to_carol: event(1059, BOB, &[CAROL], 60),
    };
    let World {
        db,
        note,
        to_alice,
        to_both,
        by_alice,
        data,
        to_carol,
    } = &world;
    store(db, &[note, to_alice, to_both, by_alice, data, to_carol]).await;
    world
}

// Property: a filter that names a restricted kind is refused to a connection that has proven no key, alone and beside an
// open kind, for `REQ`, `COUNT` and NIP-77, whether such events are stored or not; the same connection can prove its key
// and ask again. A filter that names none gets the open events with the messages that it would get if no restricted event
// were stored. Source of truth: docs/spec/api.md#restricted-events, NIP-42, and for "as if" the answer for ids that no
// event has.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_hears_of_them() {
    let world = world().await;
    let addr = relay(&world.db, full(), false).await;
    let mut client = Client::open(addr).await;
    for kinds in [json!([1059]), json!([1, 1059]), json!([78, 1059, 9])] {
        let filter = json!({ "kinds": kinds });
        for verb in ["REQ", "COUNT"] {
            client.ask(verb, std::slice::from_ref(&filter)).await;
            refused(&client.next().await, "CLOSED");
            client
                .ask(verb, &[json!({ "kinds": [1] }), filter.clone()])
                .await;
            refused(&client.next().await, "CLOSED");
        }
        client
            .send(&json!(["NEG-OPEN", "n", filter, "6100000200"]))
            .await;
        refused(&client.next().await, "NEG-ERR");
    }

    let hidden = json!({ "ids": ids(&[&world.to_alice, &world.data, &world.by_alice]) });
    let unknown = json!({ "ids": ["ab".repeat(32), "cd".repeat(32), "ef".repeat(32)] });
    let mut answers = Vec::new();
    for filter in [hidden, unknown] {
        let mut limited = filter.clone();
        limited["limit"] = json!(1);
        client
            .send(&json!(["NEG-OPEN", "n", filter, "6100000200"]))
            .await;
        let set = client.next().await;
        assert_eq!(set[0], "NEG-MSG");
        client.send(&json!(["NEG-CLOSE", "n"])).await;
        let (got, end) = client.req(std::slice::from_ref(&filter)).await;
        assert!(got.is_empty());
        let cut = client.req(&[limited]).await.1;
        answers.push([set, end, cut, client.count(&[filter]).await]);
    }
    assert_eq!(answers[0], answers[1]);

    let all = [json!({ "limit": 1 })];
    let (got, end) = client.req(&all).await;
    assert_eq!((got, &end[2]), (ids(&[&world.note]), &json!(["finish"])));
    assert_eq!(client.count(&[json!({})]).await[2], json!({ "count": 1 }));
    let (got, _) = client
        .req(&[json!({ "#p": [hex::encode(signer(ALICE).public_key().0)] })])
        .await;
    assert_eq!(got, ids(&[&world.note]));
    add(&mut client, CAROL).await;
    let (got, _) = client.req(&[json!({ "kinds": [1059] })]).await;
    assert_eq!(got, ids(&[&world.to_carol, &world.to_both]));
}

// Property: while the locator of the ids is not complete, an id of a hidden event gets the same refusal as an id that no
// event has, and an id that is found is answered. Source of truth: docs/spec/api.md#restricted-events ("as if no such
// event were stored") and the answer for the unknown id.
#[tokio::test(flavor = "multi_thread")]
async fn hidden_id_beside_a_gap() {
    let world = world().await;
    let marked = marked_day::mark(
        world.db.postgres(),
        Locator::IdIndex,
        INS,
        SystemTime::now(),
    );
    marked.await.unwrap();
    let addr = relay(&world.db, full(), false).await;
    let mut client = Client::open(addr).await;
    let mut said = Vec::new();
    for id in [hex_id(&world.to_alice), "ab".repeat(32)] {
        let filter = [json!({ "ids": [id] })];
        let (got, end) = client.req(&filter).await;
        assert!(got.is_empty() && end[0] == "CLOSED", "{end}");
        said.push([end, client.count(&filter).await]);
    }
    assert_eq!(said[0], said[1]);
    let note = [json!({ "ids": [hex_id(&world.note)] })];
    assert_eq!(client.req(&note).await.0, ids(&[&world.note]));
}

// Property: each proven key of a connection counts. One that is a party of nothing gets an empty answer, not a refusal;
// with the key of Alice beside it the connection reads what she signed and what names her, also as the second `p` tag, by
// kind, by id, with no `kinds`, and in one list with the open events; `COUNT` and the set of NIP-77 say the same. What
// names Carol alone stays hidden. An eleventh key is refused. Source of truth: the events of `world` and the rule of
// docs/spec/api.md#restricted-events, by hand.
#[tokio::test(flavor = "multi_thread")]
async fn a_party_reads_its_events() {
    let world = world().await;
    let World {
        note,
        to_alice,
        to_both,
        by_alice,
        data,
        to_carol,
        ..
    } = &world;
    let addr = relay(&world.db, full(), false).await;
    let mut client = Client::open(addr).await;
    add(&mut client, 9).await;
    let kinds = json!({ "kinds": [4, 78, 1059, 30078] });
    let (got, end) = client.req(std::slice::from_ref(&kinds)).await;
    assert_eq!((got, end), (Vec::new(), json!(["EOSE", "s", ["finish"]])));
    let count = client.count(std::slice::from_ref(&kinds)).await;
    assert_eq!(count[2], json!({ "count": 0 }));

    add(&mut client, ALICE).await;
    let alice = hex::encode(signer(ALICE).public_key().0);
    let bob = hex::encode(signer(BOB).public_key().0);
    let named = ids(&[to_carol, to_both, data]);
    for (filter, want) in [
        (kinds, ids(&[data, by_alice, to_both, to_alice])),
        (json!({ "kinds": [1059] }), ids(&[to_both, to_alice])),
        (
            json!({ "kinds": [1059, 1] }),
            ids(&[to_both, to_alice, note]),
        ),
        (json!({}), ids(&[data, by_alice, to_both, to_alice, note])),
        (json!({ "authors": [alice] }), ids(&[data, by_alice])),
        (json!({ "kinds": [4], "#p": [bob] }), ids(&[by_alice])),
        (
            json!({ "authors": [bob], "#p": [alice] }),
            ids(&[to_both, to_alice, note]),
        ),
        (json!({ "ids": named }), ids(&[data, to_both])),
    ] {
        let (got, end) = client.req(std::slice::from_ref(&filter)).await;
        assert_eq!((&got, &end[2]), (&want, &json!(["finish"])), "{filter}");
        let count = client.count(std::slice::from_ref(&filter)).await;
        assert_eq!(count[2], json!({ "count": want.len() }), "{filter}");
    }
    let (got, end) = client.req(&[json!({ "limit": 3 })]).await;
    assert_eq!(
        (got, &end[2]),
        (ids(&[data, by_alice, to_both]), &json!(["more"]))
    );
    let mut all = ids(&[note, to_alice, to_both, by_alice, data]);
    all.sort();
    assert_eq!(set_of(&mut client, &json!({})).await, all);

    for key in 20..28 {
        add(&mut client, key).await;
    }
    add(&mut client, ALICE).await;
    let last = answer(&client.challenge, URL, &signer(28), now());
    let (is_taken, why) = prove(&mut client, &last).await;
    assert!(!is_taken && why.starts_with("blocked: "), "{why}");
}

// Property: a subscription is read for the keys that were proven when it was opened: one from before an AUTH gets no
// restricted event after it, one from after it gets those of its party as they arrive, and an event of others is sent to
// neither. Source of truth: docs/spec/api.md#restricted-events ("An AUTH in the middle"), and the events of this test.
#[tokio::test(flavor = "multi_thread")]
async fn live_tail_of_a_party() {
    let db = database().await;
    let base = epoch(0);
    acknowledge(&db, &[base]).await;
    let addr = relay(&db, full(), false).await;
    let mut client = Client::open(addr).await;
    let open = async |client: &mut Client, sub: &str| {
        client.send(&json!(["REQ", sub, { "limit": 0 }])).await;
        assert_eq!(client.next().await, json!(["EOSE", sub]));
    };
    open(&mut client, "before").await;
    add(&mut client, ALICE).await;
    open(&mut client, "after").await;

    let events = [
        event(1059, BOB, &[CAROL], 1),
        event(1059, BOB, &[CAROL, ALICE], 2),
        event(1, BOB, &[], 3),
        event(30078, ALICE, &[], 4),
    ];
    for (n, e) in events.iter().enumerate() {
        store(&db, &[e]).await;
        let number = base + 10 + u64::try_from(n).unwrap();
        let is = format!("id = unhex('{}')", hex_id(e));
        arrive(&db, &number.to_string(), &is).await;
    }
    let [_, to_both, note, data] = &events;
    let mut got = [Vec::new(), Vec::new()];
    for _ in 0..4 {
        let message = client.next().await;
        let id = message[2]["id"].as_str().unwrap().to_owned();
        got[usize::from(message[1] == "after")].push(id);
    }
    assert_eq!(got, [ids(&[note]), ids(&[to_both, note, data])]);
    assert_eq!(client.count(&[json!({ "kinds": [1] })]).await[0], "COUNT");
}

// Property: the own events of the installation go to everyone, and a restricted event that its key signed elsewhere goes
// to that key alone. Source of truth: docs/spec/api.md#restricted-events and #archive-relay ("Own events").
#[tokio::test(flavor = "multi_thread")]
async fn events_of_the_installation() {
    let db = database().await;
    let announcement = signed(MONITOR, 10_166, T0 + 1, None, "x");
    let settings = signed(MONITOR, 30_078, T0 + 2, Some("settings"), "x");
    publish(&db, &announcement).await;
    store(&db, &[&settings]).await;
    let addr = relay(&db, full(), true).await;
    let mut client = Client::open(addr).await;
    let by = [json!({ "authors": [hex::encode(settings.pubkey.0)] })];
    let named = [json!({ "ids": ids(&[&settings, &announcement]) })];
    for filter in [&by, &named] {
        assert_eq!(client.req(filter).await.0, ids(&[&announcement]));
        assert_eq!(client.count(filter).await[2], json!({ "count": 1 }));
    }
    add(&mut client, MONITOR).await;
    for filter in [&by, &named] {
        assert_eq!(client.req(filter).await.0, ids(&[&settings, &announcement]));
        assert_eq!(client.count(filter).await[2], json!({ "count": 2 }));
    }
}

// Property: a kind that the installation stores without its content is refused before a key is asked for; an event of a
// party that is stored so is served to nobody. A token opens a `private` installation and proves no key; a key that its
// file does not list is a party beside the token, and alone opens nothing. Source of truth:
// docs/spec/api.md#restricted-events and the row `AUTH` of #archive-relay.
#[tokio::test(flavor = "multi_thread")]
async fn lean_events_and_tokens() {
    let world = world().await;
    let rules = [(Selector::Kind(Kind(1059)), Level::Lean)];
    let addr = relay(
        &world.db,
        KindPolicy::new(&rules, Level::Full).unwrap(),
        false,
    )
    .await;
    let mut client = Client::open(addr).await;
    client.ask("REQ", &[json!({ "kinds": [1059] })]).await;
    assert_eq!(
        client.next().await,
        json!(["CLOSED", "s", "unsupported: not stored in full here"])
    );

    let lower = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins, lowered) \
         SELECT kind, pubkey, created_at, id, sig, tags, '', content_len, 'lean', ins, 1 FROM events \
         WHERE id = unhex('{}')",
        hex_id(&world.to_both)
    );
    run(&world.db, &lower).await;
    let addr = start(Arc::clone(&private(&world.db, Some(URL)).await)).await;
    let bearer = [("authorization", "Bearer bbt_b0b")];
    let mut client = Client::with(addr, &bearer).await.unwrap();
    add(&mut client, CAROL).await;
    let filter = [json!({ "kinds": [1059] })];
    assert_eq!(client.req(&filter).await.0, ids(&[&world.to_carol]));

    let mut alone = Client::open(addr).await;
    let event = answer(&alone.challenge, URL, &signer(CAROL), now());
    let (is_taken, why) = prove(&mut alone, &event).await;
    assert!(!is_taken && why.starts_with("restricted: "), "{why}");
    let (_, end) = alone.req(&filter).await;
    assert!(
        end[2].as_str().unwrap().starts_with("auth-required: "),
        "{end}"
    );
}
