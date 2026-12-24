//! The page of an author (docs/spec/web.md#author), over a socket. The words of its parts are tested beside its template.

use std::collections::BTreeSet;

use bigbrotr_serve::{http, web};
use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use crate::common::{OPS, app, asked, get, start};
use crate::markup::{Tag, said, tags, within};
use crate::recorded::{AUTHOR, D};
use crate::story::{LIST, MADE, SECRET, id, story};
use crate::world::ch;

/// The words of `tags` with one space where the page has any.
fn words(tags: &[Tag]) -> String {
    said(tags).split_whitespace().collect::<Vec<_>>().join(" ")
}

fn count(n: &Value) -> String {
    bigbrotr_core::doc::thousands(n.as_u64().unwrap())
}

/// The tables that the jobs make of the list of the author, whose first version is a day older than the note: r1 and r5
/// were read whole, r2 holds nothing of these days any more, r9 has a live session alone, and nobody reads the relay of
/// no session.
pub(crate) async fn listed(db: &TempDb) {
    let writes = [
        "wss://r1.example".to_owned(),
        "wss://r2.example".to_owned(),
        "wss://r5.example".to_owned(),
        "wss://r9.example".to_owned(),
        "wss://not.collected.example".to_owned(),
        format!("wss://nwc.example/{SECRET}"),
    ];
    let of_writes = writes.iter().map(|url| match url.as_str() {
        "wss://r2.example" => (url.as_str(), "write"),
        url => (url, ""),
    });
    let list = of_writes.chain([("wss://r3.example", "read"), ("", "")]);
    let list = list.map(|(url, marker)| {
        let since = MADE - 86_400;
        format!(
            "(unhex('{AUTHOR}'), '{url}', '{marker}', {since}, unhex('{}'), 18446744073709551615, 1)",
            id(LIST)
        )
    });
    let list: Vec<String> = list.collect();
    let key = &AUTHOR[..16];
    for sql in [
        format!("INSERT INTO write_relay_span VALUES {}", list.join(", ")),
        format!(
            "INSERT INTO author_relay VALUES (unhex('{key}'), 1, {D}, 1200), (unhex('{key}'), 4, {D}, 7)"
        ),
        "INSERT INTO relay_declared VALUES (1, 100, 60, 10, 5), (4, 100, 10, 10, 5)".to_owned(),
        format!(
            "INSERT INTO retention VALUES (2, now64(3), 2, 'anon', 0, {}, 1)",
            u64::from(D) * 86_400
        ),
        format!(
            "INSERT INTO derived_state (tbl, done_ins, epoch, canon, kept_months, state, updated) \
             SELECT arrayJoin(['author_relay', 'relay_declared', 'write_relay_span']), {D}, 1, \
                    max(version), [], 'ok', now64(3) FROM relay_canon"
        ),
    ] {
        ch(db, &sql).await;
    }
}

// Property (`web::author_blocks_equal_document`, `web::author_outbox`): the page of a key, which has one address, says the fields of its
// document: the counts, each declared relay with its counts or a reason, each relay with events, each kind, and the
// rows of the latest events. Source of truth: `/v1/authors/{pubkey}` and `/v1/events?authors=` over the same socket.
#[tokio::test]
async fn author_blocks_equal_document() {
    let db = story("mara", "a text").await;
    listed(&db).await;
    let addr = start(app(&db).await, http::api(), web::pages()).await;
    let moved = get(addr, &format!("/authors/{AUTHOR}")).await;
    assert_eq!(moved.status, 308, "{}", moved.text());
    let path = moved.header("location").unwrap().to_owned();
    assert!(path.starts_with("/authors/npub1"), "{path}");

    // a path that can be a secret is for the operator only
    for target in [path.clone(), format!("/v1{path}")] {
        let answer = get(addr, &target).await;
        assert_eq!(answer.status, 200, "{}", answer.text());
        let text = answer.text();
        assert!(text.contains("nwc.example/…"), "{target}: {text}");
        assert!(!text.contains(SECRET), "{target}: {text}");
    }

    let doc = asked(addr, &format!("/v1{path}"), OPS).await.ok();
    let answer = asked(addr, &path, OPS).await;
    assert_eq!(answer.status, 200, "{}", answer.text());
    let page = tags(answer.text());
    let part = |id: &str| words(within(&page, id));

    let list = doc["relay_list"].as_array().unwrap();
    assert!(!list.is_empty(), "{doc}");
    let declared = part("declared");
    let why = |reason: &str| match reason {
        "not_declared_for_writes" => "a read relay",
        "not_collected" => "not collected",
        "not_covered" => "not covered",
        "below_retention" => "below retention",
        other => panic!("{other}: {doc}"),
    };
    let reasons = list.iter().filter_map(|item| item["reason"].as_str());
    let reasons: BTreeSet<&str> = reasons.collect();
    assert_eq!(reasons.len(), 4, "a relay of each reason: {doc}");
    assert!(list.iter().any(|item| item["reason"].is_null()), "{doc}");
    for item in list {
        let relay = item["relay"].as_str().unwrap();
        assert!(declared.contains(relay), "{relay}: {declared}");
        if item["reason"].is_null() {
            let counts = format!("{} of {}", count(&item["seen"]), count(&item["expected"]));
            assert!(declared.contains(&counts), "{relay}: {counts}: {declared}");
        } else {
            assert!(
                declared.contains(why(item["reason"].as_str().unwrap())),
                "{relay}: {declared}"
            );
        }
    }
    let found = part("found");
    for item in doc["found_on"].as_array().into_iter().flatten().take(10) {
        let row = format!(
            "{}{}",
            item["relay"].as_str().unwrap(),
            count(&item["events"])
        );
        assert!(found.contains(&row), "{row}: {found}");
    }
    let kinds = part("kinds");
    for item in doc["kinds"].as_array().into_iter().flatten() {
        let events = count(&item["events"]);
        assert!(
            kinds.contains(&item["kind"].to_string()) && kinds.contains(&events),
            "{item}: {kinds}"
        );
    }
    assert!(words(&page).contains("mara"), "the name of the profile");
    let profile = part("profile");
    let versions = format!("the current one of {} version", doc["profile"]["versions"]);
    assert!(profile.contains(&versions), "{versions}: {profile}");
    assert!(profile.contains("a text"), "{profile}");

    let latest = asked(addr, &format!("/v1/events?authors={AUTHOR}&limit=10"), OPS)
        .await
        .ok();
    let ids = latest["items"].as_array().unwrap().iter();
    let ids: Vec<String> = ids
        .map(|item| format!("/events/{}", item["event"]["id"].as_str().unwrap()))
        .collect();
    let shown = within(&page, "latest")
        .iter()
        .filter_map(|tag| tag.get("href"));
    let shown: Vec<&str> = shown.filter(|href| href.starts_with("/events/")).collect();
    assert_eq!(shown, ids);

    assert_eq!(get(addr, "/authors/abc").await.status, 400);
    let npub = path.replace("/authors/", "");
    let nobody = get(addr, &format!("/authors/{}", "ab".repeat(32))).await;
    let nobody = get(addr, nobody.header("location").unwrap()).await;
    assert_eq!(nobody.status, 404, "{npub}");
}
