//! The pages and the API as a reader without a token gets them: every statement goes as `reader_public`, whose profile
//! holds the limits and refuses each setting (docs/spec/api.md#access).

use std::net::SocketAddr;
use std::sync::Arc;

use bigbrotr_core::KindRuns;
use bigbrotr_serve::http::{self, App};
use bigbrotr_serve::web;
use bigbrotr_store::ops::text_index::TextIndex;
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use crate::common::{HOUR, READ, access, asked, get, installation, query, send, start, visitor};
use crate::recorded::{AUTHOR, D};
use crate::story::{LIST, NOTE, id, story};

/// A serve in `public` mode over `db`: a request without a token reads as `reader_public`.
pub(crate) async fn open(db: &TempDb) -> SocketAddr {
    let operator = query(db, &db.reader().await).await;
    let anonymous = query(db, &visitor(db).await).await;
    let about = installation(&db.postgres_url()).await;
    let app = Arc::new(App::public(access(), operator, anonymous, about).limited(HOUR));
    start(app, http::api(), web::pages()).await
}

// Property: a reader without a token gets every page and every resource that a token of the scope `read` gets. Source of
// truth: docs/spec/api.md#access (what `public` mode opens) and the rows of `story`.
#[tokio::test]
async fn every_read_without_a_token() {
    let db = story("mara", "a text").await;
    let addr = open(&db).await;

    let (note, list) = (id(NOTE), id(LIST));
    let relay = "/v1/relays/wss/r1.example";
    let mut targets: Vec<String> = [
        "/sitemap.xml",
        "/v1",
        "/v1/meta",
        "/v1/relays",
        "/v1/relays?order=name",
        "/v1/relays/count?by=network",
        "/v1/coverage",
        "/v1/events",
        "/v1/events?sort=arrived_ms",
        "/v1/events?with=relays",
        "/v1/events/count",
        "/v1/events/count?by=kind",
        "/v1/kinds",
    ]
    .map(str::to_owned)
    .to_vec();
    targets.extend(["", "/-/checks", "/-/readings", "/-/nip11"].map(|of| format!("{relay}{of}")));
    for event in [&note, &list] {
        targets.push(format!("/v1/events/{event}"));
        for of in ["", "/relays"] {
            targets.push(format!("/event/{event}{of}"));
            targets.push(format!("/v1/event/{event}{of}"));
        }
    }
    targets.push(format!("/v1/events/{note}/relays"));
    targets.push(format!("/v1/events?ids={note}"));
    targets.push(format!("/v1/events?authors={AUTHOR}&kinds=1"));
    targets.push(format!("/v1/resolve?q={note}"));
    targets.push(format!("/v1/authors/{AUTHOR}"));
    // each other place, also one without real data
    for (path, _) in web::pages().marks() {
        if !["/event/", "/static/", "/logout"]
            .iter()
            .any(|of| path.starts_with(of))
        {
            let named = path
                .replace("{relay}", "wss/r1.example")
                .replace("{*url}", "wss/r1.example")
                .replace("/statistic/{name}", "/statistic/events")
                .replace("{key}", AUTHOR);
            let parts = named.split('/');
            let parts = parts.map(|part| if part.starts_with('{') { "1" } else { part });
            targets.push(parts.collect::<Vec<_>>().join("/"));
        }
    }
    let mut wrong = Vec::new();
    for target in &targets {
        let read = asked(addr, target, READ).await;
        let nobody = get(addr, target).await;
        if (read.status, nobody.status) != (200, 200) {
            wrong.push((target, read.status, nobody.status, nobody.text().to_owned()));
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// What maintain says of the text index.
async fn index_says(db: &TempDb, state: &str, progress: u8, from: Option<u64>) {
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
}

/// A database with a text index and the events that `select` gives as `(created_at, id, content)`.
async fn indexed(select: &str) -> TempDb {
    let db = TempDb::new().await;
    let index = TextIndex::of(db.store()).await.unwrap();
    index.on(&KindRuns::all()).await.unwrap();
    let events = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
         SETTINGS exclude_materialize_skip_indexes_on_insert = '' \
         SELECT 1, unhex('{AUTHOR}'), at, id, toFixedString('', 64), [], content, length(content), 'full', {D} \
         FROM ({select})"
    );
    db.clickhouse().query(&events).execute().await.unwrap();
    db
}

// Property: a search, asked as a JSON body and as parameters, gives a reader without a token the events that hold its
// words, the newest first, with how many match at most; its count says the same. Before the first month of the
// text index is built it gives none, and then the events of the months that are built, with the time from which on it
// read; `/v1/meta` has the state, that time and the kinds of the index. Source of truth:
// docs/spec/api.md#search, applied by hand to the four texts written here.
#[tokio::test]
async fn a_search_without_a_token() {
    let texts = "['Nostr relays are fast', 'relays', 'fast relays, slow relays', 'fast']";
    let db = indexed(&format!(
        "SELECT 1795000000 + n AS at, unhex(repeat(leftPad(toString(n), 2, '0'), 32)) AS id, content \
         FROM (SELECT {texts} AS t) ARRAY JOIN t AS content, arrayEnumerate(t) AS n"
    ))
    .await;
    let addr = open(&db).await;
    let says = async |state: &str, progress: u8, from: Option<u64>| {
        index_says(&db, state, progress, from).await;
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
}
