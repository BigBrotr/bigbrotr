//! The pages about the installation, `/config` and `/about` (docs/spec/web.md#config, #about), over a socket.

use bigbrotr_query::config::KeyValue;
use bigbrotr_serve::{http, web};
use bigbrotr_store::pg::rows::governor;
use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use crate::common::{AGENT, OPS, READ, asked, bare, get, private, query, shown, start, tick};
use crate::markup::{Tag, said, tags, within};

/// The words of `tags` with one space where the page has any.
fn words(tags: &[Tag]) -> String {
    said(tags).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The leaves of a document that a page must show, with their paths.
fn leaves(path: &str, value: &Value, out: &mut Vec<(String, Value)>) {
    match value {
        Value::Object(fields) => {
            for (name, value) in fields {
                leaves(&format!("{path}.{name}"), value, out);
            }
        }
        Value::Array(list) if list.iter().any(Value::is_object) => {
            for one in list {
                leaves(path, one, out);
            }
        }
        Value::Null => {}
        one => out.push((path.to_owned(), one.clone())),
    }
}

/// `2147483648` with its groups.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let groups: Vec<&str> = digits
        .as_bytes()
        .rchunks(3)
        .rev()
        .map(|group| std::str::from_utf8(group).unwrap())
        .collect();
    groups.join(",")
}

// Property (`web::config_page`): the page shows each value of `/v1/config` and the one way to change it; it says neither
// `not applied` nor `restart needed`, and nobody but an operator reads it. Source of truth: the document of the API over
// the same socket, and docs/spec/config.md#reload.
#[tokio::test]
async fn config_page() {
    let db = TempDb::with_views().await;
    governor::upsert(db.postgres(), &tick()).await.unwrap();
    let addr = start(bare(&db).await, http::api(), web::pages()).await;
    let doc = asked(addr, "/v1/config", OPS).await.ok();
    let answer = asked(addr, "/config", OPS).await;
    assert_eq!(answer.status, 200, "{}", answer.text());
    let page = tags(answer.text());
    let all_words = words(&page);

    let mut all = Vec::new();
    for key in [
        "memory",
        "collect",
        "disk",
        "traffic",
        "filters",
        "history_from",
    ] {
        leaves(key, &doc[key], &mut all);
    }
    assert!(all.len() > 35, "{}", all.len());
    // the exact count of a short number is in its title
    let titles: Vec<&str> = page.iter().filter_map(|tag| tag.get("title")).collect();
    for (path, value) in all {
        let is_shown = match &value {
            Value::Number(n) => {
                let exact = grouped(n.as_u64().unwrap());
                let text = |at: &str| at.replace(',', "").contains(&exact.replace(',', ""));
                text(&all_words) || titles.iter().any(|title| text(title))
            }
            Value::String(text) => all_words.contains(text),
            Value::Bool(is_on) => {
                let of_it = if path == "filters.live_known" {
                    "the kinds that a NIP names and those of the record"
                } else {
                    "seed list"
                };
                all_words.contains(of_it) == *is_on
            }
            Value::Array(list) => list.iter().all(|one| all_words.contains(&one.to_string())),
            _ => false,
        };
        assert!(is_shown, "{path}: {value}");
    }
    let keys = words(within(&page, "keys"));
    for value in doc["values"].as_array().unwrap() {
        let key = value["key"].as_str().unwrap();
        assert!(
            keys.contains(&format!("{key}{}", value["value"])),
            "{key}: {keys}"
        );
    }
    let change = words(within(&page, "change"));
    let steps = [
        "bigbrotr config check",
        "bigbrotr config env && docker compose up -d",
    ];
    assert!(steps.iter().all(|step| change.contains(step)), "{change}");
    assert!(all_words.contains(AGENT), "{all_words}");
    // the verdict of the frame is there too, so nothing of an answered page is unknown
    for never in ["not applied", "restart needed", "unknown"] {
        assert!(!all_words.contains(never), "{never}");
    }

    assert_eq!(get(addr, "/config").await.status, 401);
    assert_eq!(asked(addr, "/config", READ).await.status, 403);
    assert_eq!(asked(addr, "/config?x=1", OPS).await.status, 400);
}

// Property: a value that the last `config env` read, and that this serve has not taken yet, is on the page as what that file
// says, and what a reader can open stays that of this serve. Source of truth: docs/spec/config.md#serve-shows, and the
// surfaces of `about` in `common`, with no relay.
#[tokio::test]
async fn config_page_before_the_restart() {
    let db = TempDb::with_views().await;
    let app = bare(&db).await;
    let mut next = shown();
    next.loaded.values.push(KeyValue {
        key: "serve.surfaces".to_owned(),
        value: serde_json::json!(["web", "api", "relay"]),
    });
    app.installation.show(next);
    let addr = start(app, http::api(), web::pages()).await;
    let page = tags(asked(addr, "/config", OPS).await.text());
    let all = words(&page);
    assert!(all.contains("the file as the last bigbrotr config env read it"));
    let keys = words(within(&page, "keys"));
    assert!(
        keys.contains("serve.surfaces[\"web\", \"api\", \"relay\"]"),
        "{keys}"
    );
    assert!(keys.contains("A role has a change once docker compose up -d has made it again."));
    let block = words(within(&page, "anonymous"));
    let off = "relay interfaceoffthis serve has no relay interface";
    assert!(block.contains(off), "{block}");
}

// Property (`web::config_anonymous_block`): in `public` mode the block names the access mode, the budget of one
// anonymous request, the quota of an address and each public resource, and says that a marked event is served with its
// mark; in `private` mode it says that nothing is open. Source of truth: the index of the API for the resources,
// `/v1/meta` as an anonymous reader gets it for the numbers, docs/spec/web.md#config for the words.
#[tokio::test]
async fn config_anonymous_block() {
    let db = TempDb::with_views().await;
    let public = start(bare(&db).await, http::api(), web::pages()).await;
    let page = tags(asked(public, "/config", OPS).await.text());
    let block = words(within(&page, "anonymous"));
    let index = get(public, "/v1").await.ok();
    let limits = &get(public, "/v1/meta").await.ok()["limits"];
    assert_eq!(limits["budget"]["max_rows_to_read"], 20_000_000);
    assert_eq!(limits["quota"]["per_minute"], 200_000_000);
    let at_once = format!("{} requests at once", limits["quota"]["requests_at_once"]);
    for words in [
        "public mode",
        "at most 20 M rows read",
        "200 M rows read a minute",
        &at_once,
        "asked to delete or to vanish, or that expired, with its mark",
        "mailto:ops@example.org",
    ] {
        assert!(block.contains(words), "{words}: {block}");
    }
    assert!(!block.contains("Nothing."), "{block}");
    let (open, never) = block.split_once("never: /v1").unwrap();
    for route in index["routes"].as_array().unwrap() {
        let path = route["path"].as_str().unwrap();
        let place = match route["access"].as_str().unwrap() {
            "public" => open,
            _ => &format!("/v1{never}"),
        };
        assert!(place.contains(path), "{path}: {place}");
    }

    let operator = query(&db, "bigbrotr").await;
    let private = start(private(&db, operator).await, http::api(), web::pages()).await;
    let page = tags(asked(private, "/config", OPS).await.text());
    let block = words(within(&page, "anonymous"));
    assert!(
        block.contains("Nothing. Every page needs a token."),
        "{block}"
    );
}

// Property: every reader who may read opens the page about the installation, with the limits of that reader, and the
// operator of a relay reads there what the page of the relay says after a refusal, with the way to that page; its fields
// are tested beside its template. Source of truth: `/v1/meta` for the same reader, and docs/spec/census.md#refusals.
#[tokio::test]
async fn about_page() {
    let db = TempDb::with_views().await;
    let addr = start(bare(&db).await, http::api(), web::pages()).await;
    let visitor = get(addr, "/about").await;
    assert_eq!(visitor.status, 200, "{}", visitor.text());
    let state_of = |answer: &str| words(within(&tags(answer), "state"));
    let doc = get(addr, "/v1/meta").await.ok();
    assert_eq!(doc["limits"]["quota"]["per_minute"], 200_000_000);
    let state = state_of(visitor.text());
    assert!(state.contains("200 M rows read a minute"), "{state}");
    let page = tags(visitor.text());
    let contact = "mailto:ops@example.org";
    assert!(page.iter().any(|tag| tag.get("href") == Some(contact)));
    let operators = words(within(&page, "operators"));
    assert!(operators.contains(AGENT), "{operators}");
    // the words that the page of a relay says of a refusal are those of the one rule
    let rule = include_str!("../../../../docs/spec/census.md");
    for (word, until) in [
        ("waiting (rate limit)", " until <time>"),
        ("refuses this installation", " since <date>"),
    ] {
        assert!(rule.contains(&format!("\"{word}{until}\"")), "{word}");
        assert!(operators.contains(&format!("“{word}”")), "{operators}");
    }
    assert!(
        operators.contains("gets one connection a day"),
        "{operators}"
    );
    let block = within(&page, "operators");
    assert!(block.iter().any(|tag| tag.get("href") == Some("/relays")));

    let operator = asked(addr, "/about", OPS).await;
    let state = state_of(operator.text());
    assert!(state.contains("no limit a minute"), "{state}");
}
