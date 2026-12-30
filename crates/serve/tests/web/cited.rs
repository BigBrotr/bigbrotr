//! `/stats/cited` (docs/spec/web.md#stats): the list of a day is its document, each event with the way to its page, and the
//! text of a stranger is text. Over a socket.

use bigbrotr_core::doc::thousands;
use bigbrotr_query::Budget;
use bigbrotr_serve::http::{Limits, Trust};
use bigbrotr_serve::{http, web};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::testkit::ranking::{Ranked, Ranking};
use serde_json::Value;

use crate::common::{HOUR, OPS, asked, limited, seeded, start};
use crate::markup::within;
use crate::questions::{document, links, open, page, rows, words};
use crate::recorded::D;
use crate::story::{MESSAGE, NOTE, WRITTEN, id, story};
use crate::world::ch;

const HOSTILE: &str = "<script>alert(1)</script> \u{202e}gnol & \"quoted\"\nsecond line";

/// A day whose list has a note, a text that would do something, an encrypted message, and an event that is not here; and the day
/// before it with one event.
pub(crate) async fn cited(run: u32) -> TempDb {
    let db = story("mara", HOSTILE).await;
    let row = |day: u16, reference: &str, id: &str, n: [u32; 7]| {
        let [authors, ranked, replies, quotes, reactions, reposts, zaps] = n;
        format!(
            "({day}, '{reference}', unhex('{id}'), {authors}, {ranked}, {run}, {replies}, {quotes}, {reactions}, {reposts}, {zaps})"
        )
    };
    let gone = "ab".repeat(32);
    let rows = [
        row(D, "any", &id(WRITTEN), [1412, 371, 96, 14, 1301, 58, 3]),
        row(D, "any", &gone, [288, 31, 0, 2, 284, 9, 1]),
        row(D, "any", &id(NOTE), [40, 4, 40, 0, 0, 0, 0]),
        row(D, "any", &id(MESSAGE), [2, 0, 2, 0, 0, 0, 0]),
        row(D, "zap", &id(NOTE), [7, 0, 0, 0, 0, 0, 7]),
        row(D - 1, "any", &id(NOTE), [5, 0, 5, 0, 0, 0, 0]),
    ];
    let table = "cited_day (ins, ref, target, authors, ranked, run, replies, quotes, reactions, reposts, zaps)";
    ch(&db, "TRUNCATE TABLE cited_day").await;
    ch(
        &db,
        &format!("INSERT INTO {table} VALUES {}", rows.join(", ")),
    )
    .await;
    // the first insert day of the record is the one before `D`
    let first = format!(
        "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) VALUES ({D} - 2, 1, {D} - 1, 1, 100, 0)"
    );
    ch(&db, &first).await;
    db
}

// Property (`web::cited_page`): the page has the events of its document in their order, each with its numbers; a stored one
// leads to its page, which answers, and shows its first words as text that does nothing; one that is not in this record says
// so and leads nowhere; the days beside it are links only where they have a list. Source of truth: the document that the page
// names, over the same socket, and docs/spec/web.md#stats.
#[tokio::test]
async fn the_list_of_a_day_is_its_document() {
    let db = cited(0).await;
    let addr = open(&db).await;
    let day = page(addr, "/stats/cited").await;
    let doc = document(addr, &day, 0).await;
    let items = doc["items"].as_array().unwrap();
    assert_eq!(items.len(), 4, "{doc}");
    let n = |n: &Value| thousands(n.as_u64().unwrap());
    let wanted: Vec<Vec<String>> = items
        .iter()
        .map(|item| {
            let of = [
                "authors",
                "replies",
                "quotes",
                "reactions",
                "reposts",
                "zaps",
            ];
            of.iter().map(|field| n(&item[*field])).collect()
        })
        .collect();
    let shown = rows(&day, "events");
    let numbers: Vec<&[String]> = shown.iter().map(|row| &row[..6]).collect();
    assert_eq!(numbers, wanted);
    for (row, item) in shown.iter().zip(items) {
        assert_eq!(
            row[6].contains("not in this record"),
            item["event"].is_null(),
            "{row:?}"
        );
    }
    let list = within(&day, "events");
    let ways: Vec<&str> = links(list)
        .into_iter()
        .filter(|href| href.starts_with("/events/"))
        .collect();
    let stored = [id(WRITTEN), id(NOTE), id(MESSAGE)].map(|id| format!("/events/{id}"));
    assert_eq!(ways, stored);
    let kinds = links(list).into_iter();
    let kinds: Vec<&str> = kinds.filter(|href| href.starts_with("/kinds/")).collect();
    assert_eq!(kinds, ["/kinds/1", "/kinds/1", "/kinds/4"]);
    for href in links(list) {
        let answer = asked(addr, href, OPS).await;
        assert_eq!(answer.status, 200, "{href}");
    }
    assert!(list.iter().all(|tag| tag.name != "script"));
    let text = words(list);
    assert!(
        text.contains("<script>alert(1)</script> \\u{202e}gnol & \"quoted\""),
        "{text}"
    );
    assert!(text.contains("encrypted"), "{text}");
    let text = words(within(&day, "main"));
    for part in [
        "1,412 authors referred to the most cited event, on 9 December 2026",
        "Authors are keys: one person can hold many.",
        "The numbers are those of this record, not of the whole network.",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    let lower = text.to_lowercase();
    assert!(
        !lower.contains("trending") && !lower.contains("best"),
        "{text}"
    );
    assert!(!text.contains("Ranked"), "{text}");

    // the day before, and the way back; before the first day there is none
    let before = links(&day);
    let before = before
        .iter()
        .find(|href| href.ends_with("as_of=2026-12-08"))
        .unwrap();
    let before = page(addr, before).await;
    assert_eq!(rows(&before, "events").len(), 1);
    let ways = links(within(&before, "over-time"));
    assert!(
        ways.contains(&"/stats/cited") && !ways.iter().any(|href| href.contains("2026-12-07")),
        "{ways:?}"
    );

    let zaps = page(addr, "/stats/cited?reference=zap").await;
    let text = words(&zaps);
    assert!(
        text.contains("7 services signed a zap receipt for the most cited event"),
        "{text}"
    );
    let here = page(addr, "/stats/cited?only=stored&limit=2").await;
    assert_eq!(rows(&here, "events").len(), 2);
    let next = links(&here)
        .into_iter()
        .find(|href| href.contains("cursor="))
        .unwrap()
        .to_owned();
    assert_eq!(rows(&page(addr, &next).await, "events").len(), 1);
    assert_eq!(
        asked(addr, "/stats/cited?reference=likes", OPS)
            .await
            .status,
        400
    );
}

// Property: a page whose events do not fit its budget has every row with its numbers, and each says that its event was not
// read, with the way to it. Source of truth: the rows written by hand, whose ids lie far from each other in the index;
// docs/spec/api.md#extras.
#[tokio::test]
async fn rows_stand_without_their_events() {
    let db = cited(0).await;
    for sql in [
        "INSERT INTO id_index (id8, created_at, kind, pk4) \
         SELECT substring(SHA256(toString(number)), 1, 8), 1, 1, unhex('aaaaaaaa') FROM numbers(100000)"
            .to_owned(),
        format!(
            "INSERT INTO cited_day (ins, ref, target, authors, ranked, run, replies, quotes, reactions, reposts, zaps) \
             SELECT {D}, 'quote', SHA256(concat('x', toString(number))), 100 - number, 0, 0, 0, 100 - number, 0, 0, 0 \
             FROM numbers(30)"
        ),
    ] {
        ch(&db, &sql).await;
    }
    let small = Limits {
        operator_budget: Budget {
            max_rows_to_read: 5_000,
            ..HOUR.operator_budget
        },
        ..HOUR
    };
    let app = limited(&db, small, Trust::default()).await;
    let addr = start(app, http::api(), web::with_api(web::pages())).await;
    let list = page(addr, "/stats/cited?reference=quote").await;
    let rows = rows(&list, "events");
    let authors: Vec<&str> = rows.iter().map(|row| row[0].as_str()).collect();
    let wanted: Vec<String> = (76..=100).rev().map(|n| n.to_string()).collect();
    assert_eq!(authors, wanted);
    for row in &rows {
        let says = "not read in the time of this page";
        assert!(row.iter().any(|cell| cell.contains(says)), "{row:?}");
    }
    let ways = links(within(&list, "events")).into_iter();
    assert_eq!(ways.filter(|href| href.starts_with("/events/")).count(), 25);
}

// Property (`web::cited_page`): with a ranking each event has its ranked authors, and one line names the run that they are of.
// Source of truth: docs/spec/statistics.md#cited-ranked, and the document of the page.
#[tokio::test]
async fn the_ranked_authors_name_their_run() {
    let db = cited(41).await;
    let key = |n: u8| Ranked {
        pubkey: [n; 32],
        score: 0.5,
        rank: 50,
    };
    let run = Ranking::of(41, vec![key(1), key(2)], vec![([1; 32], [2; 32])]);
    run.write(&db).await;
    let pages = web::with_api(web::pages());
    let addr = start(seeded(&db).await, http::api(), pages).await;
    let day = page(addr, "/stats/cited").await;
    let doc = document(addr, &day, 0).await;
    let shown = rows(&day, "events");
    for (row, item) in shown.iter().zip(doc["items"].as_array().unwrap()) {
        assert_eq!(row[1], item["ranked"].to_string(), "{row:?}");
    }
    let text = words(&day);
    let line = "Ranked: the authors that run 41 of the ranking, of the insert day 2026-12-09, puts closer to its seeds than a \
                key picked at random.";
    assert!(text.contains(line), "{text}");
    assert!(links(&day).contains(&"/rank"));
}

// Property: a list with no event says what there is none of: the reference and the events that were asked for, never that no
// event refers to another one. Source of truth: the rows of the fixture, whose day has references and no quote alone.
#[tokio::test]
async fn an_empty_list_says_what_was_asked() {
    let db = cited(0).await;
    let left = "DELETE FROM cited_day WHERE ref = 'any' AND target != unhex(repeat('ab', 32))";
    ch(&db, left).await;
    let addr = open(&db).await;
    let day = "that arrived here on 9 December 2026";
    for (query, words) in [
        (
            "reference=quote",
            format!("No event that others quoteNo published event {day} quotes another one."),
        ),
        (
            "only=stored",
            format!(
                "No event in this record that others refer toNo published event {day} refers to an event of this record."
            ),
        ),
    ] {
        let page = page(addr, &format!("/stats/cited?{query}")).await;
        let text = self::words(within(&page, "main"));
        assert!(text.contains(&words), "{query}: {text}");
    }
}

// Property (`web::the_largest_address_has_its_budget`): a list opens with 25 events, and one of 100 with the longest first
// lines, the most that a reader gets whatever `limit` they ask for, is one page of at most 100 KB. Source of truth: docs/spec/web.md#speed.
#[tokio::test]
async fn a_full_list_has_its_budget() {
    let db = cited(41).await;
    let key = |n: u8| Ranked {
        pubkey: [n; 32],
        score: 0.5,
        rank: 50,
    };
    let run = Ranking::of(41, vec![key(1), key(2)], vec![([1; 32], [2; 32])]);
    run.write(&db).await;
    let id = "concat(leftPad(lower(hex(number)), 16, '0'), leftPad(lower(hex(number)), 48, '0'))";
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT 1, unhex(repeat('3c', 32)), 1795824000 + number, unhex({id}), unhex(repeat('00', 64)), [], \
                    repeat(['\u{1f642}', '&', '\u{202e}'][1 + number % 3], 400), 1600, 'full', {D} FROM numbers(1000, 300)"
        ),
        format!(
            "INSERT INTO cited_day (ins, ref, target, authors, ranked, run, replies, quotes, reactions, reposts, zaps) \
             SELECT {D}, 'any', unhex({id}), 1234567 + number, 123456, 41, 123456, 123456, 123456, 123456, 123456 FROM numbers(1000, 300)"
        ),
        "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events \
         WHERE pubkey = unhex(repeat('3c', 32))"
            .to_owned(),
    ] {
        ch(&db, &sql).await;
    }
    let pages = web::with_api(web::pages());
    let addr = start(seeded(&db).await, http::api(), pages).await;
    for (target, rows_of) in [("/stats/cited", 25), ("/stats/cited?limit=500", 100)] {
        let day = page(addr, target).await;
        let shown = rows(&day, "events");
        assert_eq!(shown.len(), rows_of, "{target}");
        assert!(
            shown.iter().all(|row| row[7].ends_with('…')),
            "{:?}",
            shown[0]
        );
    }
}
