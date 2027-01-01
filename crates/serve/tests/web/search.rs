//! The event list as the page of a search (docs/spec/web.md#search): its rows, its states and its budget, and the box that
//! leads words there, over a socket.

use std::sync::Arc;

use bigbrotr_core::KindRuns;
use bigbrotr_core::doc::thousands;
use bigbrotr_core::url::escape;
use bigbrotr_query::Budget;
use bigbrotr_serve::http::{self, App};
use bigbrotr_serve::web;
use bigbrotr_store::ops::text_index::TextIndex;
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use crate::common::{
    ANSWER, HOUR, OPS, access, app, asked, get, installation, log, query, send, start,
};
use crate::links::out_of_place;
use crate::markup::{Tag, said, tags, within};
use crate::recorded::{AUTHOR, D, located};

const FORM: &str = "content-type: application/x-www-form-urlencoded";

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

/// A database with a text index and the events that `select` gives as `(created_at, id, content)`, of the insert day of
/// `located`.
pub(crate) async fn indexed(select: &str) -> TempDb {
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

/// Five texts, one second apart, the newest last.
async fn five() -> TempDb {
    let texts =
        "['zebra crossing', 'zebra', 'crossing of a zebra', 'a crossing', 'ZEBRA crossing here']";
    let db = indexed(&format!(
        "SELECT 1795000000 + n AS at, unhex(repeat(leftPad(toString(n), 2, '0'), 32)) AS id, content \
         FROM (SELECT {texts} AS t) ARRAY JOIN t AS content, arrayEnumerate(t) AS n"
    ))
    .await;
    located(&db).await;
    db
}

/// The ids of the rows of the list on a page, in their order.
fn rows(page: &str) -> Vec<String> {
    let page = tags(page);
    let links = within(&page, "list")
        .iter()
        .filter_map(|tag| tag.get("href"));
    let ids = links.filter_map(|href| href.strip_prefix("/events/"));
    ids.map(str::to_owned).collect()
}

fn has_list(page: &[Tag]) -> bool {
    page.iter().any(|tag| tag.get("id") == Some("list"))
}

fn ids(doc: &Value) -> Vec<String> {
    let items = doc["items"].as_array().unwrap().iter();
    items
        .map(|item| item["event"]["id"].as_str().unwrap().to_owned())
        .collect()
}

// Property (`web::search_page`): the list of a search has the items of `/v1/events?search=` in their order, for
// words and for a phrase, with their number over it, or the most that match where the list goes on; a query with no
// word shows the text of the refusal and keeps the form; with no words there is no search. While no month of the
// index is built, and with the search off, the page says so, with the share that is built or the forms that the box
// takes, and never that nothing matches. Source of truth: the texts written here, `/v1/events` over the same socket,
// and docs/spec/web.md#search.
#[tokio::test]
async fn search_page() {
    let db = five().await;
    let addr = start(app(&db).await, http::api(), web::pages()).await;
    let nothing = "No stored event matches";

    index_says(&db, "ready", 100, None).await;
    let of = |n: &str| n.repeat(32);
    for (words, found) in [
        ("crossing%20zebra", vec![of("05"), of("03"), of("01")]),
        ("%22zebra%20crossing%22", vec![of("05"), of("01")]),
    ] {
        let doc = get(addr, &format!("/v1/events?search={words}")).await.ok();
        let page = get(addr, &format!("/events?search={words}")).await;
        assert_eq!(
            (ids(&doc), rows(page.text())),
            (found.clone(), found),
            "{doc}"
        );
        // one page holds them all, so their number is exact; that of a list that goes on is the one of the index
        let text = said(&tags(page.text()));
        let all = format!(
            "{} events match",
            thousands(doc["matching_at_most"].as_u64().unwrap())
        );
        assert!(text.contains(&all) && !text.contains("At most"), "{text}");
        let first = get(addr, &format!("/events?search={words}&limit=1")).await;
        let text = said(&tags(first.text()));
        assert!(text.contains(&format!("At most {all}")), "{text}");
    }
    let no_word = get(addr, "/events?search=%21%21").await;
    let text = said(&tags(no_word.text()));
    assert_eq!(no_word.status, 422, "{text}");
    assert!(text.contains("The search has no word"), "{text}");
    assert!(text.contains("the query gives no token"), "{text}");
    let page = tags(no_word.text());
    let field = page.iter().find(|tag| tag.get("id") == Some("f-search"));
    assert_eq!(field.unwrap().get("value"), Some("!!"));
    let all = get(addr, "/events").await;
    assert_eq!(rows(all.text()).len(), 5, "{}", all.text());
    assert!(!all.text().contains("At most"), "{}", all.text());

    let search = "/events?search=zebra";
    index_says(&db, "building", 41, None).await;
    let building = get(addr, search).await;
    let page = tags(building.text());
    // the crawl reads no page of a refusal
    assert!(out_of_place(&page).is_none(), "{:?}", out_of_place(&page));
    let text = said(&page);
    assert_eq!((building.status, has_list(&page)), (503, false), "{text}");
    assert!(text.contains("text index building (41 %)"), "{text}");
    assert!(!text.contains(nothing), "{text}");
    let boxed = get(addr, "/go?q=zebra").await;
    let text = said(&tags(boxed.text()));
    assert!(boxed.status == 200 && text.contains("(41 %)"), "{text}");

    index_says(&db, "disabled", 0, None).await;
    let off = get(addr, search).await;
    let page = tags(off.text());
    // the crawl reads no page of a refusal
    assert!(out_of_place(&page).is_none(), "{:?}", out_of_place(&page));
    let text = said(&page);
    assert_eq!((off.status, has_list(&page)), (422, false), "{text}");
    assert!(text.contains("search off on this installation"), "{text}");
    assert!(!text.contains(nothing), "{text}");
    let forms = said(within(&page, "forms"));
    assert!(
        forms.contains("npub1…") && forms.contains("kind:pubkey:d"),
        "{forms}"
    );
    assert!(page.iter().any(|tag| tag.get("href") == Some("/events")));
}

// Property (`web::search_over_budget`): where the budget of a request ends before the page of a search is full, the page
// says to which time it read and leads on, and never that the list ends or that nothing matches; the pages together have
// each match once. Source of truth: `read_to` and `next` of `/v1/events` over the same socket, and the 16 texts with the
// word among 256,000 of eight months written here.
#[tokio::test]
async fn search_over_budget() {
    let db = indexed(
        "SELECT 1795000000 - 60 * intDiv(number * 7919 % 20995200, 60) AS at, SHA256(toString(number)) AS id, \
         if(number % 16000 = 5, 'a rare text', 'a text') AS content FROM numbers(256000)",
    )
    .await;
    located(&db).await;
    index_says(&db, "ready", 100, None).await;
    let reader = db.reader().await;
    let operator = Box::pin(query(&db, &reader)).await;
    let about = Box::pin(installation(&db.postgres_url())).await;
    let small = Budget {
        max_rows_to_read: 4_000,
        ..ANSWER
    };
    let limits = http::Limits {
        operator_budget: small,
        ..HOUR
    };
    let app = App::private(access(), operator, about).limited(limits);
    let addr = start(Arc::new(app), http::api(), web::pages()).await;

    let (mut found, mut short) = (Vec::new(), 0);
    let mut next = Some("search=rare&until=1795000000".to_owned());
    while let Some(at) = next {
        let doc = asked(addr, &format!("/v1/events?{at}"), OPS).await.ok();
        let page = asked(addr, &format!("/events?{at}"), OPS).await;
        let text = said(&tags(page.text()));
        assert_eq!((page.status, rows(page.text())), (200, ids(&doc)), "{text}");
        found.extend(ids(&doc));
        let is_short = doc["read_to"].is_u64();
        assert_eq!(text.contains("This page ends here"), is_short, "{text}");
        assert_eq!(text.contains("the end of the list"), !is_short, "{text}");
        assert!(!text.contains("No stored event matches"), "{text}");
        short += usize::from(is_short);
        next = doc["next"].as_str().map(|next| {
            let words = "search=rare&until=1795000000";
            format!("{words}&cursor={next}")
        });
        assert!(found.len() <= 16, "{found:?}");
    }
    let all = found.len();
    found.sort_unstable();
    found.dedup();
    assert_eq!((found.len(), all), (16, 16));
    assert!(short > 0);
}

// Property (`web::box_routes_free_text`): words in the box lead to the list of their search, as they were written; a secret
// key leads nowhere; and the line of each request in the log has the template of its route and nothing that was typed.
// Source of truth: docs/spec/web.md#home and docs/spec/code.md#logs.
#[tokio::test]
async fn box_routes_free_text() {
    let log = log();
    let db = five().await;
    index_says(&db, "ready", 100, None).await;
    let addr = start(app(&db).await, http::api(), web::pages()).await;
    for (typed, to) in [
        ("q=zebra+crossing", "/events?search=zebra%20crossing"),
        (
            "q=%22zebra+crossing%22",
            "/events?search=%22zebra%20crossing%22",
        ),
    ] {
        let boxed = send(addr, "POST", "/go", &[FORM], typed).await;
        assert_eq!((boxed.status, boxed.header("location")), (303, Some(to)));
        assert_eq!(get(addr, to).await.status, 200);
    }
    let secret = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
    let refused = send(addr, "POST", "/go", &[FORM], &format!("q={secret}")).await;
    assert_eq!((refused.status, refused.header("location")), (400, None));

    let lines = String::from_utf8(log.lock().unwrap().clone()).unwrap();
    let of = |route: &str| {
        let route = format!("\"{route}\"");
        lines.lines().filter(|line| line.contains(&route)).count()
    };
    assert!(of("/go") >= 3 && of("/events") >= 2, "{lines}");
    for typed in ["zebra", "crossing", "nsec1"] {
        let line = lines.lines().find(|line| line.contains(typed));
        assert_eq!(line, None, "{typed}");
    }
}

// Property (`web::hostile_content_is_inert`, of a search): markup in the words of a search and in the texts that it finds is
// text of the page: the page has the same tags as that of a harmless word that finds the same event. Source of truth: the
// text written here, and docs/spec/security.md#output.
#[tokio::test]
async fn hostile_words_and_texts_are_text() {
    let hostile = r#"zebra"><script>alert(1)</script><img src=x onerror=alert(2)>"#;
    let db = indexed(&format!(
        "SELECT 1795000001 AS at, unhex(repeat('01', 32)) AS id, '{hostile}' AS content"
    ))
    .await;
    index_says(&db, "ready", 100, None).await;
    let addr = start(app(&db).await, http::api(), web::pages()).await;
    let page = async |words: &str| {
        let page = get(addr, &format!("/events?search={}", escape(words))).await;
        assert_eq!(
            (page.status, rows(page.text()).len()),
            (200, 1),
            "{}",
            page.text()
        );
        tags(page.text())
    };
    let (found, harmless) = (page(hostile).await, page("zebra").await);
    let names = |page: &[Tag]| page.iter().map(|tag| tag.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&found), names(&harmless));
    let text = said(within(&found, "list"));
    assert!(text.contains(hostile), "{text}");
    let field = found.iter().find(|tag| tag.get("id") == Some("f-search"));
    assert_eq!(field.unwrap().get("value"), Some(hostile));
}

// Property: a search says that it reads the kinds of its index alone: a word that stands only in an event of another kind is
// not found, and the page never says that no stored event has it. Source of truth: the reaction and the note written here,
// and docs/spec/config.md#search-kinds.
#[tokio::test]
async fn a_search_names_what_it_reads() {
    let db = TempDb::new().await;
    let index = TextIndex::of(db.store()).await.unwrap();
    index.on(&KindRuns::readable()).await.unwrap();
    let events = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
         SETTINGS exclude_materialize_skip_indexes_on_insert = '' \
         SELECT k, unhex('{AUTHOR}'), 1795000000 + k, unhex(repeat(leftPad(toString(k), 2, '0'), 32)), \
                toFixedString('', 64), [], if(k = 7, 'giraffe', 'zebra'), 7, 'full', {D} FROM (SELECT arrayJoin([1, 7]) AS k)"
    );
    db.clickhouse().query(&events).execute().await.unwrap();
    index_says(&db, "ready", 100, None).await;
    let addr = start(app(&db).await, http::api(), web::pages()).await;
    for (word, found) in [("zebra", 1), ("giraffe", 0)] {
        let page = get(addr, &format!("/events?search={word}&kinds=1,7")).await;
        let page = tags(page.text());
        let text = said(within(&page, "list"));
        assert!(
            text.contains("the kinds that this installation chose"),
            "{text}"
        );
        assert!(!text.contains("No stored event matches"), "{text}");
        assert_eq!(
            text.contains("No event that the search reads"),
            found == 0,
            "{text}"
        );
        assert!(
            page.iter()
                .any(|tag| tag.get("href") == Some("/about#state"))
        );
    }
}
