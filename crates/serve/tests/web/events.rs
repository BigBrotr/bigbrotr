//! The list of the events of a filter (docs/spec/web.md#events), over a socket.

use std::net::SocketAddr;
use std::time::SystemTime;

use bigbrotr_core::unix_ms;
use bigbrotr_query::Budget;
use bigbrotr_serve::http::{Limits, Trust};
use bigbrotr_serve::{http, web};
use bigbrotr_store::testkit::TempDb;

use crate::common::{HOUR, OPS, app, asked, get, limited, start};
use crate::markup::{Tag, said, tags, within};
use crate::recorded::{AUTHOR, D, located};
use crate::story::{ASKED, NOTE, id, story};

async fn page(addr: SocketAddr, target: &str) -> Vec<Tag> {
    let page = asked(addr, target, OPS).await;
    assert_eq!(page.status, 200, "{target}: {}", page.text());
    tags(page.text())
}

/// The ids of the rows, in their order.
fn rows(page: &[Tag]) -> Vec<String> {
    let links = within(page, "list").iter().filter_map(|t| t.get("href"));
    links
        .filter_map(|href| href.strip_prefix("/events/"))
        .map(str::to_owned)
        .collect()
}

fn ids(doc: &serde_json::Value) -> Vec<String> {
    let items = doc["items"].as_array().unwrap().iter();
    items
        .map(|item| item["event"]["id"].as_str().unwrap().to_owned())
        .collect()
}

fn link<'a>(page: &'a [Tag], text: &str) -> Option<&'a str> {
    page.iter().find(|t| t.text == text)?.get("href")
}

// Property (`web::events_filter_url`): the query string of the page is the one of `/v1/events`: the same ids in the same
// order, the same query in the link to the document, with the end of the page when it has none, and the number of the count; the
// pages of a walk are those of the document. Source of truth: the answers of `/v1/events` and `/v1/events/count`.
#[tokio::test]
async fn events_filter_url() {
    let db = story("mara", "a text").await;
    let pages = web::with_api(web::pages());
    let addr = start(app(&db).await, http::api(), pages).await;
    let (note, gone) = (id(NOTE), "ab".repeat(32));
    for query in [
        "kinds=1&limit=50".to_owned(),
        format!("authors={AUTHOR}&kinds=1,7&limit=10"),
        "%23t=nostr".to_owned(),
        "since=2026-11-28&until=2026-11-28&limit=500".to_owned(),
        format!("ids={note},{gone}"),
        "relay=wss:%2F%2Fr1.example".to_owned(),
        "kinds=30023&until=5".to_owned(),
    ] {
        let doc = asked(addr, &format!("/v1/events?{query}"), OPS).await.ok();
        let page = page(addr, &format!("/events?{query}")).await;
        assert_eq!(rows(&page), ids(&doc), "{query}");
        // the document has the rows of the page, which are 25 where the address names no number
        let limit = if query.contains("limit=") {
            ""
        } else {
            "&limit=25"
        };
        let path = format!("/v1/events?{query}{limit}");
        let has_document = page.iter().any(|t| t.get("href") == Some(path.as_str()));
        assert!(has_document, "{path}");
        let (of, _) = query.split_once("&limit=").unwrap_or((&query, ""));
        let count = asked(addr, &format!("/v1/events/count?{of}"), OPS).await;
        let words = said(within(&page, "list"));
        let says = match count.ok()["count"].as_u64().unwrap() {
            0 => "No stored event matches this filter.".to_owned(),
            1 => "1 event matches".to_owned(),
            n => format!("{n} events match"),
        };
        assert!(words.contains(&says), "{query}: {says}: {words}");
        let has = |head: &str| page.iter().any(|t| t.name == "th" && t.text == head);
        let is_empty = ids(&doc).is_empty();
        assert_eq!(
            has("Kind"),
            !is_empty && !query.contains("kinds=1&"),
            "{query}"
        );
        assert_eq!(
            has("Author"),
            !is_empty && !query.contains("authors="),
            "{query}"
        );
        assert_eq!(
            words.contains("Not stored here: abab"),
            query.starts_with("ids=")
        );
    }

    for order in ["created_at", "arrived_ms"] {
        let query = format!("kinds=1&limit=2&until={ASKED}&sort={order}");
        let (mut json, mut html) = (format!("/v1/events?{query}"), format!("/events?{query}"));
        for step in 0..3 {
            let doc = asked(addr, &json, OPS).await.ok();
            let page = page(addr, &html).await;
            assert_eq!(rows(&page), ids(&doc), "{order} {step}");
            let first = link(&page, "First page").map(str::to_owned);
            let wanted = (step > 0).then(|| format!("/events?{query}"));
            assert_eq!(first, wanted, "{order} {step}");
            let Some(next) = doc["next"].as_str() else {
                assert_eq!(link(&page, "Next page"), None);
                break;
            };
            json = format!("/v1/events?{query}&cursor={next}");
            html = format!("/events?{query}&cursor={next}");
            let to = link(&page, "Next page").or(link(&page, "Check for new events"));
            assert_eq!(to, Some(html.as_str()), "{order} {step}");
        }
    }

    // a link with the fields of the form leads to the address of its filter
    let sent = "/events?ids=&authors=&kinds=1%2C+7&%23t=&sort=created_at";
    let moved = get(addr, sent).await;
    assert_eq!(
        (moved.status, moved.header("location")),
        (303, Some("/events?kinds=1,7"))
    );
}

// Property (`web::events_filter_url`): a filter over the budget of its reader gets the status of `/v1/events` on a page
// with the filter, the words of the document, and the changes that it names as links. Source of truth: the `fix` of the
// document.
#[tokio::test]
async fn a_filter_over_the_budget() {
    let db = story("mara", "a text").await;
    let small = Limits {
        operator_budget: Budget {
            max_rows_to_read: 1,
            ..HOUR.operator_budget
        },
        ..HOUR
    };
    let app = limited(&db, small, Trust::default()).await;
    let addr = start(app, http::api(), web::pages()).await;
    // with no end the page would hold the empty time after the newest event, and be short
    let query = format!("kinds=1&until={ASKED}");
    let doc = asked(addr, &format!("/v1/events?{query}"), OPS).await;
    assert_eq!(doc.status, 422, "{}", doc.text());
    let page = asked(addr, &format!("/events?{query}"), OPS).await;
    assert_eq!(page.status, 422, "{}", page.text());
    let page = tags(page.text());
    let words = said(&page);
    let fixes = doc.json()["fix"].as_array().unwrap().clone();
    assert!(!fixes.is_empty());
    for fix in fixes {
        assert!(words.contains(fix.as_str().unwrap()), "{fix}: {words}");
    }
    assert_eq!(link(&page, "add authors"), Some("#f-authors"));
    assert!(
        page.iter()
            .any(|t| t.get("id") == Some("f-kinds") && t.get("value") == Some("1"))
    );

    // with no end the budget is over in the empty time after the newest event: no refusal, and no end of the list either
    let doc = asked(addr, "/v1/events?kinds=1", OPS).await.ok();
    assert_eq!(
        (ids(&doc).len(), doc["next"].is_string()),
        (0, true),
        "{doc}"
    );
    let fix: Vec<&str> = doc["fix"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    let page = asked(addr, "/events?kinds=1", OPS).await;
    let words = said(&tags(page.text()));
    let says = format!(
        "the list is not complete: one request reads only so much. The next page goes on from there; to get to \
                        an event in fewer pages: {}.",
        fix.join(", ")
    );
    assert!(words.contains(&says), "{says}: {words}");
}

// Property (`web::events_total`): the number over a list that goes on is the one of the count, at any size, where the
// statistics have the days of its kinds, without the events that are dated later, which their own line has; with no day
// counted it is "more than 10,000", and where the count does not fit "more than" the rows of the page: never those rows
// as all of them. Source of truth: the 12,000 events of the past and the 3 of the year 2100 written here, and
// `/v1/events/count`.
#[tokio::test]
async fn events_total() {
    let db = TempDb::with_views().await;
    // the newest is of now: the walk begins there, and its way over an empty time would take a part of the small budget
    // that depends on the hour of the test
    let now = unix_ms(SystemTime::now()) / 1_000;
    let past = format!("{now} - 10 * number");
    for (salt, n, at) in [
        ("a", 12_000, past.as_str()),
        ("b", 3, "4102444800 + number"),
    ] {
        let events = format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT 7, unhex('{AUTHOR}'), {at}, SHA256(concat('{salt}', toString(number))), toFixedString('', 64), [], \
             '+', 1, 'full', {D} FROM numbers({n})"
        );
        db.clickhouse().query(&events).execute().await.unwrap();
    }
    located(&db).await;
    let small = Limits {
        operator_budget: Budget {
            max_rows_to_read: 9_000,
            ..HOUR.operator_budget
        },
        ..HOUR
    };
    let (app, few) = (app(&db).await, limited(&db, small, Trust::default()).await);
    let addr = start(app, http::api(), web::pages()).await;
    let few = start(few, http::api(), web::pages()).await;
    let target = "/events?kinds=7&limit=2";
    let words = async |addr| said(&page(addr, target).await);
    for (addr, says) in [
        (addr, "More than 10,000 events match"),
        (few, "More than 2 events match"),
    ] {
        let words = words(addr).await;
        assert!(words.contains(says), "{says}: {words}");
    }

    for sql in [
        "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
         SELECT toDate(toUInt16(intDiv(created_at, 86400))) AS day, kind, ins, count(), 0, 0 FROM events \
         GROUP BY day, kind, ins"
            .to_owned(),
        format!(
            "INSERT INTO derived_state (tbl, done_ins, epoch, canon, kept_months, state, updated) \
             SELECT 'kind_day', {D}, 1, max(version), [], 'ok', now64(3) FROM relay_canon"
        ),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    // collect has counted them, and none of the day after
    let seen = format!("INSERT INTO seen VALUES ('live', 12003, '{{1}}', now(), {D}, 12003, 0)");
    db.postgres().batch_execute(&seen).await.unwrap();
    for addr in [addr, few] {
        let words = words(addr).await;
        assert!(words.contains("12,000 events match"), "{words}");
        assert!(words.contains("3 events are dated later"), "{words}");
        assert!(!words.contains("More than"), "{words}");
        let count = asked(addr, "/v1/events/count?kinds=7", OPS).await.ok();
        assert_eq!(
            (&count["count"], &count["plan"]),
            (&12_003.into(), &"kind_day".into())
        );
    }
}

// Property (`web::events_total`): the page asks for the number of the statistics only after it has "More than 10,000", so that
// one which does not end in the time of the page takes no words from it; a filter with fewer events never asks for it. Source of
// truth: the statements of the pages in `system.query_log`, and the events written here.
#[tokio::test]
async fn the_statistics_come_after_ten_thousand() {
    let db = TempDb::with_views().await;
    for (kind, n) in [(7, 12_000), (8, 5)] {
        let events = format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT {kind}, unhex('{AUTHOR}'), 1795000000 + number, SHA256(concat('{kind} ', toString(number))), \
             toFixedString('', 64), [], '+', 1, 'full', {D} FROM numbers({n})"
        );
        db.clickhouse().query(&events).execute().await.unwrap();
    }
    located(&db).await;
    for sql in [
        "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
         SELECT toDate(toUInt16(intDiv(created_at, 86400))) AS day, kind, ins, count(), 0, 0 FROM events \
         GROUP BY day, kind, ins"
            .to_owned(),
        format!(
            "INSERT INTO derived_state (tbl, done_ins, epoch, canon, kept_months, state, updated) \
             SELECT 'kind_day', {D}, 1, max(version), [], 'ok', now64(3) FROM relay_canon"
        ),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let seen = format!("INSERT INTO seen VALUES ('live', 12005, '{{1}}', now(), {D}, 12005, 0)");
    db.postgres().batch_execute(&seen).await.unwrap();
    let addr = start(app(&db).await, http::api(), web::pages()).await;
    for (kind, says, tables) in [
        // the first one is of the events that are dated later
        (8, "5 events match", &["by_time"; 2][..]),
        (
            7,
            "12,000 events match",
            &["by_time", "by_time", "kind_day"],
        ),
    ] {
        let from: String = db
            .clickhouse()
            .query("SELECT toString(now64(6))")
            .fetch_one()
            .await
            .unwrap();
        let words = said(&page(addr, &format!("/events?kinds={kind}&limit=2")).await);
        assert!(words.contains(says), "{says}: {words}");
        let counts = format!(
            "SELECT if(query LIKE '%.kind_day %', 'kind_day', 'by_time') AS of FROM system.query_log \
             WHERE current_database = ? AND type = 'QueryFinish' AND query_start_time_microseconds >= '{from}' \
             AND (query LIKE 'SELECT %.kind_day %' OR query LIKE 'SELECT count() FROM (SELECT DISTINCT %{kind}%') \
             ORDER BY query_start_time_microseconds"
        );
        let counts: Vec<String> = db.query_log(&counts, tables.len()).await;
        assert_eq!(counts, tables, "{kind}");
    }
}

// Property: a number beside the rows that the engine refuses takes no page: the rows stand, with "More than" as many events, and
// with no word for a coverage that was not read. Source of truth: docs/spec/api.md#beside; the user of the page has no grant
// on the tables that these reads alone take.
#[tokio::test]
async fn a_refused_number_takes_no_page() {
    let db = story("mara", "a text").await;
    let addr = start(app(&db).await, http::api(), web::pages()).await;
    let words = async || said(&page(addr, "/events?kinds=1&limit=2").await);
    let whole = words().await;
    assert!(whole.contains("read for this time"), "{whole}");
    let reader = db.reader().await;
    let sql = format!("REVOKE SELECT ON {}.relay_canon FROM {reader}", db.name());
    db.clickhouse().query(&sql).execute().await.unwrap();
    let left = words().await;
    assert!(
        left.contains("how many relays gave it is not known"),
        "{left}"
    );
    assert!(left.contains("events match"), "{left}");
}
