//! The places of `bigbrotr-pages` over HTTP: a page and its data are one answer.

use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use crate::common::{READ, asked, get};
use crate::public::open;
use crate::recorded::AUTHOR;
use crate::story::{NOTE, SECRET, WRITTEN, id, story};

/// The `href` of each link and the address of each file of `page`, those of other sites left out.
fn addresses(page: &str) -> Vec<String> {
    let of = |name: &str| -> Vec<String> {
        let parts = page.split(name).skip(1);
        let values = parts.filter_map(|part| part.split('"').next());
        values.map(|value| value.replace("&amp;", "&")).collect()
    };
    let all: Vec<String> = [of(" href=\""), of(" src=\"")].concat();
    let here = |address: &String| address.starts_with('/') && !address.starts_with("//");
    all.into_iter().filter(here).collect()
}

// Property: the page of an event, its JSON, its list as a file and the event alone say the same: each relay of the list
// stands on the page of the relays with its state, and the numbers of the states are those of the rows. What the reader asks
// wrong is refused with the words that are right. Source of truth: the copies that `story` writes for its note.
#[tokio::test]
async fn an_event_is_one_answer() {
    let db: TempDb = story("mara", "a <b>text</b>").await;
    let addr = open(&db).await;
    let note = id(NOTE);

    let doc = asked(addr, &format!("/v1/event/{note}"), READ).await.ok();
    let found = ["wss://r1.example", "wss://r2.example", "wss://r3.example"];
    assert_eq!(
        (
            &doc["copies"]["found"],
            &doc["copies"]["id_only"],
            &doc["relays"]["total"]
        ),
        (&json!(3), &json!(1), &json!(4)),
        "{doc}"
    );
    let page = get(addr, &format!("/event/{note}")).await;
    assert_eq!(page.status, 200, "{}", page.text());
    assert!(
        page.text().contains("Ran the numbers again."),
        "{}",
        page.text()
    );

    let every = get(addr, &format!("/v1/event/{note}/relays")).await.ok();
    let rows = every["relays"]["rows"].as_array().unwrap();
    let states = every["copies"].as_object().unwrap();
    assert!(rows.len() > 4, "{every}");
    for (state, n) in states {
        let of = rows.iter().filter(|row| row["state"] == **state).count();
        assert_eq!(json!(of), *n, "{state}");
        let list = format!("/event/{note}/relays?state={state}");
        let page = get(addr, &list).await;
        for row in rows.iter().filter(|row| row["state"] == **state) {
            let relay = row["relay"].as_str().unwrap();
            let host = relay.trim_start_matches("wss://");
            assert!(page.text().contains(host), "{list}: {relay}");
        }
    }

    let list = format!("/v1/event/{note}?list=relays");
    let alone = get(addr, &list).await.ok();
    assert_eq!(alone["relays"], doc["relays"]);
    let file = get(addr, &format!("{list}&format=csv&limit=3")).await;
    assert_eq!(file.header("content-type"), Some("text/csv; charset=utf-8"));
    let lines: Vec<&str> = file.text().lines().collect();
    assert!(lines[0].starts_with("\"relay\",\"state\","), "{lines:?}");
    for (line, relay) in lines[1..].iter().zip(found) {
        assert!(
            line.starts_with(&format!("\"{relay}\",\"found\"")),
            "{line}"
        );
    }
    let next = file.header("link").unwrap();
    let next = next.trim_start_matches('<').split('>').next().unwrap();
    assert_eq!(get(addr, next).await.text().lines().count(), 2, "{next}");

    let signed = get(addr, &format!("/v1/event/{note}?format=signed"))
        .await
        .ok();
    let names: Vec<&String> = signed.as_object().unwrap().keys().collect();
    assert_eq!(names.len(), 7, "{names:?}");
    assert_eq!(
        (&signed["id"], &signed["pubkey"]),
        (&json!(note), &json!(AUTHOR))
    );

    for (wrong, field, says) in [
        ("?list=relay", "list", "the lists are event.tags, relays, "),
        ("?format=csv", "format", "name it with list="),
        ("?state=found", "state", "no such parameter"),
        ("?after=5", "after", "no `next` of a list"),
        ("/relays?state=gone", "state", "not one of found, "),
    ] {
        let refused = get(addr, &format!("/v1/event/{note}{wrong}")).await;
        let errors: Value = refused.json()["errors"].clone();
        assert_eq!(
            (refused.status, &errors[0]["field"]),
            (400, &json!(field)),
            "{errors}"
        );
        assert!(errors.to_string().contains(says), "{errors}");
    }
    let unknown = get(addr, &format!("/event/{}", "ab".repeat(32))).await;
    assert_eq!(unknown.status, 404);
}

// Property: no text of a stranger is markup in the pages of an event or turns their line, and each link and each file of
// them is of this serve and answers. Source of truth: docs/spec/security.md#output, and the texts written here.
#[tokio::test]
async fn hostile_text_is_text() {
    let hostile = "\"><img src=x onerror=alert(1)><script src=//evil.example></script>\u{202e}";
    let db = story(hostile, hostile).await;
    let addr = open(&db).await;
    let mut all = Vec::new();
    for event in [NOTE, WRITTEN] {
        for of in ["", "/relays"] {
            let page = get(addr, &format!("/event/{}{of}", id(event))).await;
            let text = page.text();
            assert_eq!(page.status, 200, "{text}");
            for never in ["<img", "<script", "src=\"//", "\u{202e}"] {
                assert!(!text.contains(never), "{never}: {text}");
            }
            all.extend(addresses(text));
        }
    }
    all.sort();
    all.dedup();
    assert!(all.len() > 20, "{all:?}");
    for address in all {
        let answer = get(addr, address.split('#').next().unwrap()).await;
        assert_eq!(answer.status, 200, "{address}");
    }
}

// Property: each relay of the list is one row with a page of its own at every form of its address, its page and its data say
// the same, each link of both pages answers, and a path that can be a secret stands in none of them. Source of truth: the
// registry that `story` writes.
#[tokio::test]
async fn a_relay_has_a_page_and_its_data() {
    let db: TempDb = story("mara", "text").await;
    let addr = open(&db).await;
    let list = get(addr, "/relays?name=&now=&limit=500").await;
    assert_eq!(list.status, 200, "{}", list.text());
    let doc = get(addr, "/v1/relay/r1.example").await.ok();
    assert_eq!(doc["url"], "wss://r1.example", "{doc}");
    for form in [
        "r1.example",
        "wss/r1.example",
        "wss%3A%2F%2Fr1.example",
        "R1.example",
    ] {
        let page = get(addr, &format!("/relay/{form}")).await;
        assert_eq!(page.status, 200, "{form}: {}", page.text());
        assert!(page.text().contains("r1.example"), "{form}");
        let same = get(addr, &format!("/v1/relay/{form}")).await.ok();
        assert_eq!(same["known_since"], doc["known_since"], "{form}");
    }
    let page = get(addr, "/relay/wss/r1.example").await;
    for text in [list.text(), page.text()] {
        assert!(!text.contains(SECRET), "{text}");
        for address in addresses(text) {
            let answer = get(addr, address.split('#').next().unwrap()).await;
            assert_eq!(answer.status, 200, "{address}");
        }
    }
    let data = get(addr, "/v1/relays").await.ok();
    for row in data["relays"]["rows"].as_array().unwrap() {
        let host = row["relay"].as_str().unwrap().split("//").nth(1).unwrap();
        assert!(list.text().contains(host), "{row}");
    }
    let secret = format!("list=relays&format=csv&name=wss://nwc.example/{SECRET}");
    for (path, name) in [
        (
            "relays?list=relays&format=csv&name=R1&order=name",
            "relays-list-relays-name-r1-order-name",
        ),
        (
            "relay/wss/r1.example?list=checks&format=tsv&limit=5",
            "relay-wss-r1-example-list-checks",
        ),
        (
            &format!("relays?{secret}"),
            "relays-list-relays-name-wss-nwc-example-hidden",
        ),
    ] {
        let file = get(addr, &format!("/v1/{path}")).await;
        assert_eq!(file.status, 200, "{path}: {}", file.text());
        let said = file.header("content-disposition").unwrap();
        let end = if path.contains("tsv") { "tsv" } else { "csv" };
        let whole = format!("attachment; filename=\"bigbrotr-{name}.{end}\"");
        assert_eq!(said, whole, "{path}");
    }
    for (path, status) in [
        ("/relay/nobody.example", 404),
        ("/relay/nobody", 400),
        ("/v1/relay/r1.example?limit=0", 400),
        ("/v1/relay/r1.example?after=5", 400),
        ("/relays?order=age", 400),
    ] {
        assert_eq!(get(addr, path).await.status, status, "{path}");
    }
}
