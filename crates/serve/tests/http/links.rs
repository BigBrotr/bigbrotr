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
