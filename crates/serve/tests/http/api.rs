//! The resources of `/v1` over a socket, against the query core asked in the same process.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::SystemTime;

use axum::Router;
use bigbrotr_core::doc::{CheckType, CountBy, PresenceWord, RelayState};
use bigbrotr_core::nip19::Input;
use bigbrotr_core::time::Time;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::{EventId, Method, PubKey};
use bigbrotr_query::meta;
use bigbrotr_query::stats::{
    self, AuthorsAsk, DeletionsAsk, EventsAsk, OverlapAsk, Paging, Range, RelayAsk, ReplicationAsk,
};
use bigbrotr_query::{
    By, CheckFilter, CoverageFilter, EventRelayFilter, Filter, ReadError, RelayFilter, Scope,
    SessionFilter, Sort,
};
use bigbrotr_serve::http;
use bigbrotr_store::pg::rows::governor::{self, Bulk, Governor, Guard, Live};
use bigbrotr_store::testkit::TempDb;
use serde::Serialize;
use serde_json::json;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;

use crate::common::{ANSWER, app, bare, get, query, send, start};
use crate::world::{AUTHOR, id, world};

fn relay(n: u32) -> RelayUrl {
    canonical(&format!("wss://r{n}.example")).unwrap()
}

fn event_id(n: u32) -> EventId {
    EventId(hex::decode(id(n)).unwrap().try_into().unwrap())
}

/// `text` without the time of its data, the last `as_of_ms`.
fn timeless(text: &str) -> String {
    const KEY: &str = "\"as_of_ms\":";
    text.rfind(KEY).map_or_else(
        || text.to_owned(),
        |at| {
            let (head, tail) = text.split_at(at + KEY.len());
            head.to_owned() + tail.trim_start_matches(|c: char| c.is_ascii_digit())
        },
    )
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
    let answer = get(addr, target).await;
    assert_eq!(answer.status, 200, "{target}: {}", answer.text());
    assert_eq!(timeless(answer.text()), timeless(&doc), "{target}");
}

// Property (`http::data_routes_equal_query`): the body of each data route is, byte for byte without `as_of_ms`, the
// document that the query core gives for the same question. Source of truth: the core, asked here with questions that
// are written by hand and not parsed; each answer holds a fact of the fixture, so no two empty documents are compared.
#[tokio::test]
async fn data_routes_equal_query() {
    let db = world().await;
    let app = app(&db).await;
    let addr = start(Arc::clone(&app), http::api(), Router::new()).await;
    let q = &app.query;
    let one = Input::Hex(event_id(1));

    let doc = q.event(&one, None, ANSWER).await;
    same(addr, &format!("/v1/events/{}", id(1)), doc, &id(1)).await;
    let doc = q
        .event(&one, Some(1_796_774_400_000 + 7_200_000), ANSWER)
        .await;
    let target = format!("/v1/events/{}?at=2026-12-09T02:00:00Z", id(1));
    same(addr, &target, doc, "\"at_ms\":1796781600000").await;
    let article = format!("30023:{AUTHOR}:a,b");
    let named = bigbrotr_core::nip19::decode(&article).unwrap();
    let doc = q.event(&named, None, ANSWER).await;
    same(addr, &format!("/v1/events/{article}"), doc, &id(40)).await;

    let all = EventRelayFilter::Words(vec![PresenceWord::Unknown, PresenceWord::Served]);
    let doc = q
        .event_relays(&event_id(1), None, &all, 1, None, ANSWER)
        .await;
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
        .event_relays(&event_id(1), None, &all, 5, Some(&next), ANSWER)
        .await;
    let target = format!("{list}&limit=5&cursor={next}");
    same(addr, &target, doc, "wss://r2.example").await;
    let two = EventRelayFilter::Relay(relay(2));
    let doc = q
        .event_relays(&event_id(1), None, &two, 100, None, ANSWER)
        .await;
    let target = format!("/v1/events/{}/relays?relay=wss://r2.example", id(1));
    same(addr, &target, doc, "wss://r2.example").await;

    let filter = Filter::parse(br##"{"#t":["a,b"],"kinds":[1],"limit":2}"##, 0).unwrap();
    let doc = q.events(&filter, None, ANSWER).await;
    same(
        addr,
        "/v1/events?%23t=a,b&kinds=1&limit=2",
        doc,
        "\"next\":\"",
    )
    .await;
    let doc = q.count(&filter, ANSWER).await;
    same(
        addr,
        "/v1/events/count?%23t=a,b&kinds=1",
        doc,
        "\"count\":39",
    )
    .await;

    let limits = meta::limits(ANSWER, None, None);
    let doc = q.meta(&app.installation.about, limits, ANSWER).await;
    same(addr, "/v1/meta", doc, "\"first_insert_day\":\"2026-12-09\"").await;

    let author = PubKey(hex::decode(AUTHOR).unwrap().try_into().unwrap());
    let doc = q.author(&author, ANSWER).await;
    same(addr, &format!("/v1/authors/{AUTHOR}"), doc, "30023").await;

    let f = CoverageFilter {
        relay: Some(relay(1)),
        method: Some(Method::Req),
        since: Some(1_793_491_200),
        until: Some(1_796_083_199),
        ..CoverageFilter::default()
    };
    let doc = q.coverage(By::Relay, &f, 100, None, ANSWER).await;
    let target = "/v1/coverage?relay=wss://r1.example&method=req&month=2026-11";
    same(addr, target, doc, "\"covered_share\":1.0").await;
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

// Property: the same for each statistics question. Source of truth: as above.
#[tokio::test]
async fn stats_routes_equal_query() {
    let db = world().await;
    let app = app(&db).await;
    let addr = start(Arc::clone(&app), http::api(), Router::new()).await;
    let q = &app.query;
    let month = Range::month(202_611);
    let page = Paging {
        limit: 100,
        after: None,
    };

    let ask = EventsAsk {
        range: month,
        kinds: vec![1],
        period: Some(bigbrotr_core::doc::Period::Month),
        as_of: Some(20_796),
    };
    let doc = stats::events(q, &ask, page, ANSWER).await;
    let target = "/v1/stats/events?month=2026-11&kinds=1&period=month&as_of=2026-12-09";
    same(addr, target, doc, "\"events\":10").await;
    let first = Paging { limit: 1, ..page };
    let doc = stats::events(q, &EventsAsk::default(), first, ANSWER).await;
    let next = doc.as_ref().unwrap().page.next.clone().unwrap();
    same(
        addr,
        "/v1/stats/events?limit=1",
        doc,
        "\"start\":\"2026-11-28\"",
    )
    .await;
    let second = Paging {
        limit: 1,
        after: Some(&next),
    };
    let doc = stats::events(q, &EventsAsk::default(), second, ANSWER).await;
    let target = format!("/v1/stats/events?limit=1&cursor={next}");
    same(addr, &target, doc, "\"kind\":5").await;

    let ask = ReplicationAsk {
        range: month,
        ..ReplicationAsk::default()
    };
    let doc = stats::replication(q, &ask, page, ANSWER).await;
    let target = "/v1/stats/replication?since=2026-11&until=2026-11";
    same(addr, target, doc, "\"events\":10").await;
    let ask = ReplicationAsk {
        range: month,
        kinds: vec![1, 5],
        count_by: CountBy::ContentGroups,
        as_of: None,
    };
    let doc = stats::replication(q, &ask, page, ANSWER).await;
    let target = "/v1/stats/replication?month=2026-11&kinds=5,1&count_by=content_groups";
    same(addr, target, doc, "\"events\":7").await;

    let ask = AuthorsAsk {
        range: month,
        period: Some(bigbrotr_core::doc::Period::Month),
        as_of: None,
    };
    let doc = stats::authors(q, &ask, page, ANSWER).await;
    let target = "/v1/stats/authors?month=2026-11&period=month";
    same(addr, target, doc, "\"authors\":5").await;

    let doc = stats::deletions(q, &DeletionsAsk::default(), page, ANSWER).await;
    same(addr, "/v1/stats/deletions", doc, "\"month\":\"2026-11\"").await;

    let ask = OverlapAsk {
        range: month,
        pair: Some((relay(1), relay(2))),
        group_containment: 0.3,
        group_min_shared: 2,
        ..OverlapAsk::default()
    };
    let doc = stats::overlap(q, &ask, page, ANSWER).await;
    let target = "/v1/stats/overlap?month=2026-11&relay_a=wss://r1.example&relay_b=wss://r2.example\
                  &group_containment=0.3&group_min_shared=2";
    same(addr, target, doc, "\"shared\":3").await;

    let ask = RelayAsk {
        url: relay(1),
        range: month,
        as_of: None,
    };
    let doc = stats::relay(q, &ask, ANSWER).await;
    let target = "/v1/stats/relays/wss/r1.example?month=2026-11";
    same(addr, target, doc, "wss://r1.example").await;
}

// Property (`http::relay_routes_equal_query`): the same for each relay resource, on a registry of 20 relays. Source of
// truth: as above.
#[tokio::test]
async fn relay_routes_equal_query() {
    let db = world().await;
    let app = app(&db).await;
    let addr = start(Arc::clone(&app), http::api(), Router::new()).await;
    let q = &app.query;

    let f = RelayFilter {
        scope: Scope::Known,
        state: vec![RelayState::Dormant, RelayState::Active],
        q: Some("r1".to_owned()),
        sort: Sort::Url,
        ..RelayFilter::default()
    };
    let doc = q.relays(&f, 4, None, ANSWER).await;
    let next = doc.as_ref().unwrap().next.clone().unwrap();
    let list = "/v1/relays?scope=known&state=active,dormant&q=r1&sort=url";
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
    let f = SessionFilter {
        method: Some(Method::Req),
        ..SessionFilter::default()
    };
    let doc = q.sessions(&relay(2), &f, 1, None, ANSWER).await;
    let target = "/v1/relays/wss/r2.example/-/sessions?method=req&limit=1";
    same(addr, target, doc, "\"method\":\"req\"").await;
}

// Property: a parameter that a route does not take, one given twice, and each value that its rule refuses is
// `400 invalid-filter` on its name, all of a request in one answer, and no answer holds the value. A reference that is
// no reference is one too. Source of truth: docs/spec/api.md#query-encoding, #time-values, #res-stats ("a parameter of a
// question that does not take it is 400 invalid-filter").
#[tokio::test]
async fn refused_by_name() {
    let db = TempDb::new().await;
    let addr = start(app(&db).await, http::api(), Router::new()).await;
    let event = format!("/v1/events/{}", id(1));
    let checks = "/v1/relays/wss/r1.example/-/checks";
    for (target, fields) in [
        (format!("{event}?marker=1"), json!(["marker"])),
        (format!("{event}?at=marker"), json!(["at"])),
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
            "/v1/relays?limit=501&sort=marker&scope=all&nip=%2B1&foo=1".to_owned(),
            json!(["scope", "nip", "sort", "limit", "foo"]),
        ),
        ("/v1/relays?limit=1&limit=2".to_owned(), json!(["limit"])),
        ("/v1/relays?limit=0".to_owned(), json!(["limit"])),
        (format!("{checks}?type=marker"), json!(["type"])),
        (
            format!("{checks}?month=2026-11&since=2026-11-02"),
            json!(["since"]),
        ),
        (
            format!("{checks}?since=2026-12-02&until=2026-12-01"),
            json!(["since"]),
        ),
        (
            "/v1/relays/wss/r1.example/-/sessions?since=1h&until=30d".to_owned(),
            json!(["since"]),
        ),
        ("/v1/relays/wss/r1.example?at=24h".to_owned(), json!(["at"])),
        (
            "/v1/coverage?by=month&method=req".to_owned(),
            json!(["method"]),
        ),
        ("/v1/coverage?since=24h".to_owned(), json!(["since"])),
        ("/v1/stats/events?since=24h".to_owned(), json!(["since"])),
        (
            "/v1/stats/events?count_by=marker".to_owned(),
            json!(["count_by"]),
        ),
        ("/v1/stats/events?period=week".to_owned(), json!(["period"])),
        ("/v1/stats/authors?kinds=1".to_owned(), json!(["kinds"])),
        (
            "/v1/stats/deletions?period=day".to_owned(),
            json!(["period"]),
        ),
        (
            "/v1/stats/overlap?relay_a=wss://r1.example&group_containment=NaN".to_owned(),
            json!(["relay_b", "group_containment"]),
        ),
        (
            "/v1/stats/relays/wss/r1.example?limit=1".to_owned(),
            json!(["limit"]),
        ),
        (
            "/v1/stats/events?as_of=2026-12".to_owned(),
            json!(["as_of"]),
        ),
        ("/v1/status?at=now".to_owned(), json!(["at"])),
        ("/v1/config?marker".to_owned(), json!(["marker"])),
    ] {
        let answer = get(addr, &target).await;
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
        assert!(!reasons.contains("marker"), "{target}: {reasons}");
    }
}

// Property: the router that the role mounts gives nothing to a request without a caller: each route of
// `/openapi.json`, with each of its methods, is `401 token-required`, before a parameter or an engine is read. Source of
// truth: docs/spec/api.md#access; the list of the routes is the document that the router writes of itself.
#[tokio::test]
async fn no_caller_no_answer() {
    let db = TempDb::new().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let surfaces = [bigbrotr_serve::settings::Surface::Api];
    let router = bigbrotr_serve::router(bare(&db).await, &surfaces);
    tokio::spawn(http::serve(listener, router, std::future::pending()));

    let routes = get(addr, "/openapi.json").await.ok();
    let paths = routes["paths"].as_object().unwrap();
    assert!(paths.len() > 15, "{}", paths.len());
    for (path, methods) in paths {
        let path = path
            .replace("{relay}", "wss/r1.example")
            .replace("{id}", &id(1))
            .replace("{pubkey}", AUTHOR);
        assert!(!path.contains('{'), "{path}");
        for method in methods.as_object().unwrap().keys() {
            let target = format!("{path}?marker=1");
            let answer = send(addr, &method.to_uppercase(), &target, &[], "").await;
            assert_eq!(answer.status, 401, "{method} {path}: {}", answer.text());
            assert_eq!(answer.json()["type"], "/docs/problems#token-required");
            assert_eq!(answer.header("www-authenticate"), Some("Bearer"));
        }
    }
}

/// A row of the governor.
fn tick() -> Governor {
    Governor {
        at: SystemTime::now(),
        credit: 1 << 29,
        cap: 1 << 30,
        epoch_ms: 2000,
        live: Live::Reading,
        bulk: Bulk::MayStart,
        guard: Guard::None,
        p: Some(7.0),
        m: None,
        l: None,
        delayed: 0,
        rejected: 0,
        disk_free: 212_118_002_176,
        wanted: 0,
        reason: "calm: credit up".to_owned(),
        stages: json!({ "store": { "tables_bytes": 312_004_118u64, "volume_bytes": 500_000_000_000u64,
                                   "disk_free_min_bytes": 10_000_000_000u64 } }),
    }
}

// Property (`http::status_without_clickhouse`): once ClickHouse refuses every connection, `/v1/status` still answers
// `200` with its verdict and the running role, from the rows of PostgreSQL, `/v1/config` its document and `/v1/meta` all
// but its parts of the record, which are null; a data route answers `503 store-unavailable`. Source of truth: docs/spec/api.md#res-status and the two rows written here (every role: `query::status_without_clickhouse`).
#[tokio::test]
async fn status_without_clickhouse() {
    let db = TempDb::new().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = listener.local_addr().unwrap();
    let target = db.clickhouse_addr().to_owned();
    // Its connections are its own tasks: the end of the proxy ends them, and closes its port.
    let mut clickhouse = JoinSet::new();
    clickhouse.spawn(async move {
        let mut links = JoinSet::new();
        while let Ok((mut from, _)) = listener.accept().await {
            let target = target.clone();
            links.spawn(async move {
                let mut to = TcpStream::connect(target).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut from, &mut to).await;
            });
        }
    });
    let store = db.store_through(&db.reader().await, proxy).await;
    let app = query(&db, store).await;
    let addr = start(Arc::clone(&app), http::api(), Router::new()).await;
    let count = "/v1/events/count?kinds=1";
    assert_eq!(get(addr, count).await.ok()["count"], 0);
    governor::upsert(db.postgres(), &tick()).await.unwrap();
    let maintain = "INSERT INTO role_status VALUES ('maintain', now(), 'running', now(), '{}')";
    db.postgres().batch_execute(maintain).await.unwrap();

    clickhouse.shutdown().await;

    let gone = get(addr, count).await;
    assert_eq!(gone.status, 503, "{}", gone.text());
    assert_eq!(gone.json()["type"], "/docs/problems#store-unavailable");
    let status = get(addr, "/v1/status").await.ok();
    assert_eq!(status["format"], "bigbrotr.status/1");
    assert_eq!(status["verdict"]["state"], "ok", "{status}");
    assert_eq!(status["roles"]["maintain"]["state"], "running", "{status}");
    let meta = get(addr, "/v1/meta").await.ok();
    assert_eq!(meta["collection"]["roles"], json!(["collect"]));
    for part in ["collect", "record", "imports", "statistics"] {
        assert_eq!(meta[part], serde_json::Value::Null, "{part}: {meta}");
    }
    let doc = Ok(app.installation.config());
    same(addr, "/v1/config", doc, "\"collect.since\"").await;
}
