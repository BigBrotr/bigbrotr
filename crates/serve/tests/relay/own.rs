//! The events that the installation signs, on the relay (docs/spec/api.md#archive-relay, "Own events").

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::SystemTime;

use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::sign::{Signer, Template};
use bigbrotr_core::url::canonical;
use bigbrotr_core::{Event, Kind, Level};
use bigbrotr_serve::http::App;
use bigbrotr_serve::relay::{Limits, Settings};
use bigbrotr_store::pg::rows::own_events::{self, OwnEvent, Publication};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use super::auth::URL;
use super::{Client, common, start, trust};
use crate::record::fixture::quote;
use crate::record::{ALL, INS, T0, database, rebuild, run};

/// The key of the monitor, and the one of its write probe.
pub(crate) const MONITOR: u8 = 0x5a;
const PROBE: u8 = 0x6b;

pub(crate) fn signed(key: u8, kind: u16, at: u64, d: Option<&str>, tag: &str) -> Event {
    let tags = d.map(|d| vec!["d".to_owned(), d.to_owned()]).into_iter();
    let tags = tags.chain([vec!["n".to_owned(), tag.to_owned()]]).collect();
    let event = Template {
        created_at: at,
        kind: Kind(kind),
        tags,
        content: "text \u{e9} \"/".to_owned(),
    };
    Signer::from_secret([key; 32]).unwrap().sign(event, [7; 32])
}

pub(crate) fn hex_id(event: &Event) -> String {
    hex::encode(event.id.0)
}

/// Puts `event` among the own events, as the census does.
pub(crate) async fn publish(db: &TempDb, event: &Event) {
    let d = event
        .tags
        .iter()
        .find(|t| t[0] == "d")
        .map_or("", |t| t[1].as_str());
    let row = OwnEvent {
        publication: Publication::Nip66,
        pubkey: event.pubkey.0,
        addr: format!("{}:{d}", event.kind.0),
        id: event.id.0,
        kind: event.kind.0.into(),
        created_at: event.created_at.try_into().unwrap(),
        event: event.to_json(),
        send_until: None,
    };
    assert!(own_events::put(db.postgres(), &row, &[]).await.unwrap());
}

/// Stores the copies of `events` that came back from relays.
pub(crate) async fn store(db: &TempDb, events: &[&Event]) {
    for e in events {
        let tags = e.tags.iter().map(|t| {
            let of: Vec<String> = t.iter().map(|v| quote(v)).collect();
            format!("[{}]", of.join(", "))
        });
        let tags: Vec<String> = tags.collect();
        let sql = format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) VALUES \
             ({}, unhex('{}'), {}, unhex('{}'), unhex('{}'), [{}], {}, {}, 'full', {INS})",
            e.kind.0,
            hex::encode(e.pubkey.0),
            e.created_at,
            hex_id(e),
            hex::encode(e.sig),
            tags.join(", "),
            quote(&e.content),
            e.content.len(),
        );
        run(db, &sql).await;
    }
    rebuild(db, &ALL).await;
}

/// The relay at `URL` of a public installation that stores `kinds`, whose census signs or not.
pub(crate) async fn relay(db: &TempDb, kinds: KindPolicy, signs: bool) -> SocketAddr {
    relay_with(db, kinds, signs, Limits::START).await
}

pub(crate) async fn relay_with(
    db: &TempDb,
    kinds: KindPolicy,
    signs: bool,
    limits: Limits,
) -> SocketAddr {
    let core = async |user: String| {
        let store = db.store_as(&user).await;
        let core = common::query_storing(db, store, kinds.clone()).await;
        core.with_own_events(match signs {
            true => &[Publication::Nip66, Publication::Nip85],
            false => &[],
        })
    };
    let operator = Box::pin(core(db.reader().await)).await;
    let visitor = Box::pin(core(common::visitor(db).await)).await;
    let installation = Box::pin(common::installation(&db.postgres_url())).await;
    let app = App::public(common::access(), operator, visitor, installation);
    let url = Some(canonical(URL).unwrap());
    let app = app.relaying(Settings { url }, limits);
    start(Arc::new(app.limited(common::HOUR).trusting(trust()))).await
}

pub(crate) fn full() -> KindPolicy {
    KindPolicy::all(Level::Full)
}

/// The events of the monitor: two measures with a copy of another version in the record, one with none.
struct World {
    db: TempDb,
    announcement: Event,
    /// Newer than its copy in the record, which has the older version too.
    a: Event,
    /// Older than the version in the record.
    b: Event,
    b_newer: Event,
    /// In `own_events` alone.
    c: Event,
    /// Of the monitor key, and no own event.
    note: Event,
}

async fn world() -> World {
    let db = database().await;
    let measure = |at: u64, d: &str| signed(MONITOR, 30_166, T0 + at, Some(d), "clearnet");
    let world = World {
        announcement: signed(MONITOR, 10_166, T0 + 1_000, None, "x"),
        a: measure(900, "wss://a.example.com/"),
        b: measure(700, "wss://b.example.com/"),
        b_newer: measure(950, "wss://b.example.com/"),
        c: signed(
            MONITOR,
            30_166,
            T0 + 600,
            Some("wss://c.example.com/"),
            "tor",
        ),
        note: signed(MONITOR, 1, T0 + 850, None, "x"),
        db,
    };
    let World {
        db,
        announcement,
        a,
        b,
        b_newer,
        c,
        note,
    } = &world;
    for event in [announcement, a, b, c] {
        publish(db, event).await;
    }
    publish(db, &signed(PROBE, 0, T0 + 990, None, "x")).await;
    let a_older = measure(800, "wss://a.example.com/");
    store(db, &[&a_older, a, b_newer, note]).await;
    let winner = format!(
        "INSERT INTO current SELECT 30166, unhex('{}'), 'wss://b.example.com/', \
         ({}, bitNot(toFixedString(unhex('{}'), 32))), 2",
        hex::encode(b.pubkey.0),
        b_newer.created_at,
        hex_id(b_newer)
    );
    run(db, &winner).await;
    world
}

// Property: a filter that names the monitor key gives its own events among the events of the record: each once, of an
// address the newer version alone, inside one `limit`, by every field of the filter; a filter with their ids gives them
// too, so a client of NIP-77 can ask for what it lacks; no filter gives an event of the probe key, and one that names
// neither gives the record alone. `COUNT`, of one filter and of two, is the number of the `REQ`. Source of truth:
// docs/spec/api.md#archive-relay ("Own events", "One set") and the times of `world`.
#[tokio::test(flavor = "multi_thread")]
async fn own_events_in_the_answers() {
    let w = world().await;
    let mut client = Client::open(relay(&w.db, full(), true).await).await;
    let key = hex::encode(w.a.pubkey.0);
    let probe = signed(PROBE, 0, T0 + 990, None, "x");
    let other = "44".repeat(32);
    for (filter, want) in [
        (
            json!({ "authors": [key] }),
            vec![&w.announcement, &w.b_newer, &w.a, &w.note, &w.c],
        ),
        (
            json!({ "authors": [other, key], "kinds": [30166] }),
            vec![&w.b_newer, &w.a, &w.c],
        ),
        // the older version of `a` is in the record, and `b` in `own_events`: both are replaced
        (json!({ "authors": [key], "until": T0 + 820 }), vec![&w.c]),
        (
            json!({ "authors": [key], "since": T0 + 900 }),
            vec![&w.announcement, &w.b_newer, &w.a],
        ),
        (
            json!({ "authors": [key], "kinds": [30166], "#d": ["wss://a.example.com/"] }),
            vec![&w.a],
        ),
        (json!({ "authors": [key], "#n": ["tor"] }), vec![&w.c]),
        (
            json!({ "ids": [hex_id(&w.a), hex_id(&w.c), hex_id(&probe)] }),
            vec![&w.a, &w.c],
        ),
        (json!({ "authors": [hex::encode(probe.pubkey.0)] }), vec![]),
        (json!({ "kinds": [10166] }), vec![]),
        (json!({ "kinds": [1] }), vec![&w.note]),
    ] {
        let mut whole = filter.clone();
        whole["limit"] = json!(500);
        let (got, end) = client.req(&[whole]).await;
        let want: Vec<String> = want.into_iter().map(hex_id).collect();
        assert_eq!(got, want, "{filter}");
        assert_eq!(end[2], json!(["finish"]), "{filter}");
        let n = json!(["COUNT", "s", { "count": want.len() }]);
        assert_eq!(
            client.count(std::slice::from_ref(&filter)).await,
            n,
            "{filter}"
        );
        assert_eq!(client.count(&[filter.clone(), filter]).await, n);
    }
}

// Property: a `COUNT` that asks for the events of this installation alone has its exact number also where their kind is
// not stored in full, because each of them is an own event; with another author beside it the number can be too low, so it
// is `approximate`, and a stranger alone has a `CLOSED`. Source of truth: the events of `world`,
// docs/spec/api.md#archive-relay (`COUNT`).
#[tokio::test(flavor = "multi_thread")]
async fn own_events_have_their_number_at_any_level() {
    let w = world().await;
    let skip = [(Selector::Kind(Kind(30_166)), Level::Skip)];
    let kinds = KindPolicy::new(&skip, Level::Full).unwrap();
    let mut client = Client::open(relay(&w.db, kinds, true).await).await;
    let (key, other) = (hex::encode(w.a.pubkey.0), "44".repeat(32));
    let of = |authors: &[&str]| json!({ "authors": authors, "kinds": [1, 30166] });
    let why = "unsupported: kind 30166 is not stored in full here";
    for (filter, want) in [
        // the note, and the newest version of `a`, `b` and `c`
        (of(&[&key]), json!(["COUNT", "s", { "count": 4 }])),
        (
            of(&[&key, &other]),
            json!(["COUNT", "s", { "count": 4, "approximate": true }]),
        ),
        (of(&[&other]), json!(["CLOSED", "s", why])),
    ] {
        assert_eq!(
            client.count(std::slice::from_ref(&filter)).await,
            want,
            "{filter}"
        );
    }
}

// Property (`relay::own_limit_over_union`): one `limit` over the own events and those of the record gives the newest of
// both, and the hint says that there are more; at the size of the union it says that there are none. Source of truth:
// docs/spec/api.md#archive-relay ("one `limit` for the whole filter") and the times of `world`.
#[tokio::test(flavor = "multi_thread")]
async fn own_limit_over_union() {
    let w = world().await;
    let mut client = Client::open(relay(&w.db, full(), true).await).await;
    let all = [&w.announcement, &w.b_newer, &w.a, &w.note, &w.c].map(hex_id);
    for limit in 1..=6 {
        let filter = json!({ "authors": [hex::encode(w.a.pubkey.0)], "limit": limit });
        let (got, end) = client.req(&[filter]).await;
        let n = limit.min(all.len());
        assert_eq!(got, all[..n], "{limit}");
        let hint = if limit < all.len() { "more" } else { "finish" };
        assert_eq!(end[2], json!([hint]), "{limit}");
    }
}

// Property: copies that the own versions have replaced end no answer. With as many of them as the `limit` at the top of a
// page, the older events behind them still come, and the hint says that there are more. Source of truth: NIP-67
// ("more") and the times of this test.
#[tokio::test(flavor = "multi_thread")]
async fn copies_that_are_replaced_end_no_page() {
    let db = database().await;
    let measure = |at: u64, d: &str| signed(MONITOR, 30_166, T0 + at, Some(d), "clearnet");
    publish(&db, &signed(MONITOR, 10_166, T0 + 1_000, None, "x")).await;
    for d in ["wss://a.example.com/", "wss://b.example.com/"] {
        publish(&db, &measure(900, d)).await;
    }
    let old = [
        measure(500, "wss://a.example.com/"),
        measure(400, "wss://b.example.com/"),
    ];
    // of relays that have no measure now
    let gone = [
        measure(300, "wss://c.example.com/"),
        measure(200, "wss://d.example.com/"),
        measure(100, "wss://e.example.com/"),
    ];
    store(&db, &old.iter().chain(&gone).collect::<Vec<_>>()).await;
    let mut client = Client::open(relay(&db, full(), true).await).await;
    let key = hex::encode(gone[0].pubkey.0);
    for limit in 1..=4 {
        let filter = json!({ "authors": [key], "until": T0 + 600, "limit": limit });
        let (got, end) = client.req(&[filter]).await;
        let want: Vec<String> = gone.iter().take(limit).map(hex_id).collect();
        assert_eq!(got, want, "{limit}");
        let hint = if limit < 3 { "more" } else { "finish" };
        assert_eq!(end[2], json!([hint]), "{limit}");
    }
}

// Property (`own_events::served_equals_pushed`): an own event leaves with the bytes that the deliverer sends to the
// listed relays; it is served also where the record keeps its kind without content; while no publication is on, none is.
// The NIP-11 document names the key and the NIP. Source of truth: the row that `own_events::due` gives the deliverer,
// docs/spec/api.md#archive-relay ("Its bytes are the stored bytes").
#[tokio::test(flavor = "multi_thread")]
async fn served_equals_pushed() {
    let w = world().await;
    let to = "wss://push.example.com".to_owned();
    own_events::send_to(w.db.postgres(), &w.c.id.0, std::slice::from_ref(&to))
        .await
        .unwrap();
    let now = SystemTime::now();
    let due = own_events::due(w.db.postgres(), now, &to, Publication::Nip66, 10)
        .await
        .unwrap();
    let pushed = String::from_utf8(due[0].event.clone()).unwrap();

    let lean =
        KindPolicy::new(&[(Selector::Kind(Kind(30_166)), Level::Lean)], Level::Full).unwrap();
    let addr = relay(&w.db, lean, true).await;
    let mut client = Client::open(addr).await;
    let mine = json!({ "authors": [hex::encode(w.c.pubkey.0)], "kinds": [30166], "#n": ["tor"] });
    client.ask("REQ", std::slice::from_ref(&mine)).await;
    assert_eq!(
        client.text().await.unwrap(),
        format!(r#"["EVENT","s",{pushed}]"#)
    );
    assert_eq!(client.next().await[0], "EOSE");
    client.send(&json!(["CLOSE", "s"])).await;
    let (_, none) = client.req(&[json!({ "kinds": [30166] })]).await;
    assert_eq!(none[2], "unsupported: not stored in full here");

    let accept = ["accept: application/nostr+json"];
    let document = common::send(addr, "GET", "/relay", &accept, "").await;
    let document: Value = serde_json::from_slice(&document.body).unwrap();
    assert_eq!(document["self"], hex::encode(w.c.pubkey.0));
    assert!(
        document["supported_nips"]
            .as_array()
            .unwrap()
            .contains(&json!(66))
    );

    let mut off = Client::open(relay(&w.db, full(), false).await).await;
    assert_eq!(off.req(&[mine]).await.0, [""; 0]);
}

// Property (`own_events_not_writable`): an event that the monitor key signed is refused as any other, and enters
// neither `own_events` nor `events`. Source of truth: docs/spec/security.md#exit-tests and the rows of both tables.
#[tokio::test(flavor = "multi_thread")]
async fn own_events_not_writable() {
    let w = world().await;
    let mut client = Client::open(relay(&w.db, full(), true).await).await;
    let newer = signed(MONITOR, 10_166, T0 + 2_000, None, "x");
    let event: Value = serde_json::from_slice(&newer.to_json()).unwrap();
    client.send(&json!(["EVENT", event])).await;
    let refused = json!(["OK", hex_id(&newer), false, "blocked: read-only archive"]);
    assert_eq!(client.next().await, refused);
    let own = own_events::of_key(w.db.postgres(), &newer.pubkey.0)
        .await
        .unwrap();
    assert_eq!(own.len(), 4);
    assert!(own.iter().all(|e| e.id != newer.id.0));
    let stored = "SELECT count() FROM events";
    assert_eq!(
        w.db.clickhouse()
            .query(stored)
            .fetch_one::<u64>()
            .await
            .unwrap(),
        4
    );
}
