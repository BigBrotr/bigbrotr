//! The doors of the relay resources (docs/spec/api.md#res-relays, #res-relay): what the core adds to the lookups of the
//! store. The rows are those of `world`, written at the clock of the test.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;
#[allow(dead_code)]
#[path = "../../store/tests/lookup/world.rs"]
mod world;

use bigbrotr_core::doc::{RelaysBy, Sought};
use bigbrotr_query::{ReadError, RelayFilter, Scope};
use bigbrotr_store::lookup::{self, Collect, Relays};
use serde_json::json;

use common::{ANSWER, database, now, query};
use world::{Chk, DAY, HOUR, R, url};

fn now_ms() -> i64 {
    i64::try_from(now()).unwrap() * 1_000
}

fn known(country: &[&str]) -> RelayFilter {
    RelayFilter {
        scope: Some(Scope::Known),
        country: country.iter().map(|c| (*c).to_owned()).collect(),
        ..RelayFilter::default()
    }
}

// Property (`query::relays_by_country`, `query::relay_census_fields`): a relay has the country of the newest lookup of
// its address, of any age; one on a CDN address has none and names the provider, one on Tor and one that reached no
// address have none. The counts by country and the filter `country` give the same relays. Source of truth:
// docs/spec/api.md#res-relays, and the relays and lookups of `world::placed`.
#[tokio::test]
async fn relays_by_country() {
    let db = database().await;
    world::placed(&db, now_ms() - HOUR).await;
    let q = query(&db).await;

    let all = q.relays(&known(&[]), 100, None, ANSWER).await.unwrap();
    let mut places: Vec<_> = all
        .items
        .iter()
        .map(|i| (i.url.as_str(), i.country.as_deref(), i.cdn.as_deref()))
        .collect();
    places.sort_unstable();
    let cdn = Some("cloudflare");
    assert_eq!(places[0].1, None, "{places:?}");
    assert_eq!(
        places[1..],
        [
            ("wss://p1.example", Some("DE"), None),
            ("wss://p2.example", Some("DE"), None),
            ("wss://p3.example", Some("DE"), None),
            ("wss://p4.example", Some("US"), None),
            ("wss://p5.example", Some("US"), None),
            ("wss://p6.example", None, cdn),
            ("wss://p7.example", None, cdn),
            ("wss://p9.example", None, None),
        ]
    );

    let doc = q.relay_counts(&known(&[]), RelaysBy::Country, ANSWER).await;
    let items: Vec<_> = doc
        .unwrap()
        .items
        .into_iter()
        .map(|i| (i.value, i.relays))
        .collect();
    let value = |v: &str| Some(v.to_owned());
    let want = [
        (value("DE"), 3),
        (value("US"), 2),
        (value("cdn"), 2),
        (None, 2),
    ];
    assert_eq!(items, want);
    for (country, n) in [(&["DE"][..], 3), (&["DE", "US"], 5), (&["FR"], 0)] {
        let filter = known(country);
        let list = q.relays(&filter, 100, None, ANSWER).await.unwrap();
        assert_eq!(
            (list.matching, list.items.len()),
            (n, n.try_into().unwrap())
        );
        let doc = q.relay_counts(&filter, RelaysBy::Country, ANSWER).await;
        assert_eq!(doc.unwrap().total, n, "{country:?}");
    }
}

// Property (`query::relay_census_fields`): `tested_nips` has 42 for a relay whose `AUTH` challenge came only to the
// checks of collect's own sockets, in the list, in its document and by the filter, and not for one that only the census
// read, or whose challenge came before the window; a relay on a CDN address has `country` null and its CDN named.
// Source of truth: docs/spec/census.md#checks, and the rows written here.
#[tokio::test]
async fn relay_census_fields() {
    let db = database().await;
    db.make_views().await;
    let now = now_ms();
    world::placed(&db, now - HOUR).await;
    let challenged = |mut check: Chk| {
        check.auth = 1;
        check
    };
    let read = |relay: u32, at: i64| Chk::collect("read", relay, relay, at, "ok");
    let checks = [
        challenged(read(6, now - 2 * HOUR)),
        Chk::census("read", 1, 1, now - HOUR, "ok").ms(90),
        challenged(read(2, now - 31 * DAY)),
        read(3, now - HOUR),
    ];
    world::checks(&db, &checks).await;
    let q = query(&db).await;
    let list = |filter: RelayFilter| {
        let q = &q;
        async move { q.relays(&filter, 100, None, ANSWER).await.unwrap().items }
    };
    let tested: Vec<(String, Vec<u16>)> = (list(known(&[])).await.into_iter())
        .filter(|item| !item.tested_nips.is_empty())
        .map(|item| (item.url.as_str().to_owned(), item.tested_nips))
        .collect();
    let on_cdn = "wss://p6.example";
    assert_eq!(tested, [(on_cdn.to_owned(), vec![42])]);
    let by_nip = RelayFilter {
        nip: Some(42),
        ..known(&[])
    };
    let found = list(by_nip).await;
    let [item] = &found[..] else {
        panic!("{found:?}")
    };
    assert_eq!(
        (item.url.as_str(), &item.country, item.cdn.as_deref()),
        (on_cdn, &None, Some("cloudflare"))
    );
    let doc = q.relay(&url(on_cdn), ANSWER).await.unwrap();
    assert_eq!(doc.tested_nips, [42]);
}

// Property (`query::nip11_and_counts_doors`): the core gives the documents of the lookups; a relay outside the registry
// is `404 not-found` of the relay, and a body that this relay never gave of the version. A core that hides the secret
// paths gives nothing that an address with one gave and finds no relay by such a URL; a filter on a part of the path
// counts nothing for any core. Source of truth: the lookups, and docs/spec/api.md#access.
#[tokio::test]
async fn nip11_and_counts_doors() {
    let db = database().await;
    let key = "f1e2d3c4b5a6f7e8d9c0b1a2f3e4d5c6b7a8f9e0d1c2b3a4f5e6d7c8b9a0f1e2";
    let secret = format!("wss://h.example/{key}");
    let relays = [
        R::active(1, "wss://h.example", 1, "up"),
        R::active(2, &secret, 1, "up").alias_of(1),
        R::active(3, "wss://other.example", 2, "up"),
    ];
    assert!(url(&secret).secret_path());
    world::registry(&db, &relays).await;
    let at = now_ms();
    let open = world::fetched(&db, 1, br#"{"name":"open"}"#, &[at - HOUR]).await;
    let hidden = format!(r#"{{"name":"{secret}"}}"#);
    let hidden = world::fetched(&db, 2, hidden.as_bytes(), &[at - 2 * HOUR]).await;
    let q = query(&db).await;
    let (store, relay) = (
        db.store_as(&db.reader().await).await,
        url("wss://h.example"),
    );
    let hash = |sha256: &str| -> [u8; 32] { hex::decode(sha256).unwrap().try_into().unwrap() };

    let page = q.nip11(&relay, 100, None, ANSWER).await.unwrap();
    let same = lookup::nip11(&store, &relay, 100, None, at).await.unwrap();
    assert_eq!(page.items, same.items);
    let got: Vec<&str> = page.items.iter().map(|v| v.sha256.as_str()).collect();
    assert_eq!(got, [&open, &hidden]);
    let doc = q.nip11_version(&relay, hash(&open), ANSWER).await.unwrap();
    assert_eq!(doc.document, Some(json!({"name": "open"})));
    let collect = Collect {
        runs: true,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: Relays::Discovered,
    };
    let counts = q.relay_counts(&known(&[]), RelaysBy::State, ANSWER).await;
    let same = lookup::relay_counts(&store, &collect, &known(&[]), RelaysBy::State, at).await;
    assert_eq!(counts.unwrap().items, same.unwrap().items);

    let nowhere = q
        .nip11(&url("wss://nowhere.example"), 100, None, ANSWER)
        .await;
    assert!(
        matches!(nowhere, Err(ReadError::NoRelay { .. })),
        "{nowhere:?}"
    );
    let never = q
        .nip11_version(&url("wss://other.example"), hash(&open), ANSWER)
        .await;
    let not_found = |e: &ReadError| {
        matches!(
            e,
            ReadError::NotFound {
                what: Sought::Nip11
            }
        )
    };
    assert!(never.is_err_and(|e| not_found(&e)));

    let reader = q.hiding_paths();
    let page = reader.nip11(&relay, 100, None, ANSWER).await.unwrap();
    let got: Vec<&str> = page.items.iter().map(|v| v.sha256.as_str()).collect();
    assert_eq!(got, [&open]);
    let version = reader.nip11_version(&relay, hash(&hidden), ANSWER).await;
    assert!(version.is_err_and(|e| not_found(&e)));
    let by_url = reader.nip11(&url(&secret), 100, None, ANSWER).await;
    assert!(
        matches!(by_url, Err(ReadError::NoRelay { .. })),
        "{by_url:?}"
    );
    // `q` is a part of the host, never of the path, for a core that shows the path too: two relays are on `h.example`.
    for (part, n) in [(&key[..8], 0), ("wss", 0), ("H.EXAMPLE", 2)] {
        let part = RelayFilter {
            q: Some(part.to_owned()),
            ..known(&[])
        };
        for core in [&q, &reader] {
            let doc = core.relay_counts(&part, RelaysBy::State, ANSWER).await;
            assert_eq!(doc.unwrap().total, n, "{part:?}");
        }
    }
}
