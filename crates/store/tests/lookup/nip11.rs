//! `lookup::relay_counts` and the versions of the NIP-11 document of a relay (docs/spec/api.md#res-relays,
//! #res-relay), read as `reader`.

use bigbrotr_core::doc::{Health, Network, RelayState, RelaysBy};
use bigbrotr_store::lookup::{self, LookupError, RelayFilter, Scope};
use serde_json::{Value, json};

use crate::fixture;
use crate::world::{
    Chk, DAY, HOUR, MIN, NOW, R, Status, checks, discovered, fetched, pg, placed, registry, status,
    url,
};

// Property (`lookup::relay_counts`): for each `by` and each scope the items hold the relays and the distinct addresses
// of each value, the most relays first and `null` last; `total` and the addresses at the top are those of all the
// matching relays, an address of two relays once; `scopes` is the registry whatever the filter, and with no filter
// `total` is the count of the scope that the list gives. The relays on a CDN address count under `cdn`, never under a
// country. Source of truth: docs/spec/api.md#res-relays, and the nine relays of `world::placed`, counted by hand.
#[tokio::test]
async fn relay_counts() {
    let db = fixture::database().await;
    placed(&db, NOW - MIN).await;
    let asks = Chk {
        auth: 1,
        ..Chk::census("read", 2, 2, NOW - MIN, "fail").reason("auth-required")
    };
    checks(&db, &[asks]).await;
    let store = db.store_as(&db.reader().await).await;
    let ask = |filter: RelayFilter, by: RelaysBy| {
        let store = &store;
        async move {
            let doc = lookup::relay_counts(store, &discovered(), &filter, by, NOW).await;
            let doc = serde_json::to_value(doc.unwrap()).unwrap();
            let items: Vec<Value> = doc["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| json!([i["value"], i["relays"], i["addresses"], i["addresses_cdn"]]))
                .collect();
            let top = json!([doc["total"], doc["addresses"], doc["addresses_cdn"]]);
            assert_eq!(doc["scopes"], json!({"collected": 7, "known": 9}));
            assert_eq!(doc["by"], serde_json::to_value(by).unwrap());
            (json!(items), top)
        }
    };
    let of = |scope: Scope| RelayFilter {
        scope: Some(scope),
        ..RelayFilter::default()
    };
    // relay: 1 2 3 4 active, 5 dormant, 6 7 active on one CDN address, 8 active on Tor, 9 blocked with no address
    for (scope, by, items, top) in [
        (
            Scope::Collected,
            RelaysBy::State,
            json!([["active", 7, 5, 1]]),
            json!([7, 5, 1]),
        ),
        (
            Scope::Known,
            RelaysBy::State,
            json!([
                ["active", 7, 5, 1],
                ["blocked", 1, 0, 0],
                ["dormant", 1, 1, 0]
            ]),
            json!([9, 6, 1]),
        ),
        (
            Scope::Known,
            RelaysBy::Health,
            json!([["up", 5, 3, 1], ["unknown", 3, 2, 0], ["down", 1, 1, 0]]),
            json!([9, 6, 1]),
        ),
        (
            Scope::Collected,
            RelaysBy::Network,
            json!([["clearnet", 6, 4, 1], ["tor", 1, 1, 0]]),
            json!([7, 5, 1]),
        ),
        (
            Scope::Known,
            RelaysBy::Country,
            json!([
                ["DE", 3, 3, 0],
                ["US", 2, 2, 0],
                ["cdn", 2, 0, 1],
                [null, 2, 1, 0]
            ]),
            json!([9, 6, 1]),
        ),
        (
            Scope::Collected,
            RelaysBy::Country,
            json!([
                ["DE", 3, 3, 0],
                ["cdn", 2, 0, 1],
                ["US", 1, 1, 0],
                [null, 1, 1, 0]
            ]),
            json!([7, 5, 1]),
        ),
    ] {
        assert_eq!(ask(of(scope), by).await, (items, top), "{scope:?} {by:?}");
        let list = lookup::relays(&store, &discovered(), &of(scope), 100, None, NOW)
            .await
            .unwrap();
        let (_, top) = ask(of(scope), by).await;
        assert_eq!(top[0], json!(list.matching));
        let counts = list.counts;
        let addresses = match scope {
            Scope::Collected => [counts.addresses.collected, counts.addresses.collected_cdn],
            Scope::Known => [counts.addresses.known, counts.addresses.known_cdn],
        };
        assert_eq!(json!([top[1], top[2]]), json!(addresses), "{scope:?}");
    }

    // a filter counts what it lists, and the scopes stay
    let filter = RelayFilter {
        state: vec![RelayState::Active],
        health: vec![Health::Up],
        network: vec![Network::Clearnet],
        ..of(Scope::Known)
    };
    assert_eq!(
        ask(filter, RelaysBy::Country).await,
        (json!([["DE", 2, 2, 0], ["cdn", 2, 0, 1]]), json!([4, 2, 1]))
    );
    for (filter, relays) in [
        (
            RelayFilter {
                nip: Some(42),
                ..of(Scope::Known)
            },
            1,
        ),
        (
            RelayFilter {
                country: vec!["US".to_owned()],
                ..of(Scope::Known)
            },
            2,
        ),
    ] {
        let list = lookup::relays(&store, &discovered(), &filter, 100, None, NOW).await;
        assert_eq!(list.unwrap().matching, relays, "{filter:?}");
        let (_, top) = ask(filter, RelaysBy::Health).await;
        assert_eq!(top[0], json!(relays));
    }
    let nothing = RelayFilter {
        q: Some("no such relay".to_owned()),
        ..of(Scope::Known)
    };
    assert_eq!(
        ask(nothing, RelaysBy::State).await,
        (json!([]), json!([0, 0, 0]))
    );
}

// Property (`lookup::nip11`): the page lists each body that a relay gave, at any of its addresses, with the first and
// the last fetch, the one it gave last first, also when it gave it before another one; a walk by one gives the same. A
// version has the parsed document, or `raw` for a body that is not valid JSON, 1 MiB of it included, and a byte that is
// no UTF-8 is U+FFFD in it. A body that only another relay gave is `NotFound`, a relay with no document has an empty
// page, a URL that the registry does not hold is `NoRelay`, and the cursor of another relay is `Cursor`. Source of
// truth: docs/spec/api.md#res-relay, and the fetches written here.
#[tokio::test]
async fn nip11() {
    let db = fixture::database().await;
    let relays = [
        R::active(1, "wss://h.example", 1, "up"),
        R::active(2, "wss://h.example/inbox", 1, "up").alias_of(1),
        R::active(3, "wss://other.example", 2, "up"),
        R::active(4, "wss://silent.example", 3, "up"),
    ];
    registry(&db, &relays).await;
    let at = |hours: i64| NOW - hours * HOUR;
    let first = br#"{"name":"h","supported_nips":[1,11],"limitation":{"max_limit":500}}"#;
    let a = fetched(&db, 1, first, &[at(900), at(800), at(2)]).await;
    let b = fetched(&db, 2, br#"{"name":"inbox"}"#, &[at(700)]).await;
    let mut long = b"<html>\xff".to_vec();
    long.resize(1 << 20, b'x');
    let c = fetched(&db, 1, &long, &[at(600), at(3)]).await;
    let elsewhere = fetched(&db, 3, br#"{"name":"other"}"#, &[at(1)]).await;
    let store = db.store_as(&db.reader().await).await;

    let want = json!([
        {"sha256": a, "first_fetched_ms": at(900), "last_fetched_ms": at(2)},
        {"sha256": c, "first_fetched_ms": at(600), "last_fetched_ms": at(3)},
        {"sha256": b, "first_fetched_ms": at(700), "last_fetched_ms": at(700)},
    ]);
    for (address, limit) in [("wss://h.example", 100), ("wss://h.example/inbox", 1)] {
        let (mut items, mut after) = (Vec::new(), None::<String>);
        loop {
            let page = lookup::nip11(&store, &url(address), limit, after.as_deref(), NOW)
                .await
                .unwrap();
            assert_eq!(page.relay, address);
            items.extend(page.items);
            after = page.next;
            if after.is_none() {
                break;
            }
        }
        assert_eq!(serde_json::to_value(items).unwrap(), want, "{address}");
    }

    let version = |sha256: &str| {
        let (store, hash) = (&store, hex::decode(sha256).unwrap().try_into().unwrap());
        async move { lookup::nip11_version(store, &url("wss://h.example"), hash).await }
    };
    let doc = version(&a).await.unwrap();
    assert_eq!((doc.fetched_ms, &doc.raw), (at(2), &None));
    assert_eq!(doc.document, Some(serde_json::from_slice(first).unwrap()));
    let doc = version(&c).await.unwrap();
    let raw = doc.raw.unwrap();
    assert_eq!(doc.document, None);
    assert!(raw.starts_with("<html>\u{fffd}xxx"), "{}", &raw[..20]);
    assert_eq!(raw.chars().count(), 1 << 20);
    assert!(matches!(
        version(&elsewhere).await,
        Err(LookupError::NotFound)
    ));

    let silent = lookup::nip11(&store, &url("wss://silent.example"), 10, None, NOW).await;
    let silent = silent.unwrap();
    assert_eq!((silent.items.len(), silent.next), (0, None));
    let nowhere = lookup::nip11(&store, &url("wss://nowhere.example"), 10, None, NOW).await;
    assert!(matches!(nowhere, Err(LookupError::NoRelay)), "{nowhere:?}");
    let page = lookup::nip11(&store, &url("wss://h.example"), 1, None, NOW + DAY).await;
    let next = page.unwrap().next.unwrap();
    let other = lookup::nip11(&store, &url("wss://other.example"), 1, Some(&next), NOW).await;
    assert!(matches!(other, Err(LookupError::Cursor)), "{other:?}");
}

// Property: the relay document has the count at which the relay cut an answer, and `null` while none was cut, also for a
// relay with no row of collect; the pace of its host, a value of this installation, changes no field. Source of truth:
// docs/spec/collect.md#page and #pace, and the rows written here.
#[tokio::test]
async fn relay_shows_page() {
    let db = fixture::database().await;
    db.make_views().await;
    let relays = [
        R::active(1, "wss://cuts.example", 1, "up"),
        R::active(2, "wss://whole.example", 2, "up"),
        R::active(3, "wss://new.example", 3, "up"),
    ];
    registry(&db, &relays).await;
    for relay in [1, 2] {
        let row = Status {
            socket: "connected",
            class: Some("paged"),
            at: NOW - MIN,
            ..Status::default()
        };
        status(&db, relay, &row).await;
    }
    pg(&db, "UPDATE relay_status SET page = 300 WHERE relay = 1").await;
    let store = db.store_as(&db.reader().await).await;
    let read = async || {
        let mut docs = Vec::new();
        for relay in &relays {
            let doc = lookup::relay(&store, &url(&relay.url), &discovered(), NOW).await;
            docs.push(serde_json::to_value(doc.unwrap()).unwrap());
        }
        docs
    };
    let docs = read().await;
    let pages: Vec<&Value> = docs.iter().map(|d| &d["page"]).collect();
    assert_eq!(pages, [&json!(300), &Value::Null, &Value::Null]);
    pg(&db, "UPDATE host SET pace = 41, pace_refused = 46").await;
    assert_eq!(read().await, docs);
}
