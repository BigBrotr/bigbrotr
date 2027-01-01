//! The resources of `/v1` over a socket, against the query core asked in the same process.

use std::net::SocketAddr;
use std::sync::Arc;

use bigbrotr_core::doc::{CheckType, GroupBy, PresenceWord, RelayState, RelaysBy};
use bigbrotr_core::kinds::Family;
use bigbrotr_core::nip19::Input;
use bigbrotr_core::reading::LooksAt;
use bigbrotr_core::time::Time;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::{EventId, PubKey};
use bigbrotr_query::meta;
use bigbrotr_query::{
    By, CheckFilter, CoverageFilter, EventRelayFilter, Filter, KindsAsk, Newest, ReadError,
    ReadingFilter, RelayFilter, Scope, Sort,
};
use bigbrotr_serve::http::{self, Pages};
use bigbrotr_store::locator::Locator;
use bigbrotr_store::pg::rows::governor;
use bigbrotr_store::testkit::{self, TempDb};
use serde::Serialize;
use serde_json::json;

use crate::common::{
    ANSWER, Answer, OPS, READ, app, asked, get, private, query, query_over, send, start, tick,
    with_proxy,
};
use crate::links::repeated;
use crate::record::whole::Whole as _;
use crate::recorded::{AUTHOR, id, world};

fn relay(n: u32) -> RelayUrl {
    canonical(&format!("wss://r{n}.example")).unwrap()
}

fn event_id(n: u32) -> EventId {
    EventId(hex::decode(id(n)).unwrap().try_into().unwrap())
}

/// `text` without the time of its data, the last `as_of_ms`, without that of the coverage of a count, and without what its
/// read cost.
pub(crate) fn timeless(text: &str) -> String {
    const KEY: &str = "\"as_of_ms\":";
    let text = match text.split_once("\"cost\":{") {
        Some((head, tail)) => head.to_owned() + tail.split_once('}').unwrap().1,
        None => text.to_owned(),
    };
    let without = |text: String, at: Option<usize>| {
        let Some(at) = at else { return text };
        let (head, tail) = text.split_at(at + KEY.len());
        head.to_owned() + tail.trim_start_matches(|c: char| c.is_ascii_digit())
    };
    const COVERAGE: &str = "\"coverage\":{";
    let of_coverage = text.find(&format!("{COVERAGE}{KEY}"));
    let text = without(text, of_coverage.map(|at| at + COVERAGE.len()));
    let last = text.rfind(KEY);
    without(text, last)
}

/// `answer_to` the token `ops`.
pub(crate) async fn answer(addr: SocketAddr, target: &str) -> Answer {
    answer_to(addr, target, OPS).await
}

/// The answer to `target` for the token of `secret`.
pub(crate) async fn answer_to(addr: SocketAddr, target: &str, secret: &str) -> Answer {
    in_time(async || asked(addr, target, secret).await).await
}

/// The answer of `ask`. While a disk sync stalls, the whole shared server waits, and a request has 10 s: one that ended by
/// its time says nothing of its answer, so it is asked again.
pub(crate) async fn in_time(ask: impl AsyncFn() -> Answer) -> Answer {
    let mut answer = ask().await;
    for _ in 0..30 {
        if !(answer.status == 422 && answer.text().contains("the time of the request ended")) {
            break;
        }
        answer = ask().await;
    }
    answer
}

/// The body of `target` is the document `doc` of the query core, which holds `holds`, a fact of the fixture.
async fn same<T: Serialize>(
    addr: SocketAddr,
    target: &str,
    doc: Result<T, ReadError>,
    holds: &str,
) {
    let doc = doc.unwrap_or_else(|e| panic!("{target}: {e:?}"));
    let doc = serde_json::to_string(&doc).unwrap();
    assert!(doc.contains(holds), "{target} has no {holds}: {doc}");
    let answer = answer(addr, target).await;
    assert_eq!(answer.status, 200, "{target}: {}", answer.text());
    assert_eq!(timeless(answer.text()), timeless(&doc), "{target}");
    repeated(addr, target).await;
}

// Property (`http::data_routes_equal_query`): the body of each data route is, byte for byte without `as_of_ms`, the
// document that the query core gives for the same question. Source of truth: the core, asked here with questions that
// are written by hand and not parsed; each answer holds a fact of the fixture, so no two empty documents are compared.
#[tokio::test]
async fn data_routes_equal_query() {
    let db = world().await;
    let app = app(&db).await;
    let addr = start(Arc::clone(&app), http::api(), Pages::default()).await;
    let q = &query(&db, &db.reader().await).await;
    let one = Input::Hex(event_id(1));

    let doc = q.event_doc(&one, None, ANSWER).await;
    same(addr, &format!("/v1/events/{}", id(1)), doc, &id(1)).await;
    let doc = q
        .event_doc(&one, Some(1_796_774_400_000 + 7_200_000), ANSWER)
        .await;
    let target = format!("/v1/events/{}?at=2026-12-09T02:00:00Z", id(1));
    same(addr, &target, doc, "\"at_ms\":1796781600000").await;
    let article = format!("30023:{AUTHOR}:a,b");
    let named = bigbrotr_core::nip19::decode(&article).unwrap();
    let doc = q.event_doc(&named, None, ANSWER).await;
    same(addr, &format!("/v1/events/{article}"), doc, &id(40)).await;

    let all = EventRelayFilter::Words(vec![PresenceWord::Unknown, PresenceWord::Served]);
    let doc = q.relays_of(&event_id(1), None, &all, 1, None, ANSWER).await;
    let next = doc.as_ref().unwrap().next.clone().unwrap();
    let list = format!("/v1/events/{}/relays?presence=served,unknown", id(1));
    same(
        addr,
        &format!("{list}&limit=1"),
        doc,
        "\"presence\":\"served\"",
    )
    .await;
    let doc = q
        .relays_of(&event_id(1), None, &all, 5, Some(&next), ANSWER)
        .await;
    let target = format!("{list}&limit=5&cursor={next}");
    same(addr, &target, doc, "wss://r2.example").await;
    let two = EventRelayFilter::Relay(relay(2));
    let doc = q
        .relays_of(&event_id(1), None, &two, 100, None, ANSWER)
        .await;
    let target = format!("/v1/events/{}/relays?relay=wss://r2.example", id(1));
    same(addr, &target, doc, "wss://r2.example").await;

    let filter = br##"{"#t":["a,b"],"kinds":[1],"limit":2,"until":4102444800}"##;
    let filter = Filter::parse(filter, 0).unwrap();
    let doc = q.events(&filter, Newest::OfAnyDate, None, ANSWER).await;
    same(
        addr,
        "/v1/events?%23t=a,b&kinds=1&limit=2&until=4102444800",
        doc,
        "\"next\":\"",
    )
    .await;
    let doc = q.count(&filter, None, ANSWER).await;
    same(
        addr,
        "/v1/events/count?%23t=a,b&kinds=1&until=4102444800",
        doc,
        "\"count\":39",
    )
    .await;
    let doc = q.count(&filter, Some(GroupBy::Kind), ANSWER).await;
    same(
        addr,
        "/v1/events/count?%23t=a,b&kinds=1&until=4102444800&by=kind",
        doc,
        "\"items\":[{\"kind\":1,\"count\":39}]",
    )
    .await;

    // the limits are those of the token `ops`
    let limits = meta::limits(ANSWER, None, None);
    let doc = q.meta(&app.installation.about, limits, ANSWER).await;
    same(addr, "/v1/meta", doc, "\"first_insert_day\":\"2026-12-09\"").await;

    let author = PubKey(hex::decode(AUTHOR).unwrap().try_into().unwrap());
    let doc = q.author(&author, ANSWER).await;
    same(addr, &format!("/v1/authors/{AUTHOR}"), doc, "30023").await;

    let f = CoverageFilter {
        relay: Some(relay(1)),
        since: Some(1_793_491_200),
        until: Some(1_796_083_199),
        ..CoverageFilter::default()
    };
    let doc = q.coverage(By::Relay, &f, 100, None, ANSWER).await;
    let target = "/v1/coverage?relay=wss://r1.example&month=2026-11";
    same(addr, target, doc, "\"covered_of_asked\":1.0").await;
    let f = CoverageFilter::default();
    let doc = q.coverage(By::Month, &f, 1, None, ANSWER).await;
    same(
        addr,
        "/v1/coverage?by=month&limit=1",
        doc,
        "\"month\":\"2026-12\"",
    )
    .await;
}

// Property: the same for the kind registry. Source of truth: as above.
#[tokio::test]
async fn kinds_equal_query() {
    let db = TempDb::new().await;
    let app = app(&db).await;
    let addr = start(Arc::clone(&app), http::api(), Pages::default()).await;
    let q = &query(&db, &db.reader().await).await;
    let ask = KindsAsk {
        kinds: vec![1, 40_404],
        families: Vec::new(),
    };
    let target = "/v1/kinds?kinds=40404,1";
    same(addr, target, q.kinds(&ask, 0), "\"kind_min\":40404").await;
    let ask = KindsAsk {
        kinds: Vec::new(),
        families: vec![Family::Note],
    };
    let target = "/v1/kinds?family=note";
    same(addr, target, q.kinds(&ask, 0), "\"family\":\"note\"").await;
}

// Property (`http::relay_routes_equal_query`): the same for each relay resource, on a registry of 20 relays. Source of
// truth: as above.
#[tokio::test]
async fn relay_routes_equal_query() {
    let db = world().await;
    let app = app(&db).await;
    let addr = start(Arc::clone(&app), http::api(), Pages::default()).await;
    let q = &query(&db, &db.reader().await).await;

    let f = RelayFilter {
        scope: Some(Scope::Known),
        state: vec![RelayState::Dormant, RelayState::Active],
        q: Some("r1".to_owned()),
        sort: Some(Sort::Relay),
        ..RelayFilter::default()
    };
    let doc = q.relays(&f, 4, None, ANSWER).await;
    let next = doc.as_ref().unwrap().next.clone().unwrap();
    let list = "/v1/relays?scope=known&state=active,dormant&q=r1&sort=relay";
    same(addr, &format!("{list}&limit=4"), doc, "\"matching\":11").await;
    let doc = q.relays(&f, 4, Some(&next), ANSWER).await;
    let target = format!("{list}&limit=4&cursor={next}");
    same(addr, &target, doc, "wss://r14.example").await;

    for n in 1..=20 {
        let doc = q.relay(&relay(n), ANSWER).await;
        let target = format!("/v1/relays/wss/r{n}.example");
        same(addr, &target, doc, &format!("wss://r{n}.example")).await;
    }

    let f = CheckFilter {
        kind: Some(CheckType::Read),
        since: Some(Time::At(1_796_774_400_000)),
        until: Some(Time::At(1_796_860_799_999)),
    };
    let doc = q.checks(&relay(1), &f, 100, None, ANSWER).await;
    let checks = "/v1/relays/wss/r1.example/-/checks";
    let target = format!("{checks}?type=read&since=2026-12-09&until=2026-12-09");
    same(addr, &target, doc, "\"events\":5").await;
    let f = ReadingFilter {
        looks_at: Some(LooksAt::Past),
        ..ReadingFilter::default()
    };
    let doc = q.readings(&relay(2), &f, 1, None, ANSWER).await;
    let target = "/v1/relays/wss/r2.example/-/readings?looks_at=past&limit=1";
    same(addr, target, doc, "\"looks_at\":\"past\"").await;

    let f = RelayFilter {
        scope: Some(Scope::Known),
        state: vec![RelayState::Active],
        ..RelayFilter::default()
    };
    let doc = q.relay_counts(&f, RelaysBy::Network, ANSWER).await;
    let target = "/v1/relays/count?by=network&scope=known&state=active";
    same(addr, target, doc, "\"value\":\"clearnet\"").await;
    let every = RelayFilter::default();
    let doc = q.relay_counts(&every, RelaysBy::State, ANSWER).await;
    same(addr, "/v1/relays/count", doc, "\"by\":\"state\"").await;
    let f = RelayFilter {
        country: vec!["DE".to_owned(), "US".to_owned()],
        ..RelayFilter::default()
    };
    let doc = q.relay_counts(&f, RelaysBy::Country, ANSWER).await;
    let target = "/v1/relays/count?by=country&country=de,US";
    same(addr, target, doc, "\"total\":0").await;

    // r19 is dormant, so the default scope lacks it
    for (url, found) in [
        ("wss://r19.example", json!(["/v1/relays/wss/r19.example"])),
        (
            "WSS://R19.example:443/",
            json!(["/v1/relays/wss/r19.example"]),
        ),
        ("wss://nowhere.example", json!([])),
        ("wss://r19.example&scope=collected", json!([])),
    ] {
        let page = answer(addr, &format!("/v1/relays?relay={url}")).await.ok();
        let links = page["items"].as_array().unwrap().iter();
        let links: Vec<_> = links.map(|i| i["links"]["self"].clone()).collect();
        assert_eq!(json!(links), found, "{url}: {page}");
    }

    let at = 1_796_774_400_000;
    let body = br#"{"name":"r1","fees":{}}"#;
    let sha256 = crate::world::fetched(&db, 1, body, &[at, at + 1_000]).await;
    let page = "/v1/relays/wss/r1.example/-/nip11";
    let doc = q.nip11(&relay(1), 1, None, ANSWER).await;
    same(addr, &format!("{page}?limit=1"), doc, &sha256).await;
    let hash: [u8; 32] = hex::decode(&sha256).unwrap().try_into().unwrap();
    let doc = q.nip11_version(&relay(1), hash, ANSWER).await;
    same(addr, &format!("{page}/{sha256}"), doc, "\"fees\":{}").await;
    let other = format!("/v1/relays/wss/r2.example/-/nip11/{sha256}");
    let other = answer(addr, &other).await;
    assert_eq!(
        (other.status, &other.json()["what"]),
        (404, &json!("nip11"))
    );
}

// Property: a parameter that a route does not take, one given twice, and each value that its rule refuses is
// `400 invalid-filter` on its name, all of a request in one answer, and no answer holds the value. A reference that is
// no reference is one too. Source of truth: docs/spec/api.md#query-encoding, #time-values.
#[tokio::test]
async fn refused_by_name() {
    let db = TempDb::new().await;
    let addr = start(app(&db).await, http::api(), Pages::default()).await;
    let event = format!("/v1/events/{}", id(1));
    let checks = "/v1/relays/wss/r1.example/-/checks";
    for (target, fields) in [
        (format!("{event}?marker=1"), json!(["marker"])),
        (format!("{event}?at=marker"), json!(["at"])),
        (format!("{event}?at=nsec1secret"), json!(["at"])),
        (
            "/v1/events?relay=wss://user:secret@r1.example".to_owned(),
            json!(["relay"]),
        ),
        (format!("{event}?at=1796812937104"), json!(["at"])),
        ("/v1/events/marker".to_owned(), json!(["id"])),
        (format!("/v1/authors/note{AUTHOR}"), json!(["pubkey"])),
        (
            format!("{event}/relays?presence=marker"),
            json!(["presence"]),
        ),
        (
            format!("{event}/relays?relay=wss://r1.example&presence=absent&cursor=a"),
            json!(["presence", "cursor"]),
        ),
        ("/v1/events/count?cursor=e30".to_owned(), json!(["cursor"])),
        (
            "/v1/events/count?kinds=1&sort=arrived_ms&arrived_since=24h".to_owned(),
            json!(["sort", "arrived_since"]),
        ),
        (
            "/v1/events/count?by=marker&cursor=e30".to_owned(),
            json!(["by", "cursor"]),
        ),
        (
            "/v1/relays?limit=501&sort=marker&scope=all&nip=%2B1&foo=1".to_owned(),
            json!(["scope", "nip", "sort", "limit", "foo"]),
        ),
        ("/v1/relays?limit=1&limit=2".to_owned(), json!(["limit"])),
        ("/v1/relays?limit=0".to_owned(), json!(["limit"])),
        (format!("{checks}?type=marker"), json!(["type"])),
        (
            "/v1/relays/count?by=marker&country=DEU&sort=relay".to_owned(),
            json!(["by", "country", "sort"]),
        ),
        (
            "/v1/relays/wss/r1.example/-/nip11/marker".to_owned(),
            json!(["sha256"]),
        ),
        (
            "/v1/relays/wss/r1.example/-/nip11?since=1h".to_owned(),
            json!(["since"]),
        ),
        (
            format!("{checks}?month=2026-11&since=2026-11-02"),
            json!(["since"]),
        ),
        (
            format!("{checks}?since=2026-12-02&until=2026-12-01"),
            json!(["since"]),
        ),
        (
            "/v1/relays/wss/r1.example/-/readings?since=1h&until=30d".to_owned(),
            json!(["since"]),
        ),
        ("/v1/relays/wss/r1.example?at=24h".to_owned(), json!(["at"])),
        (
            "/v1/coverage?by=month&method=req".to_owned(),
            json!(["method"]),
        ),
        ("/v1/coverage?since=24h".to_owned(), json!(["since"])),
        (
            "/v1/kinds?kinds=1&family=note".to_owned(),
            json!(["family"]),
        ),
        ("/v1/kinds?kinds=65536".to_owned(), json!(["kinds"])),
        ("/v1/events?with=marker".to_owned(), json!(["with"])),
        ("/v1/events/count?with=relays".to_owned(), json!(["with"])),
        ("/v1/status?at=now".to_owned(), json!(["at"])),
        ("/v1/status/hours?last=year".to_owned(), json!(["last"])),
        ("/v1/config?marker".to_owned(), json!(["marker"])),
    ] {
        let answer = asked(addr, &target, OPS).await;
        assert_eq!(answer.status, 400, "{target}: {}", answer.text());
        let doc = answer.json();
        assert_eq!(doc["type"], "/docs/problems#invalid-filter", "{target}");
        let named = doc["errors"].as_array().unwrap().iter();
        let named: Vec<_> = named.map(|e| e["field"].clone()).collect();
        assert_eq!(json!(named), fields, "{target}: {}", answer.text());
        let reasons: String = doc["errors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["reason"].to_string())
            .collect();
        assert!(!reasons.contains("secret"), "{target}: {reasons}");
        if target.ends_with("?at=marker") {
            assert!(
                reasons.contains(r#"marker\" is not Unix seconds, a day 2026-11-28"#),
                "{reasons}"
            );
        }
    }
    // a secret key in the place of a public one: the answer has no part of it
    let target = format!("/v1/events?authors=nsec1{}", "marker".repeat(10));
    let answer = asked(addr, &target, OPS).await;
    assert_eq!(answer.status, 400, "{}", answer.text());
    assert_eq!(answer.json()["errors"][0]["field"], "authors");
    assert!(!answer.text().contains("marker"), "{}", answer.text());
}

// Property (`http::index_incomplete`): while an insert day of the id index waits for its rebuild, an event that the index
// does not hold is `503 index-incomplete` with the seconds of `Retry-After`, never a 404, and one that it holds is
// there; after the rebuild it is `404 not-found` of an event. A path that is no route is `404` of a route at any time.
// Source of truth: docs/spec/api.md#errors; the mark of the day is the row that a lost write leaves.
#[tokio::test]
async fn index_incomplete() {
    let db = world().await;
    let addr = start(app(&db).await, http::api(), Pages::default()).await;
    let (stored, unknown) = (
        format!("/v1/events/{}", id(1)),
        format!("/v1/events/{}", "f".repeat(64)),
    );
    testkit::is_whole(db.postgres(), Locator::IdIndex, false).await;
    for waits in [true, false] {
        assert_eq!(answer(addr, &stored).await.status, 200);
        let nowhere = answer(addr, "/v1/marker").await;
        let doc = nowhere.json();
        assert_eq!((nowhere.status, &doc["what"]), (404, &json!("route")));
        assert_eq!(doc["type"], "/docs/problems#not-found");

        let missed = answer(addr, &unknown).await;
        let doc = missed.json();
        if waits {
            assert_eq!(missed.status, 503, "{}", missed.text());
            assert_eq!(doc["type"], "/docs/problems#index-incomplete");
            let wait = doc["retry_after_s"].as_u64().unwrap();
            assert_eq!(missed.header("retry-after"), Some(&*wait.to_string()));
            testkit::is_whole(db.postgres(), Locator::IdIndex, true).await;
        } else {
            assert_eq!((missed.status, &doc["what"]), (404, &json!("event")));
            assert_eq!(missed.header("retry-after"), None);
        }
    }
}

// Property: each route of `/openapi.json`, with each of its methods, answers `401 token-required` to a request without
// a token in `private` mode, and only the state and the configuration of the installation refuse a `read` token with
// `403 token-scope`; every other route reads its parameters, in `public` mode also without a token. Source of truth: docs/spec/api.md#access and the table of
// #resources, whose operator resources are named here by hand; the list of the routes is the document that the router
// writes of itself.
#[tokio::test]
async fn each_route_has_its_mark() {
    let db = TempDb::new().await;
    let private = private(&db, query(&db, "bigbrotr").await).await;
    let addr = start(private, http::api(), Pages::default()).await;

    let routes = asked(addr, "/openapi.json", READ).await.ok();
    let paths = routes["paths"].as_object().unwrap();
    assert!(paths.len() > 18, "{}", paths.len());
    let mut operator = Vec::new();
    for (path, methods) in paths {
        let target = path
            .replace("{relay}", "wss/r1.example")
            .replace("{id}", &id(1))
            .replace("{sha256}", &id(1))
            .replace("{pubkey}", AUTHOR);
        assert!(!target.contains('{'), "{target}");
        let target = format!("{target}?marker=1");
        for method in methods.as_object().unwrap().keys() {
            let method = method.to_uppercase();
            let nobody = send(addr, &method, &target, &[], "").await;
            assert_eq!(nobody.status, 401, "{method} {path}: {}", nobody.text());
            assert_eq!(nobody.json()["type"], "/docs/problems#token-required");
            assert_eq!(nobody.header("www-authenticate"), Some("Bearer"));
            let bearer = format!("authorization: Bearer {READ}");
            let reader = send(addr, &method, &target, &[&bearer], "").await;
            match reader.status {
                403 => operator.push(path.as_str()),
                status => assert_eq!(status, 400, "{method} {path}: {}", reader.text()),
            }
        }
    }
    assert_eq!(operator, ["/v1/config", "/v1/status", "/v1/status/hours"]);

    // In `public` mode a request without a token reads every route but these.
    let addr = start(app(&db).await, http::api(), Pages::default()).await;
    for (path, methods) in paths {
        if path.contains('{') || methods.get("get").is_none() {
            continue;
        }
        let anonymous = get(addr, &format!("{path}?marker=1")).await;
        let is_operator = operator.contains(&path.as_str());
        let status = if is_operator { 401 } else { 400 };
        assert_eq!(anonymous.status, status, "{path}: {}", anonymous.text());
    }
}

// Property (`http::status_without_clickhouse`): once ClickHouse refuses every connection, `/v1/status` still answers
// `200` with its verdict and the running role, from the rows of PostgreSQL, `/v1/status/hours` its hour of now,
// `/v1/config` its document with the hash of each role that runs, and `/v1/meta` all but its parts of the record, which are null; a data route answers `503
// store-unavailable`. Source of truth: docs/spec/api.md#res-status and the two rows written here (every role:
// `query::status_without_clickhouse`).
#[tokio::test]
async fn status_without_clickhouse() {
    let db = TempDb::new().await;
    let (proxy, mut clickhouse) = with_proxy(&db).await;
    let store = db.store_through(&db.reader().await, proxy).await;
    let app = private(&db, query_over(&db, store).await).await;
    let addr = start(Arc::clone(&app), http::api(), Pages::default()).await;
    let count = "/v1/events/count?kinds=1";
    assert_eq!(answer(addr, count).await.ok()["count"], 0);
    governor::upsert(db.postgres(), &tick()).await.unwrap();
    // On the tables of a new installation collect would be on its way.
    let old = "UPDATE schema_migrations SET applied = now() - interval '1 day'";
    db.postgres().batch_execute(old).await.unwrap();
    // maintain has evaluated the rules at its tick
    let roles = "INSERT INTO role_status \
        SELECT role, now(), 'running', now(), \
               jsonb_build_object('evaluated_ms', (extract(epoch FROM now()) * 1000)::bigint) \
        FROM unnest(ARRAY['census', 'maintain']) AS role";
    db.postgres().batch_execute(roles).await.unwrap();

    clickhouse.shutdown().await;

    let gone = asked(addr, count, OPS).await;
    assert_eq!(gone.status, 503, "{}", gone.text());
    assert_eq!(gone.json()["type"], "/docs/problems#store-unavailable");
    let status = asked(addr, "/v1/status", OPS).await.ok();
    assert_eq!(status["format"], "bigbrotr.status/1");
    // the file has kinds to collect, and no collect gave a tick
    let verdict = ["state", "reason", "value"].map(|key| status["verdict"][key].as_str());
    let down = ["fail", "RoleDown", "collect has no status row"].map(Some);
    assert_eq!(verdict, down, "{status}");
    assert_eq!(status["roles"]["maintain"]["state"], "running", "{status}");
    let hours = asked(addr, "/v1/status/hours", OPS).await.ok();
    assert_eq!(hours["format"], "bigbrotr.status.hours/1");
    let none = json!({ "events": null, "events_hours": null, "delay_p95_ms": null, "disk_free_bytes": null,
                       "tables_bytes": null, "memory_bytes": null });
    assert_eq!(hours["items"], json!([none]), "maintain wrote no row");
    let meta = asked(addr, "/v1/meta", OPS).await.ok();
    assert_eq!(meta["collection"]["roles"], json!(["collect", "census"]));
    for part in ["collect", "record", "imports", "statistics"] {
        assert_eq!(meta[part], serde_json::Value::Null, "{part}: {meta}");
    }
    let of_roles = "UPDATE role_status SET fields = fields || '{\"config_loaded\": \"5e1d\"}' \
                    WHERE role = 'census'; \
                    INSERT INTO role_status VALUES \
                    ('serve', now(), 'stopped', now(), '{\"config_loaded\": \"7a1d\"}')";
    db.postgres().batch_execute(of_roles).await.unwrap();
    let doc = app.installation.config().await;
    same(addr, "/v1/config", doc, "\"collect.since\"").await;
    let hashes = asked(addr, "/v1/config", OPS).await.ok()["config_loaded"].clone();
    let running = json!({"collect": null, "census": "5e1d", "serve": null, "maintain": null});
    assert_eq!(hashes, running, "maintain wrote no hash, serve is stopped");
}
