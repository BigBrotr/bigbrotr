//! The event list and a statistic over HTTP: a walk to its end, the marks of the items, a kind that is not stored, and a
//! table in its rebuild.

use std::collections::BTreeSet;
use std::sync::Arc;

use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::{EventId, Kind, Level};
use bigbrotr_serve::http::{self, Pages};
use bigbrotr_serve::web;
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use crate::api::{answer, answer_to};
use crate::common::{READ, app, private, query_storing, start};
use crate::record::done;
use crate::recorded::{self, D, id, world};

/// The ids of the items of a page.
fn ids(page: &Value) -> Vec<String> {
    let items = page["items"].as_array().unwrap().iter();
    let id = |item: &Value| item["event"]["id"].as_str().unwrap().to_owned();
    items.map(id).collect()
}

// Property (`http::cursor_walk`): 1,234 events come over three pages of 500, each id once, and `next` is null on the last
// one alone; a cursor goes with its filter; a walk by arrival ends with an empty page whose `next` is no null. Source of
// truth: the ids of the fixture and docs/spec/api.md#pagination, #arrival.
#[tokio::test]
async fn cursor_walk() {
    let db = TempDb::with_views().await;
    recorded::events(&db, 1_234).await;
    let addr = start(app(&db).await, http::api(), Pages::default()).await;
    let all: BTreeSet<String> = (1..=1_234).map(id).collect();

    for (sort, sizes) in [
        ("created_at", vec![500, 500, 234]),
        ("arrived_ms", vec![500, 500, 234, 0]),
    ] {
        let (mut found, mut pages, mut after) = (Vec::new(), Vec::new(), String::new());
        for _ in &sizes {
            let target = format!("/v1/events?sort={sort}&limit=500{after}");
            let page = answer(addr, &target).await.ok();
            let of_page = ids(&page);
            pages.push(of_page.len());
            found.extend(of_page);
            let is_last = pages.len() == sizes.len();
            let is_end = page["next"].is_null();
            assert_eq!(is_end, is_last && sort == "created_at", "{sort}, {pages:?}");
            after = format!("&cursor={}", page["next"].as_str().unwrap_or_default());
        }
        assert_eq!(pages, sizes, "{sort}");
        assert_eq!(found.len(), all.len(), "{sort}: an id twice");
        assert_eq!(BTreeSet::from_iter(found), all, "{sort}");
    }

    let page = answer(addr, "/v1/events?limit=1").await.ok();
    let next = page["next"].as_str().unwrap();
    let other = answer(addr, &format!("/v1/events?kinds=1&cursor={next}")).await;
    assert_eq!(other.status, 400, "{}", other.text());
    assert_eq!(
        other.json()["type"],
        "/docs/problems#cursor-filter-mismatch"
    );
}

// Property: a wrong question of the relays of an event is `400` whether the record has the event or not, at the API and at
// the page: a text that is no cursor, by an id and by an address, and the cursor of another event by an id. With no cursor
// the same unknown event is `404`. Source of truth: docs/spec/api.md#pagination, #errors ("cursor-filter-mismatch"), and
// the events of the fixture.
#[tokio::test]
async fn a_wrong_cursor_is_wrong_for_any_event() {
    let db = world().await;
    let addr = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
    let words = "presence=served,announced,absent,unknown&limit=1";
    let path = |event: &str| format!("/v1/events/{event}/relays?{words}");
    let page = answer(addr, &path(&id(1))).await.ok();
    let next = page["next"].as_str().unwrap();
    let (unknown, address) = ("ee".repeat(32), format!("30023:{}:none", "ee".repeat(32)));
    let note = nip19::encode(&Input::Hex(EventId([0xee; 32])));
    let (no_cursor, mismatch) = ("invalid-filter", "cursor-filter-mismatch");
    for (event, cursor, problem) in [
        (&unknown, "marker", no_cursor),
        (&address, "marker", no_cursor),
        (&unknown, next, mismatch),
        (&id(2), next, mismatch),
    ] {
        let wrong = answer(addr, &format!("{}&cursor={cursor}", path(event))).await;
        assert_eq!(wrong.status, 400, "{event}: {}", wrong.text());
        let of = format!("/docs/problems#{problem}");
        assert_eq!(wrong.json()["type"], of, "{event}, {cursor}");
    }
    for (cursor, status) in [
        ("&cursor=marker", 400),
        (&format!("&cursor={next}"), 400),
        ("", 404),
    ] {
        let page = answer(addr, &format!("/events/{note}?{words}{cursor}")).await;
        assert_eq!(page.status, status, "{cursor}: {}", page.text());
    }
    for event in [&unknown, &address] {
        assert_eq!(answer(addr, &path(event)).await.status, 404, "{event}");
    }
}

// Property (`http::events_marks_and_rebuilding`): each item of a list has its four marks; a filter whose kinds are all
// stored at `skip` has no list, with the word for it and the kinds; a statistic whose table is in its rebuild is the last
// good one and says so. Source of truth: docs/spec/api.md#res-events, #res-stats, the policy and the state written here.
#[tokio::test]
async fn events_marks_and_rebuilding() {
    let db = world().await;
    let kinds = KindPolicy::new(&[(Selector::Kind(Kind(4)), Level::Skip)], Level::Full).unwrap();
    let core = query_storing(&db, db.store_as(&db.reader().await).await, kinds).await;
    let app = private(&db, core).await;
    let addr = start(Arc::clone(&app), http::api(), Pages::default()).await;

    let page = answer_to(addr, "/v1/events?limit=3", READ).await.ok();
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    for item in items {
        let marks = item["marks"].as_object().unwrap();
        let names: Vec<&str> = marks.keys().map(String::as_str).collect();
        let four = [
            "deletion_requested",
            "vanish_requested",
            "replaced",
            "expired",
        ];
        assert_eq!(BTreeSet::from_iter(names), BTreeSet::from(four), "{item}");
        assert!(marks.values().all(Value::is_boolean), "{item}");
    }

    let page = answer_to(addr, "/v1/events?kinds=4", READ).await.ok();
    assert_eq!(
        (&page["items"], &page["next"]),
        (&Value::Null, &Value::Null)
    );
    assert_eq!(page["missing"], json!({"items": "not_collected"}));
    assert_eq!(page["skipped_kinds"], json!([4]));

    let target = "/v1/stats/events?month=2026-11";
    let before = answer_to(addr, target, READ).await.ok();
    assert_eq!(before["rebuilding"], Value::Null);
    done(&db, "kind_day", D, "rebuilding").await;
    let during = answer_to(addr, target, READ).await.ok();
    assert_eq!(during["rebuilding"]["good_as_of"], "2026-12-09");
    assert_eq!(during["items"], before["items"]);
    assert_ne!(during["items"], json!([]));
}
