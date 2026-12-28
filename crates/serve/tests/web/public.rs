//! The interface and the API as a reader without a token gets them: every statement goes as `reader_public`, whose profile
//! holds the limits and refuses each setting (docs/spec/api.md#access).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_core::KindRuns;
use bigbrotr_serve::http::{self, App};
use bigbrotr_serve::web;
use bigbrotr_store::ops::text_index::TextIndex;
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use crate::common::{HOUR, READ, access, asked, get, installation, query, send, start, visitor};
use crate::markup::{said, tags, within};
use crate::recorded::AUTHOR;
use crate::story::{LIST, NOTE, id, story};

/// A serve in `public` mode over `db`: a request without a token reads as `reader_public`.
pub(crate) async fn open(db: &TempDb) -> SocketAddr {
    let operator = query(db, &db.reader().await).await;
    let anonymous = query(db, &visitor(db).await).await;
    let about = installation(&db.postgres_url()).await;
    let app = Arc::new(App::public(access(), operator, anonymous, about).limited(HOUR));
    start(app, http::api(), web::with_api(web::pages())).await
}

// Property: a reader without a token gets every page and every resource that a token of the scope `read` gets. Source of
// truth: docs/spec/api.md#access (what `public` mode opens) and the rows of `story`.
#[tokio::test]
async fn every_read_without_a_token() {
    let db = story("mara", "a text").await;
    crate::author::listed(&db).await;
    let addr = open(&db).await;

    let (note, list) = (id(NOTE), id(LIST));
    let relay = "/v1/relays/wss/r1.example";
    let mut targets: Vec<String> = [
        "/",
        "/map",
        "/coverage",
        "/kinds",
        "/kinds/1",
        "/events",
        "/events?kinds=1&since=2026-11-01",
        "/events?relay=wss://r1.example",
        "/about",
        "/relays",
        "/relays?view=collection",
        "/relays/wss/r1.example",
        "/relays/wss/r1.example?view=checks",
        "/relays/wss/r1.example?view=collection",
        "/relays/wss/r1.example?view=sessions",
        "/relays/wss/r1.example?view=docs",
        "/relays/compare",
        "/relays/compare?r=wss://r1.example&r=wss://r2.example",
        "/sitemap.xml",
        "/v1",
        "/v1/meta",
        "/v1/relays",
        "/v1/relays?sort=events_30d",
        "/v1/relays/count?by=network",
        "/v1/coverage",
        "/v1/events",
        "/v1/events?sort=arrived_ms",
        "/v1/events?with=relays",
        "/v1/events/count",
        "/v1/events/count?by=kind",
        "/v1/kinds",
        "/v1/stats",
        "/v1/stats/summary",
        "/v1/stats/author-volume",
        "/v1/stats/delay",
        "/v1/stats/events",
        "/v1/stats/replication",
        "/v1/stats/authors",
        "/v1/stats/cited",
        "/v1/stats/deletions",
        "/v1/stats/overlap",
        "/v1/stats/relays/wss/r1.example",
        "/v1/stats/arrival-spread",
        "/v1/stats/deletion-compliance",
        "/v1/stats/no-holder-left",
        "/v1/stats/relay-reach",
        "/v1/stats/relay-census",
        "/v1/stats/one-group",
        "/v1/stats/selective-absence",
        "/v1/stats/spot-checks",
        "/v1/stats/zaps",
    ]
    .map(str::to_owned)
    .to_vec();
    targets.extend(["", "/-/checks", "/-/sessions", "/-/nip11"].map(|of| format!("{relay}{of}")));
    for event in [&note, &list] {
        targets.push(format!("/events/{event}"));
        targets.push(format!("/v1/events/{event}"));
    }
    targets.push(format!("/v1/events/{note}/relays"));
    targets.push(format!("/v1/events?ids={note}"));
    targets.push(format!("/v1/events?authors={AUTHOR}&kinds=1"));
    targets.push(format!("/v1/resolve?q={note}"));
    targets.push(format!("/v1/authors/{AUTHOR}"));
    // the page of a key stands at its npub
    let author = get(addr, &format!("/authors/{AUTHOR}")).await;
    targets.push(author.header("location").unwrap().to_owned());
    for target in &targets {
        let read = asked(addr, target, READ).await;
        let nobody = get(addr, target).await;
        let both = (read.status, nobody.status);
        assert_eq!(both, (200, 200), "{target}: {}", nobody.text());
    }
}

// Property: a search, asked as a JSON body and as parameters, gives a reader without a token the events that hold its
// words, the newest first, with how many match at most; its count and its page say the same. Before the first month of the
// text index is built it gives none, and then the events of the months that are built, with the time from which on it
// read, also in words on the page; `/v1/meta` has the state, that time and the kinds of the index. Source of truth:
// docs/spec/api.md#search, applied by hand to the four texts written here.
#[tokio::test]
async fn a_search_without_a_token() {
    let db = TempDb::new().await;
    let index = TextIndex::of(db.store()).await.unwrap();
    index.on(&KindRuns::all()).await.unwrap();
    let texts = "['Nostr relays are fast', 'relays', 'fast relays, slow relays', 'fast']";
    let events = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
         SETTINGS exclude_materialize_skip_indexes_on_insert = '' \
         SELECT 1, unhex('{AUTHOR}'), 1795000000 + n, unhex(repeat(leftPad(toString(n), 2, '0'), 32)), \
                toFixedString('', 64), [], t, length(t), 'full', 20785 \
         FROM (SELECT {texts} AS t) ARRAY JOIN t, arrayEnumerate(t) AS n"
    );
    db.clickhouse().query(&events).execute().await.unwrap();
    let addr = open(&db).await;
    let says = async |state: &str, progress: u8, from: Option<u64>| {
        let index = json!({
            "state": state, "progress": progress, "from": from, "kinds": [[0, 65_535]], "stop": null
        });
        let row = format!(
            "INSERT INTO role_status (role, at, state, since, fields) \
             VALUES ('maintain', now(), 'running', now(), '{}') \
             ON CONFLICT (role) DO UPDATE SET fields = excluded.fields",
            json!({ "text_index": index })
        );
        db.postgres().batch_execute(&row).await.unwrap();
        let meta = get(addr, "/v1/meta").await.ok();
        assert_eq!(meta["surfaces"]["search"], state);
        meta
    };
    // two answers have one cursor when the list says its own end: without it the end moves with each minute
    let body = r#"{"search": "fast relays", "limit": 1, "until": 4102444800}"#;
    let search = async || send(addr, "POST", "/v1/events/query", &[], body).await;

    let meta = says("building", 41, None).await;
    assert_eq!(meta["search_progress"], 41);
    let refused = search().await;
    let doc = refused.json();
    assert_eq!(
        (refused.status, &doc["type"], &doc["progress"]),
        (503, &json!("/docs/problems#search-building"), &json!(41))
    );
    assert_eq!(refused.header("retry-after"), Some("60"));

    let of_page = async || get(addr, "/events?search=fast%20relays").await;
    let building = "The text index is being built, the newest months first.";
    let meta = says("building", 60, Some(1_795_000_002)).await;
    assert_eq!(meta["search_from"], 1_795_000_002);
    let part = search().await.ok();
    assert_eq!(part["items"].as_array().unwrap().len(), 1);
    assert_eq!(part["items"][0]["event"]["id"], "03".repeat(32));
    assert_eq!(
        [
            &part["searched_from"],
            &part["matching_at_most"],
            &part["next"]
        ],
        [&json!(1_795_000_002), &json!(1), &Value::Null]
    );
    let shown = of_page().await;
    assert_eq!(shown.status, 200, "{}", shown.text());
    assert!(shown.text().contains(building), "{}", shown.text());

    let meta = says("ready", 100, None).await;
    assert_eq!(
        [
            &meta["search_analyzer"],
            &meta["search_kinds"],
            &meta["search_progress"]
        ],
        [
            &json!({ "name": "bigbrotr", "version": 1 }),
            &json!([[0, 65_535]]),
            &Value::Null
        ]
    );
    let ids = |page: &Value| -> Vec<Value> {
        let items = page["items"].as_array().unwrap().iter();
        items.map(|item| item["event"]["id"].clone()).collect()
    };
    let (first, second) = (json!("03".repeat(32)), json!("01".repeat(32)));
    let page = search().await.ok();
    assert_eq!((ids(&page), &page["plan"]), (vec![first], &json!("search")));
    assert_eq!(page["matching_at_most"], 2);
    // The whole range was read: the key is absent, not null.
    assert_eq!(page.get("searched_from"), None);
    let words = "search=fast%20relays&limit=1&until=4102444800";
    assert_eq!(
        get(addr, &format!("/v1/events?{words}")).await.ok()["next"],
        page["next"]
    );
    let next = page["next"].as_str().unwrap();
    let rest = get(addr, &format!("/v1/events?{words}&cursor={next}")).await;
    let rest = rest.ok();
    assert_eq!((ids(&rest), &rest["next"]), (vec![second], &Value::Null));
    let phrase = get(addr, "/v1/events/count?search=%22fast%20relays%22").await;
    assert_eq!(phrase.ok()["count"], 1);
    let shown = of_page().await;
    assert_eq!(shown.status, 200, "{}", shown.text());
    assert!(!shown.text().contains(building), "{}", shown.text());
    let list = said(within(&tags(shown.text()), "list"));
    assert!(list.contains("2 events match"), "{list}");
}

// Property: while the text index is built, the box leads the words to the list, the list is whole down to the time that it
// names, also where it has more pages and its number is counted beside it, and with no match it says no more than that
// nothing of the months read so far matches. Source of truth: docs/spec/web.md#home, #events, and the texts written here.
#[tokio::test]
async fn the_pages_of_a_search_while_its_index_is_built() {
    let db = TempDb::new().await;
    let index = TextIndex::of(db.store()).await.unwrap();
    index.on(&KindRuns::all()).await.unwrap();
    // 3 events of now, which fill the page, and 20,000 of 40 days before: to count them costs more than the page.
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let (now, day) = (now.as_secs(), 86_400);
    let (month_before, from) = (now - 40 * day, now - 100 * day);
    let events = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
         SETTINGS exclude_materialize_skip_indexes_on_insert = '' \
         SELECT 1, unhex('{AUTHOR}'), if(number < 3, {now}, {month_before}) - number, SHA256(toString(number)), \
                toFixedString('', 64), [], 'fast relays', 11, 'full', 20785 FROM numbers(20003)"
    );
    db.clickhouse().query(&events).execute().await.unwrap();
    let fields = json!({ "text_index": {
        "state": "building", "progress": 60, "from": from, "kinds": [[0, 65_535]], "stop": null
    }});
    let row = format!(
        "INSERT INTO role_status (role, at, state, since, fields) \
         VALUES ('maintain', now(), 'running', now(), '{fields}')"
    );
    db.postgres().batch_execute(&row).await.unwrap();
    let addr = open(&db).await;

    let boxed = get(addr, "/go?q=fast%20relays").await;
    let list = "/events?search=fast%20relays";
    assert_eq!((boxed.status, boxed.header("location")), (303, Some(list)));
    for words in ["fast%20relays", "%22fast%20relays%22"] {
        let page = get(addr, &format!("/events?search={words}&limit=1")).await;
        let text = said(&tags(page.text()));
        assert_eq!(page.status, 200, "{words}: {text}");
        assert!(text.contains("The text index is being built"), "{text}");
        assert!(text.contains("Next page"), "{text}");
    }
    let none = get(addr, "/events?search=nobody").await;
    let text = said(&tags(none.text()));
    assert_eq!(none.status, 200, "{text}");
    assert!(text.contains("The text index is being built"), "{text}");
    assert!(
        !text.contains("No stored event matches this filter"),
        "{text}"
    );
}
