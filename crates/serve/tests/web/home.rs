//! The home and the universal box (docs/spec/web.md#home), over a socket.

use bigbrotr_serve::{http, web};
use bigbrotr_store::pg::rows::governor;
use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use crate::common::{OPS, app, asked, bare, get, start, tick};
use crate::markup::{Tag, said, tags, within};
use crate::recorded::{AUTHOR, D, world_with};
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
    let health = "UPDATE relay SET health = CASE id WHEN 1 THEN 'up' WHEN 2 THEN 'up' WHEN 3 THEN 'flaky' ELSE health END";
    db.postgres().batch_execute(health).await.unwrap();
    // a word of the census holds while the census runs and has checked the relay
    let runs = "UPDATE role_status SET at = now() WHERE role = 'census'";
    db.postgres().batch_execute(runs).await.unwrap();
    let checked = "INSERT INTO checks (type, host, relay, at, round, monitor, method, status) \
         SELECT 'open', number, number, now64(3), 1, 1, 1, 'ok' FROM numbers(1, 3)";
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
        format!("flaky {} · down {}", health("flaky"), health("down")),
        format!("2026-12-09: {} keys signed an event", count(&of_day)),
        coverage,
        shown.join(" · "),
    ] {
        assert!(text.contains(&wanted), "{wanted}: {text}");
    }

    // `web::go_resolves` for a text that is two things, and for one of them alone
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
    let event = format!("{:064x}", 1);
    let to = get(addr, &format!("/go?q={event}")).await;
    let target = format!("/events/{event}");
    assert_eq!(
        (to.status, to.header("location")),
        (303, Some(target.as_str()))
    );
    let to = get(addr, "/go?q=WSS://R1.example/").await;
    assert_eq!(
        (to.status, to.header("location")),
        (303, Some("/relays/wss/r1.example"))
    );
}

// Property (`web::home_before_first_day`, `web::home_draws_what_exists`): before the first complete day the page has no
// tile and no zero, and says when the overview appears; only an operator reads there how the start goes. Source of
// truth: docs/spec/web.md#home over an empty pair of databases.
#[tokio::test]
async fn home_before_first_day() {
    let db = TempDb::new().await;
    let addr = start(bare(&db).await, http::api(), web::pages()).await;
    let visitor = get(addr, "/").await;
    assert_eq!(visitor.status, 200, "{}", visitor.text());
    let text = words(&tags(visitor.text()));
    let sentence = "The overview appears after the first complete insert day";
    assert!(text.contains(sentence), "{text}");
    assert!(
        text.contains("00:30 UTC: the statistics job closes the day"),
        "{text}"
    );
    for absent in [
        "Events seen",
        "Keys that signed",
        "Relays up",
        "Coverage of",
        "bigbrotr status",
        "1970",
    ] {
        assert!(!text.contains(absent), "{absent}: {text}");
    }
    // no row of collect yet: no status, and still a page
    let operator = asked(addr, "/", OPS).await;
    assert_eq!(operator.status, 200, "{}", operator.text());
    assert!(operator.text().contains(sentence));
    governor::upsert(db.postgres(), &tick()).await.unwrap();
    let operator = asked(addr, "/", OPS).await;
    let operator = tags(operator.text());
    let first = words(within(&operator, "summary"));
    assert!(
        first.contains("the first screen of bigbrotr status"),
        "{first}"
    );

    // Property (`web::go_resolves`, `web::go_refuses_nsec`): each form of the table of docs/spec/web.md#home that needs
    // no stored thing has its target or its page, and what looks like a secret key comes back nowhere. Source of
    // truth: that table.
    for (input, target) in [
        ("kind%201", "/kinds/1"),
        ("kind:1", "/kinds/1"),
        ("7", "/kinds/7"),
        ("%23Nostr", "/events?%23t=nostr"),
        ("%2030023%20", "/kinds/30023"),
    ] {
        let to = get(addr, &format!("/go?q={input}")).await;
        assert_eq!(
            (to.status, to.header("location")),
            (303, Some(target)),
            "{input}"
        );
    }
    let nothing = "ab".repeat(32);
    let secret = format!("nsec1{}", "q".repeat(58));
    for (input, status, says) in [
        (nothing.as_str(), 404, "No event or author with this id"),
        (
            "relay.example.com",
            404,
            "No relay with this address in the registry",
        ),
        ("wss://127.0.0.1", 404, "No relay can have this address"),
        (
            "name@example.org",
            200,
            "A NIP-05 name is not resolved: BigBrotr never asks another host",
        ),
        ("two%20words", 200, "Not a form this box knows."),
        ("", 200, "The forms it takes"),
        (
            &secret,
            400,
            "This looks like a secret key: never paste it anywhere",
        ),
    ] {
        let answer = get(addr, &format!("/go?q={input}")).await;
        let text = words(&tags(answer.text()));
        assert_eq!(answer.status, status, "{input}: {text}");
        assert!(text.contains(says), "{input}: {text}");
        assert!(!answer.text().contains(&secret), "{input}");
    }
    assert_eq!(get(addr, "/go?q=1&x=1").await.status, 400);
}
