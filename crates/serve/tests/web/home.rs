//! The home and the universal box (docs/spec/web.md#home), over a socket.

use std::time::SystemTime;

use bigbrotr_serve::{http, web};
use serde_json::Value;

use crate::common::{OPS, app, asked, get, start};
use crate::markup::{Tag, said, tags};
use crate::recorded::{AUTHOR, D, id, world_with};
use crate::world::ch;

/// The words of `tags` with one space where the page has any.
fn words(tags: &[Tag]) -> String {
    said(tags).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `1301` as a page writes it.
fn count(n: &Value) -> String {
    bigbrotr_core::doc::thousands(n.as_u64().unwrap())
}

/// An event of the author whose id is the key of the author: 64 hex characters that are two things.
fn both() -> String {
    format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES \
         (1, unhex('{AUTHOR}'), 1795874591, unhex('{AUTHOR}'), unhex(repeat('00', 64)), [], 'two things', 10, 'full', {D})"
    )
}

// Property (`web::home_numbers_are_fields`): every number of the tiles, of the last complete day and of the coverage line
// is a field of its document, for the last month whose every day is complete, and the parts of the coverage add up to
// the collected relays. Source of truth: the documents of the API that the page names, over the same socket.
#[tokio::test]
async fn home_numbers_are_fields() {
    // the last complete day is `D`
    let day =
        format!("INSERT INTO active_authors (period, start, n, as_of) VALUES ('day', {D}, 4, {D})");
    let db = world_with(&[both(), day]).await;
    let health = "UPDATE relay SET health = CASE id WHEN 1 THEN 'up' WHEN 2 THEN 'up' WHEN 3 THEN 'down' ELSE health END";
    db.postgres().batch_execute(health).await.unwrap();
    db.census_measures(SystemTime::now()).await;
    // of the 18 relays the census has checked the three below
    let unchecked = "UPDATE relay SET health_until = NULL WHERE id > 3";
    db.postgres().batch_execute(unchecked).await.unwrap();
    let checked = "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, ip) \
         SELECT 'open', number, number, now64(3), 1, 1, 1, 'ok', \
                toIPv6(concat('::ffff:203.0.113.', toString(number))) FROM numbers(1, 3)";
    ch(&db, checked).await;
    let pages = web::with_api(web::pages());
    let addr = start(app(&db).await, http::api(), pages).await;
    let answer = asked(addr, "/", OPS).await;
    assert_eq!(answer.status, 200, "{}", answer.text());
    let page = tags(answer.text());
    let text = words(&page);

    let months = asked(addr, "/v1/coverage?by=month", OPS).await.ok();
    assert_eq!(months["complete_to"], "2026-12-09");
    let items = months["items"].as_array().unwrap();
    let month = items
        .iter()
        .find(|item| item["month"] == "2026-11")
        .unwrap();
    let parts = [
        ("covered", "relays_covered"),
        ("partly", "partial"),
        ("refused", "refused"),
        ("paused", "paused"),
        ("not asked", "not_asked"),
    ];
    let sum: u64 = parts
        .iter()
        .map(|(_, field)| month[field].as_u64().unwrap())
        .sum();
    assert_eq!(Some(sum), month["relays_collected"].as_u64());
    let shown = parts.map(|(name, field)| format!("{name} {}", count(&month[field])));
    let coverage = format!(
        "Coverage of 2026-11: {} of {} collected relays covered the month",
        count(&month["relays_covered"]),
        count(&month["relays_collected"])
    );

    let keys = async |period: &str, start: &str| {
        let path = format!("/v1/stats/authors?period={period}&since={start}&until={start}");
        let doc = asked(addr, &path, OPS).await.ok();
        // the page names its documents
        assert!(
            page.iter()
                .any(|tag| tag.get("href") == Some(path.as_str())),
            "{path}"
        );
        doc["items"][0]["authors"].clone()
    };
    let of_month = keys("month", "2026-11").await;
    let of_day = keys("day", "2026-12-09").await;
    assert!(!of_month.is_null() && !of_day.is_null());

    let up = asked(addr, "/v1/relays/counts?by=health", OPS).await.ok();
    let health = |word: &str| {
        let items = up["items"].as_array().unwrap();
        let item = items.iter().find(|item| item["value"] == word);
        item.map_or("0".to_owned(), |item| count(&item["relays"]))
    };
    for wanted in [
        format!("Events seen, 2026-11{}", count(&month["events"])),
        format!("Keys that signed an event, 2026-11{}", count(&of_month)),
        format!("Relays up, now{}", health("up")),
        format!(
            "of {} collected on {} addresses",
            count(&up["total"]),
            count(&up["addresses"])
        ),
        // the parts add up to the collected relays
        format!(
            "down {} · not checked yet, or not sure: {}",
            health("down"),
            health("unknown")
        ),
        format!("2026-12-09: {} keys signed an event", count(&of_day)),
        coverage,
        shown.join(" · "),
    ] {
        assert!(text.contains(&wanted), "{wanted}: {text}");
    }

    // the box: a text that is two things gives the choice, and each of them alone its page
    let choice = get(addr, &format!("/go?q={AUTHOR}")).await;
    assert_eq!(choice.status, 200, "{}", choice.text());
    let choice = tags(choice.text());
    let links: Vec<&str> = choice.iter().filter_map(|tag| tag.get("href")).collect();
    let npub = links
        .iter()
        .find(|href| href.starts_with("/authors/npub1"))
        .unwrap();
    assert!(
        links.contains(&format!("/events/{AUTHOR}").as_str()),
        "{links:?}"
    );
    let to = get(
        addr,
        &format!("/go?q={}", npub.trim_start_matches("/authors/")),
    )
    .await;
    assert_eq!((to.status, to.header("location")), (303, Some(*npub)));
    let event = id(1);
    let to = get(addr, &format!("/go?q={event}")).await;
    let target = format!("/events/{event}");
    assert_eq!(
        (to.status, to.header("location")),
        (303, Some(target.as_str()))
    );
    let to = get(addr, "/go?q=WSS://R1.example/").await;
    assert_eq!(
        (to.status, to.header("location")),
        (303, Some("/events?relay=wss:%2F%2Fr1.example"))
    );
}
