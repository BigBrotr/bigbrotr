//! The first answers (docs/spec/api.md#res-index): the index of the routes and the resolver, over a socket.

use std::collections::BTreeSet;
use std::time::SystemTime;

use bigbrotr_core::nip19::{Input, decode, encode};
use bigbrotr_serve::http::{self, Limits, Pages, Trust};
use bigbrotr_store::ops::{Hooks, repair};
use bigbrotr_store::pg::rows::governor;
use bigbrotr_store::pg::rows::marked_day::{self, Locator};
use serde_json::{Value, json};

use crate::api::{answer_to, in_time};
use crate::common::{OPS, READ, app, asked, get, limited, send, start, tick};
use crate::http::log;
use crate::openapi::{document, misfits};
use crate::recorded::{AUTHOR, D, id, world};
use crate::world::{R, registry};

/// The path of a route over the fixture, with the parameters that it needs.
pub(crate) fn filled(path: &str) -> String {
    let path = path
        .replace("{relay}", "wss/r1.example")
        .replace("{id}", &id(1))
        .replace("{pubkey}", AUTHOR);
    match path.as_str() {
        "/v1/resolve" => format!("{path}?q={AUTHOR}"),
        "/v1/events/count" => format!("{path}?kinds=1"),
        // with no end the document has that of the minute
        "/v1/events" => format!("{path}?until=4102444800"),
        _ => path,
    }
}

// Property: the index lists each method of each path of `/openapi.json`, the list of the router, and no other one; each
// route answers with the document that the index names for it, as `/openapi.json` describes it, and the operator routes are the ones that a `read` token
// may not open. The limits are those of the caller: an anonymous request and a token each get their own. Source of
// truth: docs/spec/api.md#res-index, #access and #budget, and the answers of the routes.
#[tokio::test]
async fn index_lists_every_route() {
    let db = world().await;
    let sha256 = crate::world::fetched(&db, 1, b"{}", &[1_796_774_400_000]).await;
    governor::upsert(db.postgres(), &tick()).await.unwrap();
    let rank = crate::rank_from::wheel(41, 3);
    rank.write(&db).await;
    let addr = crate::rank_from::direct(&db, 1 << 20).await;

    let described = document();
    let index = asked(addr, "/v1", OPS).await.ok();
    let routes = index["routes"].as_array().unwrap();
    let mut listed = BTreeSet::new();
    for route in routes {
        let of = |key: &str| route[key].as_str().unwrap();
        let (method, path) = (of("method"), of("path"));
        assert!(
            listed.insert((method.to_owned(), path.to_owned())),
            "{path}"
        );
        let target = filled(path).replace("{sha256}", &sha256);
        let bearer = |secret: &str| format!("authorization: Bearer {secret}");
        let body = if method == "POST" {
            "{\"kinds\":[1]}"
        } else {
            ""
        };
        let (as_ops, as_reader) = (bearer(OPS), bearer(READ));
        let ask = async || send(addr, method, &target, &[&as_ops], body).await;
        let answer = in_time(ask).await;
        assert_eq!(
            misfits(&described, method, path, &answer),
            Vec::<String>::new()
        );
        let answer = answer.ok();
        assert_eq!(answer["format"], route["document"], "{path}: {answer}");
        let reader = send(addr, method, &target, &[&as_reader], body).await;
        let access = if reader.status == 403 {
            "ops"
        } else {
            "public"
        };
        assert_eq!(route["access"], access, "{path}: {}", reader.text());
    }
    assert_eq!(asked(addr, "/openapi.json", OPS).await.ok(), described);
    let mut served = BTreeSet::new();
    for (path, methods) in described["paths"].as_object().unwrap() {
        for method in methods.as_object().unwrap().keys() {
            served.insert((method.to_uppercase(), path.clone()));
        }
    }
    assert_eq!(listed, served);

    // with the limits that serve starts with
    let app = limited(&db, Limits::START, Trust::default()).await;
    let addr = start(app, http::api(), Pages::default()).await;
    let meta = asked(addr, "/v1/meta", OPS).await.ok();
    let limits = |meta: &Value| {
        let limits = &meta["limits"];
        json!([
            limits["budget"]["max_rows_to_read"],
            limits["budget"]["max_time_ms"],
            limits["quota"]["per_minute"]
        ])
    };
    assert_eq!(limits(&meta), json!([200_000_000, 10_000, null]));
    let reader = asked(addr, "/v1/meta", READ).await.ok();
    assert_eq!(limits(&reader), json!([200_000_000, 10_000, 200_000_000]));
    let nobody = get(addr, "/v1/meta").await.ok();
    assert_eq!(limits(&nobody)[0], 20_000_000);
    assert_eq!(limits(&nobody)[1], 5_000);
    assert_eq!(get(addr, "/v1?x=1").await.status, 400);
}

// Property (`resolve::over_http`): each form of an identifier gives its type, its one form and the path of its document,
// which answers `200` with that object; 64 hex characters that are an event and an author give both. What is not stored
// is `404` of its type, a text of another form `400`, and a secret key is `400` and in no line of the log. Source of
// truth: docs/spec/api.md#res-index, the table of docs/spec/web.md#home, and the record of the fixture.
#[tokio::test]
async fn resolve_over_http() {
    let log = log();
    let db = world().await;
    // the id of the event 1 is also the key of the author of one event
    let sql = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES \
         (1, unhex('{}'), 1795824000, unhex(repeat('ee', 32)), unhex(repeat('00', 64)), [], 'x', 1, 'full', {D})",
        id(1)
    );
    db.clickhouse().query(&sql).execute().await.unwrap();
    for l in [Locator::IdIndex, Locator::ByAuthor] {
        let marked = marked_day::mark(db.postgres(), l, D.into(), SystemTime::now());
        marked.await.unwrap();
    }
    let rebuilt = repair::rebuild_marked_with(db.store(), None, Hooks::default());
    rebuilt.await.unwrap();
    let addr = start(app(&db).await, http::api(), Pages::default()).await;
    let resolved = async |input: &str| {
        let input = input
            .replace('%', "%25")
            .replace('#', "%23")
            .replace(' ', "%20");
        answer_to(addr, &format!("/v1/resolve?q={input}"), OPS).await
    };

    let author = |hex: &str| match decode(hex) {
        Ok(Input::Hex(id)) => encode(&Input::Author(bigbrotr_core::PubKey(id.0))),
        other => panic!("{other:?}"),
    };
    let event = |hex: &str| match decode(hex) {
        Ok(Input::Hex(id)) => encode(&Input::Event(id)),
        other => panic!("{other:?}"),
    };
    let article = format!("30023:{AUTHOR}:a,b");
    let relay = "wss://r1.example";
    for (input, kind, one_form, also) in [
        (id(2), "event", id(2), None),
        (event(&id(2)), "event", id(2), None),
        (id(1), "event", id(1), Some("author")),
        (AUTHOR.to_owned(), "author", AUTHOR.to_owned(), None),
        (author(AUTHOR), "author", AUTHOR.to_owned(), None),
        (article.clone(), "coordinate", article.clone(), None),
        ("r1.example".to_owned(), "relay", relay.to_owned(), None),
        (
            "WSS://R1.example:443/".to_owned(),
            "relay",
            relay.to_owned(),
            None,
        ),
    ] {
        let doc = resolved(&input).await.ok();
        let of = json!([doc["type"], doc["id"], doc["also"][0]["type"]]);
        assert_eq!(of, json!([kind, one_form, also]), "{input}: {doc}");
        assert_eq!(doc["input"], input);
        for item in doc["also"].as_array().unwrap().iter().chain([&doc]) {
            let path = item["links"]["self"].as_str().unwrap();
            let linked = answer_to(addr, path, OPS).await.ok();
            let (format, own) = match item["type"].as_str().unwrap() {
                "event" => ("bigbrotr.event/1", linked["event"]["id"] == item["id"]),
                "coordinate" => ("bigbrotr.event/1", linked["event"]["id"] == id(40)),
                "author" => ("bigbrotr.author/1", linked["pubkey"] == item["id"]),
                _ => ("bigbrotr.relay/1", linked["relay"] == item["id"]),
            };
            assert_eq!((&linked["format"], own), (&json!(format), true), "{path}");
        }
    }

    let nothing = "4".repeat(64);
    for (input, what) in [
        (nothing.clone(), "event"),
        (event(&nothing), "event"),
        (author(&nothing), "author"),
        (format!("30023:{AUTHOR}:other"), "coordinate"),
        ("wss://nowhere.example".to_owned(), "relay"),
    ] {
        let answer = resolved(&input).await;
        assert_eq!(
            (answer.status, &answer.json()["what"]),
            (404, &json!(what)),
            "{input}"
        );
    }
    let secret = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
    for input in [
        secret,
        "kind 1",
        "#nostr",
        "name@r1.example",
        "two words",
        "",
    ] {
        let answer = resolved(input).await;
        assert_eq!(answer.status, 400, "{input}: {}", answer.text());
        assert_eq!(answer.json()["errors"][0]["field"], "q", "{input}");
        assert!(!answer.text().contains("nsec1"), "{}", answer.text());
    }
    assert_eq!(asked(addr, "/v1/resolve", OPS).await.status, 400);
    let lines = String::from_utf8(log.lock().unwrap().clone()).unwrap();
    assert!(lines.contains("/v1/resolve") && !lines.contains("nsec1"));
}

// Property (`relays::by_url`): `relay=` of the relay list gives the one relay of that URL with the path of its document,
// for a URL with a path, an IPv6 literal and a segment `-`, also when the relay is not collected. Only a token with the
// scope `ops` finds a relay with a secret path, by `relay=` and by the resolver; every other caller gets the answer of a
// URL that the registry does not hold, and no part of the path. Source of truth: docs/spec/api.md#res-relays,
// #res-index and #access, and the relays written here.
#[tokio::test]
async fn relays_by_url() {
    let db = crate::record::database().await;
    let key = "f1e2d3c4b5a6f7e8d9c0b1a2f3e4d5c6b7a8f9e0d1c2b3a4f5e6d7c8b9a0f1e2";
    let secret = format!("wss://paid.example.com/{key}");
    let open = [
        "wss://a.example.com/inbox",
        "ws://[2606:4700:4700::1111]:7777",
        "wss://b.example.com/-/checks",
    ];
    let relays = [
        R::active(1, open[0], 1, "up"),
        R::active(2, open[1], 2, "up").state("dormant"),
        R::active(3, open[2], 3, "up"),
        R::active(4, &secret, 4, "up"),
    ];
    registry(&db, &relays).await;
    let addr = start(app(&db).await, http::api(), Pages::default()).await;
    let ask = async |route: &str, url: &str, token: &str| {
        let target = format!("{route}={}", bigbrotr_core::url::escape(url));
        answer_to(addr, &target, token).await
    };

    for token in [OPS, READ] {
        for url in open {
            let page = ask("/v1/relays?relay", url, token).await.ok();
            let items = page["items"].as_array().unwrap();
            assert_eq!(items.len(), 1, "{url}: {page}");
            let path = items[0]["links"]["self"].as_str().unwrap();
            assert_eq!(
                answer_to(addr, path, token).await.ok()["relay"],
                url,
                "{path}"
            );
            let doc = ask("/v1/resolve?q", url, token).await.ok();
            assert_eq!(doc["links"]["self"], path, "{doc}");
        }
    }
    let page = ask("/v1/relays?relay", &secret, OPS).await.ok();
    assert_eq!(page["items"][0]["relay"], secret, "{page}");
    let doc = ask("/v1/resolve?q", &secret, OPS).await.ok();
    assert_eq!(
        (&doc["type"], &doc["id"]),
        (&json!("relay"), &json!(secret))
    );
    let page = ask("/v1/relays?relay", &secret, READ).await;
    assert_eq!(page.json()["items"], json!([]), "{}", page.text());
    let doc = ask("/v1/resolve?q", &secret, READ).await;
    assert_eq!(doc.status, 404, "{}", doc.text());
    assert!(!page.text().contains(&key[..12]) && !doc.text().contains(&key[..12]));
}

// Property (`http::resolve_knows_candidates`): the registry, a candidate of the census and a URL that nobody named are
// three answers, and the document, the page of the box, the relay document, the lists and the count of the events of a
// relay and its coverage give the same one; a relay with a secret
// path is a URL that nobody named for a reader without the scope `ops`, also as a candidate. The CLI prints the title of
// the same refusal (`show_says_why_a_relay_is_not_read`). Source of truth: docs/spec/web.md#home and the rows written here.
#[tokio::test]
async fn resolve_knows_candidates() {
    let db = crate::record::database().await;
    let key = "f1e2d3c4b5a6f7e8d9c0b1a2f3e4d5c6b7a8f9e0d1c2b3a4f5e6d7c8b9a0f1e2";
    let secret = format!("wss://paid.example.com/{key}");
    registry(&db, &[R::active(1, "wss://a.example.com", 1, "up")]).await;
    crate::world::candidates(&db, &["wss://waits.example.com", &secret]).await;
    let pages = bigbrotr_serve::web::pages();
    let addr = start(app(&db).await, http::api(), pages).await;
    let waits = "Not found: the census has not checked this URL yet";
    for (url, token, status, title) in [
        ("wss://a.example.com", READ, 200, ""),
        ("wss://waits.example.com", READ, 404, waits),
        ("wss://none.example.com", READ, 404, "Not found"),
        (&secret, OPS, 404, waits),
        (&secret, READ, 404, "Not found"),
    ] {
        let given = bigbrotr_core::url::escape(url);
        let doc = answer_to(addr, &format!("/v1/resolve?q={given}"), token).await;
        let path = url.replacen("://", "/", 1);
        let relay = answer_to(addr, &format!("/v1/relays/{path}"), token).await;
        let mut answers = vec![doc, relay];
        for path in [
            "/v1/events?relay",
            "/v1/events?sort=arrived_ms&relay",
            "/v1/events/count?relay",
            "/v1/coverage?relay",
        ] {
            answers.push(answer_to(addr, &format!("{path}={given}"), token).await);
        }
        for answer in &answers {
            assert_eq!(answer.status, status, "{url}: {}", answer.text());
            if status == 404 {
                assert_eq!(answer.json()["title"], title, "{url}");
            }
        }
        let page = asked(addr, &format!("/go?q={given}"), token).await;
        let says = page.text().contains("census has not checked this URL yet");
        assert_eq!(says, title == waits, "{url}: {}", page.text());
        assert_eq!(page.status, if status == 200 { 303 } else { 404 }, "{url}");
        let list = asked(addr, &format!("/events?relay={given}"), token).await;
        assert_eq!(list.status, status, "{url}: {}", list.text());
        let says = list.text().contains("waits for its first check");
        assert_eq!(says, title == waits, "{url}: {}", list.text());
        // the page has the text of its reader in the box, and no document repeats it
        let is_told = answers.iter().any(|a| a.text().contains(key));
        assert!(!is_told || token == OPS, "{url}");
    }
}
