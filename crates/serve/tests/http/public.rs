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

use crate::common::{
    Answer, HOUR, READ, access, asked, get, installation, query, send, start, visitor,
};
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
    let mut targets: Vec<String> = [
        "/sitemap.xml",
        "/v1",
        "/v1/meta",
        "/v1/relays",
        "/v1/relays?order=name",
        "/v1/events",
        "/v1/events?order=arrival",
        "/v1/events?with=relays",
        "/v1/events?by=kind",
        "/v1/kinds",
    ]
    .map(str::to_owned)
    .to_vec();
    targets.push("/v1/relay/wss/r1.example".to_owned());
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

/// The events of a list to its end, and the first answer without them and without what is of the request. `ask` gets what the
/// address gains after the first page. A page that takes longer than a second ends with the events that it has, so how many
/// stand on a page says nothing but that they are at most `limit`.
async fn walk(limit: usize, ask: impl AsyncFn(&str) -> Answer) -> (Vec<Value>, Value) {
    let (mut events, mut first, mut after) = (Vec::new(), None, String::new());
    loop {
        let mut doc = ask(&after).await.ok();
        let mut take = |field: &str| doc.as_object_mut().unwrap().remove(field).unwrap();
        let list = take("events");
        take("as_of");
        take("asked");
        first.get_or_insert(doc);
        let rows = list["rows"].as_array().unwrap();
        assert!(rows.len() <= limit, "{list}");
        events.extend(rows.iter().cloned());
        let Some(next) = list["next"].as_str() else {
            return (events, first.unwrap());
        };
        let next = format!("&after={next}");
        assert_ne!(next, after, "the walk stands");
        after = next;
    }
}

fn ids_of(events: &[Value]) -> Vec<Value> {
    events
        .iter()
        .map(|row| row["event"]["id"].clone())
        .collect()
}

/// What maintain says of the text index.
pub(crate) async fn index_says(db: &TempDb, state: &str, progress: u8, from: Option<u64>) {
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
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, insert_day) \
         SETTINGS exclude_materialize_skip_indexes_on_insert = '' \
         SELECT 1, unhex('{AUTHOR}'), at, id, toFixedString('', 64), [], content, length(content), {D} \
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
    let (first, second) = (json!("03".repeat(32)), json!("01".repeat(32)));

    for (progress, from) in [(41, None), (60, Some(1_795_000_002))] {
        let meta = says("building", progress, from).await;
        assert_eq!(meta["search_progress"], progress);
        assert_eq!(meta["search_from"], json!(from));
        let refused = search().await;
        let doc = refused.json();
        assert_eq!(
            (refused.status, &doc["type"], &doc["progress"]),
            (503, &json!("/guide#search-building"), &json!(progress))
        );
        assert_eq!(refused.header("retry-after"), Some("60"));
    }
    let built = "/v1/events?search=fast%20relays&since=1795000002";
    let built = walk(50, async |after| {
        get(addr, &format!("{built}{after}")).await
    })
    .await;
    assert_eq!(ids_of(&built.0), std::slice::from_ref(&first));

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
    let words = "/v1/events?search=fast%20relays&limit=1";
    let found = walk(1, async |after| get(addr, &format!("{words}{after}")).await).await;
    let posted = walk(1, async |after| {
        send(
            addr,
            "POST",
            &format!("/v1/events{}", after.replacen('&', "?", 1)),
            &[],
            body,
        )
        .await
    });
    assert_eq!(posted.await, found);
    assert_eq!(ids_of(&found.0), [first, second]);
    let phrase = get(addr, "/v1/events?search=%22fast%20relays%22&by=kind").await;
    assert_eq!(phrase.ok()["counted"]["whole"], 1);
}

// Property: a filter in the address and the same filter as a body give one answer, to the last event: only `asked` says
// what stood in the address. The comma parts two kinds and two ids, and is a character of the value of a
// tag. A body that is no filter, and a part of a filter beside a body, is `400 invalid-filter`. Source of truth: the 40
// events that `recorded` writes, 39 with the tag `t` = `a,b`, and NIP-01 (the form of a filter, the order of the events).
#[tokio::test]
async fn a_filter_in_the_address_and_as_a_body() {
    let db = story("mara", "a text").await;
    let addr = open(&db).await;
    let post = async |target: &str, body: &str| send(addr, "POST", target, &[], body).await;
    let (first, last) = (id(1), id(39));
    for (address, filter, want) in [
        (
            "tag=t=a,b".to_owned(),
            json!({ "#t": ["a,b"] }),
            (1..=39).collect(),
        ),
        (
            "tag=d=a,b&kind=30023,1".to_owned(),
            json!({ "#d": ["a,b"], "kinds": [30_023, 1] }),
            vec![40],
        ),
        (
            format!("id={first},{last}"),
            json!({ "ids": [first, last] }),
            vec![1, 39],
        ),
        (
            format!("author={AUTHOR}&kind=1&since=1795824003&until=1795824020"),
            json!({ "authors": [AUTHOR], "kinds": [1], "since": 1_795_824_003, "until": 1_795_824_020 }),
            (3..=20).collect::<Vec<u32>>(),
        ),
    ] {
        let want: Vec<String> = want.into_iter().rev().map(id).collect();
        let mut limited = filter.clone();
        limited["limit"] = json!(15);
        let (limited, filter) = (limited.to_string(), filter.to_string());
        let in_address = walk(15, async |after| {
            get(addr, &format!("/v1/events?{address}&limit=15{after}")).await
        });
        let as_body = walk(15, async |after| {
            post(
                &format!("/v1/events{}", after.replacen('&', "?", 1)),
                &limited,
            )
            .await
        });
        // the limit is a part of the filter, and a parameter too
        let beside = walk(15, async |after| {
            post(&format!("/v1/events?limit=15{after}"), &filter).await
        });
        let in_address = in_address.await;
        assert_eq!(ids_of(&in_address.0), want, "{filter}");
        assert_eq!(as_body.await, in_address, "{filter}");
        assert_eq!(beside.await, in_address, "{filter}");
    }
    for answer in [
        get(addr, "/v1/events?tag=t=a&tag=t=b").await,
        post("/v1/events", r##"{"#t": ["a", "b"]}"##).await,
    ] {
        assert_eq!(answer.ok()["events"]["rows"], json!([]));
    }

    for (target, body) in [
        ("/v1/events", ""),
        ("/v1/events", "[]"),
        ("/v1/events", r#"{"kinds": [1]} {}"#),
        ("/v1/events", r#"{"kinds": []}"#),
        ("/v1/events", r#"{"kind": [1]}"#),
        ("/v1/events?kind=1", "{}"),
        ("/v1/events?after=x", "{}"),
        ("/v1/events?limit=1&limit=2", "{}"),
    ] {
        let refused = post(target, body).await;
        assert_eq!(refused.status, 400, "{target} {body}: {}", refused.text());
        assert_eq!(refused.json()["type"], "/guide#invalid-filter");
    }
}
