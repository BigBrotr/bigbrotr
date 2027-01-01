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
        "/v1/events?order=arrival",
        "/v1/events?with=relays",
        "/v1/events?by=kind",
        "/v1/kinds",
    ]
    .map(str::to_owned)
    .to_vec();
    targets.extend(["", "/-/checks", "/-/readings", "/-/nip11"].map(|of| format!("{relay}{of}")));
    for event in [&note, &list] {
        for of in ["", "/relays"] {
            targets.push(format!("/event/{event}{of}"));
            targets.push(format!("/v1/event/{event}{of}"));
        }
    }
    targets.push(format!("/v1/events?id={note}"));
    targets.push(format!("/v1/events?author={AUTHOR}&kind=1"));
    targets.push("/v1/events?relay=r1.example".to_owned());
    targets.push("/v1/events?tag=t=ferry&kind=1".to_owned());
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

// Property: a search, asked as a filter of NIP-01 and as parameters, gives a reader without a token the events that hold
// its words, the newest first, page by page, and their count. While the text index is built a question for months that it
// lacks gets how far it is, and one for the months that it has gets its events; `/v1/meta` has the state, that time and the
// kinds of the index. Source of truth: the four texts written here.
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
    let body = r#"{"search": "fast relays", "limit": 1}"#;
    let search = async || send(addr, "POST", "/v1/events", &[], body).await;
    let ids = |answer: &Value| -> Vec<Value> {
        let rows = answer["events"]["rows"].as_array().unwrap().iter();
        rows.map(|row| row["event"]["id"].clone()).collect()
    };
    let (first, second) = (json!("03".repeat(32)), json!("01".repeat(32)));

    for (progress, from) in [(41, None), (60, Some(1_795_000_002))] {
        let meta = says("building", progress, from).await;
        assert_eq!(meta["search_progress"], progress);
        assert_eq!(meta["search_from"], json!(from));
        let refused = search().await;
        let doc = refused.json();
        assert_eq!(
            (refused.status, &doc["type"], &doc["progress"]),
            (
                503,
                &json!("/docs/problems#search-building"),
                &json!(progress)
            )
        );
        assert_eq!(refused.header("retry-after"), Some("60"));
    }
    let built = "/v1/events?search=fast%20relays&since=1795000002";
    assert_eq!(
        ids(&get(addr, built).await.ok()),
        std::slice::from_ref(&first)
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
    let page = search().await.ok();
    assert_eq!(ids(&page), std::slice::from_ref(&first));
    let words = "/v1/events?search=fast%20relays&limit=1";
    let same = get(addr, words).await.ok();
    assert_eq!(same["events"], page["events"]);
    let next = page["events"]["next"].as_str().unwrap();
    let rest = get(addr, &format!("{words}&after={next}")).await.ok();
    assert_eq!(ids(&rest), [second]);
    assert_eq!(rest["events"]["next"], Value::Null);
    let phrase = get(addr, "/v1/events?search=%22fast%20relays%22&by=kind").await;
    assert_eq!(phrase.ok()["counted"]["whole"], 1);
}
