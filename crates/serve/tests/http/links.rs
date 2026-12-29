//! The links of a document over a socket (docs/spec/api.md#documents).

use std::net::SocketAddr;

use bigbrotr_serve::http;
use bigbrotr_serve::web;
use bigbrotr_store::pg::rows::governor;
use serde_json::{Value, json};

use crate::api::{answer, timeless};
use crate::common::{OPS, get, send, start, tick};
use crate::index::filled;
use crate::openapi::document;
use crate::recorded::{id, world};

/// The document of `target`, whose `links.self` gives it again, and that link.
pub(crate) async fn repeated(addr: SocketAddr, target: &str) -> (Value, String) {
    let first = answer(addr, target).await;
    let doc = first.ok();
    let link = &doc["links"]["self"];
    let link = link.as_str().unwrap_or_else(|| panic!("{target}: {link}"));
    let again = answer(addr, link).await;
    assert_eq!(again.status, 200, "{target}: {link}: {}", again.text());
    let (first, again) = (timeless(first.text()), timeless(again.text()));
    assert_eq!(first, again, "{target}: {link}");
    (doc.clone(), link.to_owned())
}

// Property (`links::self_repeats`): the `links.self` of the document of each `GET` route gives the same document, with
// the same link, byte for byte without `as_of_ms` and `cost`; that of a statistic kept per insert day names the day of
// its cut, and `links.methods` of each statistic is a block of the page. The next page of a list has a link of its own, with
// its cursor. A filter that came in a body has no link. Source of truth: docs/spec/api.md#documents, the routes of
// `/openapi.json`, and the answers themselves.
#[tokio::test]
async fn self_repeats() {
    let db = world().await;
    let sha256 = crate::world::fetched(&db, 1, b"{}", &[1_796_774_400_000]).await;
    governor::upsert(db.postgres(), &tick()).await.unwrap();
    // `/v1/status` has the age of a heartbeat in seconds, which moves between two requests: one later than now is 0 s old
    let beat = "UPDATE role_status SET at = to_timestamp(4102444800)";
    assert!(db.postgres().execute(beat, &[]).await.unwrap() > 0);
    crate::rank_from::wheel(41, 3).write(&db).await;
    let app = crate::common::seeded(&db).await;
    let addr = start(app, http::api(), web::with_api(web::base())).await;
    let methods = get(addr, "/docs/methods").await;
    let index = answer(addr, "/v1/stats").await.ok();
    let of_index = index["items"].as_array().unwrap().iter();
    let kept = of_index.filter(|question| question["as_of"] == "per_insert_day");
    let kept = kept.filter_map(|question| question["links"]["self"].as_str());
    let kept: Vec<&str> = kept
        .chain(["/v1/stats/summary", "/v1/stats/relays/"])
        .collect();

    let document = document();
    let paths = document["paths"].as_object().unwrap();
    let paths = paths.iter().filter(|(_, m)| m["get"].is_object());
    // the link of a resolved identifier is that of its object: `resolve::over_http`
    let paths = paths.filter(|(path, _)| *path != "/v1/resolve");
    let (mut linked, mut cuts, mut nexts, mut counted) = (0, 0, 0, 0);
    for (path, _) in paths {
        let target = filled(path).replace("{sha256}", &sha256);
        let (doc, link) = repeated(addr, &target).await;
        assert!(!link.contains("limit="), "{link}");
        linked += 1;
        if kept.iter().any(|question| path.contains(question)) {
            let as_of = doc["cut"]["as_of"].as_str().unwrap();
            assert!(link.contains(&format!("as_of={as_of}")), "{link}");
            cuts += 1;
        }
        if path.starts_with("/v1/stats/") {
            let block = doc["links"]["methods"].as_str().unwrap();
            let block = block.strip_prefix("/docs/methods#").unwrap();
            assert!(
                methods.text().contains(&format!("id=\"{block}\"")),
                "{path}"
            );
            counted += 1;
        }
        if doc.get("next").is_none() {
            continue;
        }
        let with = if target.contains('?') { '&' } else { '?' };
        let (doc, link) = repeated(addr, &format!("{target}{with}limit=1")).await;
        assert!(link.contains("limit=1"), "{link}");
        if let Some(next) = doc["next"].as_str() {
            let (page, own) = repeated(addr, &format!("{link}&cursor={next}")).await;
            assert_ne!(page["items"], doc["items"], "{link}");
            assert!(own.contains("limit=1&cursor="), "{own}");
            nexts += 1;
        }
    }
    assert!(linked > 30, "{linked} documents");
    assert!(
        cuts > 5 && counted > 15 && nexts > 10,
        "{cuts} {counted} {nexts}"
    );

    let bearer = format!("authorization: Bearer {OPS}");
    let body = format!("{{\"ids\":[\"{}\"]}}", id(1));
    let posted = send(addr, "POST", "/v1/events/query", &[&bearer], &body).await;
    let posted = posted.ok();
    assert_eq!(posted["items"].as_array().unwrap().len(), 1);
    assert_eq!(posted["links"], json!({ "self": null }));
}

// Property (`links::self_repeats`): a link gives its document again whatever the values hold: the characters that divide
// a query, a comma inside the value of a tag, an empty value, a list, both ends of a time on the clock, a relay by its
// URL. A parameter with its start value is not in it, a span is there as it was written, and a path of more than 8 KiB is
// none. Source of truth: docs/spec/api.md#documents and #query-encoding, the links by hand.
#[tokio::test]
async fn any_value_repeats() {
    let db = world().await;
    let app = crate::common::seeded(&db).await;
    let addr = start(app, http::api(), web::base()).await;
    let relays = format!("/v1/events/{}/relays", id(1));
    let checks = "/v1/relays/wss/r1.example/-/checks";
    for (target, link) in [
        (
            "/v1/events?%23t=caff%C3%A8+%26%23%25%2B=x&%23t=a,b&%23d=&kinds=5,1&until=4102444800",
            "/v1/events?%23d=&%23t=a,b&%23t=caff%C3%A8%20%26%23%25%2B%3Dx&kinds=1,5&until=4102444800".to_owned(),
        ),
        (
            "/v1/events?month=2026-11&limit=0&with=relays",
            "/v1/events?since=1793491200&until=1796083199&with=relays&limit=0".to_owned(),
        ),
        (
            "/v1/events?since=24h&until=4102444800&sort=created_at&limit=100",
            "/v1/events?since=24h&until=4102444800".to_owned(),
        ),
        (
            "/v1/events?sort=arrived_ms&arrived_since=2026-12-09&arrived_until=2026-12-09T10:00:00.5Z",
            "/v1/events?arrived_since=2026-12-09T00:00:00Z&arrived_until=2026-12-09T10:00:00.500Z&sort=arrived_ms"
                .to_owned(),
        ),
        (
            &format!("{relays}?at=2026-12-09T02:00:00.25Z&presence=unknown,served,unknown"),
            format!("{relays}?at=2026-12-09T02:00:00.250Z&presence=served,unknown"),
        ),
        (
            &format!("{relays}?relay=r2.example"),
            format!("{relays}?relay=wss:%2F%2Fr2.example"),
        ),
        (
            &format!("{checks}?since=1796688000&until=2026-12-09"),
            format!("{checks}?since=2026-12-08T00:00:00Z&until=2026-12-09T23:59:59Z"),
        ),
        (
            "/v1/relays?q=a%26b%23%25+%C3%A8&state=dormant,active&socket=spent,probe,spent&scope=collected",
            "/v1/relays?q=a%26b%23%25%20%C3%A8&socket=probe,spent&state=active,dormant&scope=collected".to_owned(),
        ),
        ("/v1/relays?state=active&scope=collected", "/v1/relays?state=active".to_owned()),
        ("/v1/relays?state=dormant&scope=known", "/v1/relays?state=dormant".to_owned()),
        (
            "/v1/relays?writes=stored,kept,stored&software=a%2Bb%26c&requires=payment&nip=40",
            "/v1/relays?nip=40&requires=payment&software=a%2Bb%26c&writes=kept,stored".to_owned(),
        ),
        ("/v1/relays?relay=R1.example&scope=known", "/v1/relays?relay=wss:%2F%2Fr1.example".to_owned()),
        ("/v1/relays/count?by=state", "/v1/relays/count".to_owned()),
        ("/v1/coverage?by=month&month=2026-11", "/v1/coverage?by=month&since=2026-11-01&until=2026-11-30".to_owned()),
        ("/v1/stats/authors?period=day", "/v1/stats/authors".to_owned()),
        (
            "/v1/stats/events?since=all&until=2026-12&as_of=2026-12-09",
            "/v1/stats/events?since=all&until=2026-12&as_of=2026-12-09".to_owned(),
        ),
        (
            "/v1/stats/replication?month=2026-11&compare=previous&as_of=2026-12-09",
            "/v1/stats/replication?month=2026-11&compare=previous&as_of=2026-12-09".to_owned(),
        ),
    ] {
        assert_eq!(repeated(addr, target).await.1, link, "{target}");
    }
    let of = |n: usize| format!("/v1/events?%23t={}&limit=1&until=9", "a".repeat(n));
    let most = 8 * 1024 - of(0).len();
    assert_eq!(repeated(addr, &of(most)).await.1.len(), 8 * 1024);
    // a quote is one byte of a request and three of a link
    let quotes = format!("/v1/events?%23t={}&until=9", "'".repeat(3_000));
    let long = answer(addr, &quotes).await;
    assert_eq!(long.ok()["links"], json!({ "self": null }));
}
