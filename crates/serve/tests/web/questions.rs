//! The pages of the questions (docs/spec/web.md#stats): each has the one form, and its numbers are those of the documents
//! that it names. Over a socket.

use std::collections::BTreeMap;
use std::net::SocketAddr;

use bigbrotr_core::Level;
use bigbrotr_core::doc::{QUESTIONS, thousands};
use bigbrotr_core::policy::KindPolicy;
use bigbrotr_serve::{http, web};
use bigbrotr_store::pg::rows::governor;
use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use crate::common::{OPS, app, asked, private, query_storing, start, tick};
use crate::markup::{Tag, said, tags, within};
use crate::recorded::{D, world_with};
use crate::status::ROLES;
use crate::world::ch;

/// Thirteen months with numbers, 2025-11 to 2026-11, and the start of 2026-12: March 2026 has low coverage. The first
/// insert day is the one before `D`.
pub(crate) async fn a_year() -> TempDb {
    let db = world_with(&[]).await;
    let first = "addMonths(toDate('2025-11-01'), number)";
    let month = format!("toYYYYMM({first})");
    for sql in [
        format!(
            "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) VALUES ({D} - 2, 5, {D} - 1, 1, 100, 0)"
        ),
        format!(
            "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
             SELECT {first} + 3, k.1, {D}, k.2 + number * k.3, 100, 0 FROM numbers(14) \
             ARRAY JOIN [(1, 15000, 900), (7, 23000, 1100), (6, 2100, 30), (5, 214, 4), (62, 3, 1), (30023, 40, 2)] AS k"
        ),
        format!(
            "INSERT INTO active_authors (period, start, n, as_of) \
             SELECT 'month', {first}, 30000 + number * 1000, {D} FROM numbers(14)"
        ),
        format!(
            "INSERT INTO active_authors (period, start, n, as_of) \
             SELECT 'week', toDate('2025-11-03') + number * 7, 12000 + number * 100, {D} FROM numbers(58)"
        ),
        format!(
            "INSERT INTO active_authors (period, start, n, as_of) \
             SELECT 'day', toDate({D} - number), 6000 - number, {D} FROM numbers(400)"
        ),
        format!(
            "INSERT INTO author_volume_month (month, scope, kind, label, b, authors, events, in_no_other, top, as_of) \
             SELECT {first}, 'kind', k.1, '', 0, k.2 + number * 100, k.3 + number * 900, k.2 / 10, \
                    arrayMap(i -> 40, range(200)), {D} \
             FROM numbers(13) ARRAY JOIN [(1, 9000, 15000), (7, 14000, 23000), (30023, 800, 2000)] AS k"
        ),
        format!(
            "INSERT INTO author_volume_month (month, scope, kind, label, b, authors, events, in_no_other, top, as_of) \
             SELECT toDate('2026-11-01'), s.1, 0, s.2, 0, s.3, s.4, 10, [90, 80, 70], {D} FROM numbers(1) \
             ARRAY JOIN [('family', 'note', 9100, 16000), ('family', 'reaction', 14000, 23000), ('nip', '01', 9000, 15000), \
                         ('nip', '', 12, 30), ('all', '', 21000, 40000)] AS s"
        ),
        format!(
            "INSERT INTO replication (month, kind, k, ins, delta) \
             SELECT {month}, kind, 1 + k, {D}, (if(kind = 7, 5000, 3000) + number * 100) / (1 + k) \
             FROM numbers(14) ARRAY JOIN [1, 7] AS kind ARRAY JOIN range(70) AS k"
        ),
        format!(
            "INSERT INTO delay_first (month, kind, b, late, ins, n) \
             SELECT {month}, kind, b, 'no', {D}, 4000 / (1 + b) FROM numbers(13) \
             ARRAY JOIN [1, 7] AS kind ARRAY JOIN range(12) AS b"
        ),
        format!(
            "INSERT INTO delay_first (month, kind, b, late, ins, n) \
             SELECT {month}, 1, 12 + b, ['sync', 'backdated', 'unclassified'][1 + b % 3], {D}, 300 - b * 20 \
             FROM numbers(13) ARRAY JOIN range(12) AS b"
        ),
        // the active days of the keys of each month that has ended
        format!(
            "INSERT INTO author_cohort (class, month, key, authors, as_of) \
             SELECT 'days', {first}, k.1, k.2 + number * k.3, {D} FROM numbers(13) \
             ARRAY JOIN [('1', 18000, 600), ('2-3', 9000, 300), ('16+', 3000, 100)] AS k"
        ),
        format!(
            "INSERT INTO derived_state (tbl, done_ins, epoch, canon, kept_months, state, updated) \
             SELECT 'author_cohort', {D}, 1, max(version), [], 'ok', now64(3) FROM relay_canon"
        ),
        // the weights of the relays in the coverage of a month
        format!(
            "INSERT INTO relay_kind_month (relay, month, kind, ins, n) \
             SELECT relay, {month}, kind, {D}, 5000 FROM numbers(12) ARRAY JOIN [1, 2] AS relay ARRAY JOIN [1, 7, 5] AS kind"
        ),
        format!(
            "INSERT INTO coverage_month (relay, month, access, method, covered_s, window_s, kinds_skipped, as_of) \
             SELECT relay, {month}, 'anon', 'req', if({month} = 202603 AND relay > 1, 1000, 2592000), 2592000, [], {D} \
             FROM numbers(13) ARRAY JOIN range(1, 19) AS relay"
        ),
        format!(
            "INSERT INTO headline_log (insert_day, name, start, value, relays_covered, relays_collected, low_coverage, at) \
             SELECT {D} - 9 + s * 9, n.1, {first}, (n.2 + number * n.3) * if(s = 0, 0.96, 1), 17, 18, \
                    {month} = 202603, now64(3) \
             FROM numbers(13) ARRAY JOIN [0, 1] AS s ARRAY JOIN \
             [('events_month', 40000, 1000), ('authors_month', 30000, 1000), ('authors_note_month', 9000, 100), \
              ('one_relay_share', 0.3, 0.001), ('relays_p50', 3, 0)] AS n"
        ),
    ] {
        ch(&db, &sql).await;
    }
    db
}

fn words(tags: &[Tag]) -> String {
    said(tags).split_whitespace().collect::<Vec<_>>().join(" ")
}

fn links(page: &[Tag]) -> Vec<&str> {
    page.iter().filter_map(|tag| tag.get("href")).collect()
}

fn count(n: &Value) -> String {
    thousands(n.as_u64().unwrap())
}

/// The cells of the rows of the tables in the element `id`.
pub(crate) fn rows(page: &[Tag], id: &str) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut is_cell = false;
    for tag in within(page, id) {
        match tag.name.as_str() {
            "tr" => {
                rows.push(Vec::new());
                is_cell = false;
            }
            "td" => {
                rows.last_mut().unwrap().push(tag.text.clone());
                is_cell = true;
            }
            _ if is_cell => {
                let cell = rows.last_mut().and_then(|row| row.last_mut());
                cell.unwrap().push_str(&tag.text);
            }
            _ => {}
        }
    }
    rows.retain(|row| !row.is_empty());
    for cell in rows.iter_mut().flatten() {
        *cell = cell.replace('\u{a0}', " ").trim().to_owned();
    }
    rows
}

async fn open(db: &TempDb) -> SocketAddr {
    start(app(db).await, http::api(), web::with_api(web::pages())).await
}

async fn page(addr: SocketAddr, target: &str) -> Vec<Tag> {
    let answer = asked(addr, target, OPS).await;
    assert_eq!(answer.status, 200, "{target}: {}", answer.text());
    let bytes = answer.text().len();
    assert!(bytes < 100_000, "{target}: {bytes} bytes");
    tags(answer.text())
}

/// The documents that a page names, in its order.
fn documents(page: &[Tag]) -> Vec<String> {
    let cite = links(within(page, "cite"));
    let of_api = cite.into_iter().filter(|href| href.starts_with("/v1/"));
    of_api
        .filter(|href| !href.contains("format=csv"))
        .map(str::to_owned)
        .collect()
}

async fn document(addr: SocketAddr, page: &[Tag], which: usize) -> Value {
    let documents = documents(page);
    asked(addr, &documents[which], OPS).await.ok()
}

/// The pages of the questions that this serve has, each with the parameters of a second request.
const PAGES: [(&str, &str, &str); 7] = [
    (
        "events",
        "/stats/events",
        "period=month&since=2026-03&kinds=1,7",
    ),
    ("authors", "/stats/authors", "period=week&compare=previous"),
    (
        "author_volume",
        "/stats/author-volume",
        "kinds=1,7&by=family&since=2026-02",
    ),
    (
        "replication",
        "/stats/replication",
        "kinds=1,7&compare=year",
    ),
    ("delay", "/stats/delay", "kinds=7&until=2026-10"),
    (
        "deletions",
        "/stats/deletions",
        "since=all&compare=previous",
    ),
    (
        "summary",
        "/stats/summary",
        "since=2026-06&name=events_month",
    ),
];

// Property (`web::every_question_has_the_form`): each question page has the question of the core as its title, the closed
// parts, the cite line of its document byte for byte, and a link to each document that it reads; the form has the fields
// that its question takes and no other one; the address of the numbers of its insert day gives the same table, and a
// question that keeps only its last state says so in its place; each link of the page that changes it answers; its
// statement runs over the views; and no page is over its budget. Source of truth: the list of the questions, the documents
// of the API over the same socket, docs/spec/web.md#stats-page and #speed.
#[tokio::test]
async fn every_question_has_the_form() {
    let db = a_year().await;
    let addr = open(&db).await;
    for (name, path, more) in PAGES {
        let of = QUESTIONS.iter().find(|of| of.name == name);
        let is_kept = of.is_none_or(|of| of.built.unwrap().question.per_insert_day());
        for target in [path.to_owned(), format!("{path}?{more}")] {
            let page = page(addr, &target).await;
            let text = words(&page);
            if let Some(of) = of {
                assert!(
                    text.contains(of.asks) && text.contains(of.meaning),
                    "{target}: {text}"
                );
            }
            let first = document(addr, &page, 0).await;
            let cite = first["cite"].as_str().unwrap();
            let shown = page
                .iter()
                .any(|tag| tag.name == "code" && tag.text == cite);
            assert!(shown, "{target}: {cite}: {text}");
            let command = cite.rsplit_once(" · ").unwrap().1;
            assert!(
                text.contains(&format!("in a terminal: {command}")),
                "{target}: {text}"
            );
            // the parts stand in one order: the question, what can be changed, its numbers, the closed parts
            let main = words(within(&page, "main"));
            let asks = of.map_or("How did the headline numbers change?", |of| of.asks);
            let mut from = 0;
            for part in [
                "Statistics › ",
                asks,
                "3 months",
                "Other dates and filters",
                "Go on",
                "The numbers",
                "How it is counted",
                "Cite, download, query",
                cite,
            ] {
                let at = main[from..].find(part);
                from += at.unwrap_or_else(|| panic!("{target}: {part}, after {from}: {main}"));
                from += part.len();
            }
            // a link of the period changes nothing else
            let kept = |href: &str| -> Vec<String> {
                let query = href.split_once('?').map_or("", |(_, query)| query);
                let times = ["since=", "until=", "month=", "cursor="];
                let mut kept: Vec<String> = query
                    .split('&')
                    .filter(|p| !p.is_empty() && !times.iter().any(|time| p.starts_with(time)))
                    .map(|p| p.replace("%2C", ","))
                    .collect();
                kept.sort_unstable();
                kept
            };
            let nav = page
                .iter()
                .position(|tag| tag.name == "nav" && tag.get("aria-label") == Some("Period"));
            let periods = page[nav.unwrap() + 1..]
                .iter()
                .take_while(|tag| tag.name != "/nav");
            let periods: Vec<&str> = periods.filter_map(|tag| tag.get("href")).collect();
            assert_eq!(periods.len(), 3, "{target}");
            for href in periods {
                assert_eq!(kept(href), kept(&target), "{target}: {href}");
            }
            for id in ["numbers", "method", "cite"] {
                let fold = page
                    .iter()
                    .find(|tag| tag.name == "details" && tag.get("id") == Some(id));
                assert!(fold.unwrap().get("open").is_none(), "{target}: {id}");
            }
            for of in documents(&page) {
                let doc = asked(addr, &of, OPS).await;
                assert_eq!(doc.status, 200, "{target}: {of}: {}", doc.text());
            }

            // the fields are parameters of the document, and as_of only where an earlier day is exact
            let fields: Vec<&str> = page
                .iter()
                .filter(|tag| tag.name == "input" && tag.get("type") == Some("text"))
                .filter_map(|tag| tag.get("name"))
                .filter(|name| *name != "q")
                .collect();
            assert!(
                fields.contains(&"since") && fields.contains(&"month"),
                "{target}: {fields:?}"
            );
            assert_eq!(fields.contains(&"as_of"), is_kept, "{target}: {fields:?}");
            for field in fields {
                let value = match field {
                    "kinds" => "1",
                    "name" => "events_month",
                    "as_of" => "2026-12-09",
                    _ => "2026-11",
                };
                let door = format!("/v1{path}?{field}={value}");
                let doc = asked(addr, &door, OPS).await;
                assert_eq!(doc.status, 200, "{door}: {}", doc.text());
            }

            let own: Vec<String> = links(&page)
                .into_iter()
                .filter(|href| href.starts_with(path) && !href.starts_with("/v1"))
                .map(str::to_owned)
                .collect();
            let later = own.iter().find(|href| href.contains("as_of="));
            assert_eq!(later.is_some(), is_kept, "{target}: {own:?}");
            if let Some(later) = later {
                let again = self::page(addr, later).await;
                assert_eq!(rows(&again, "numbers"), rows(&page, "numbers"), "{later}");
            } else {
                assert!(
                    text.contains("This table keeps only its last state."),
                    "{target}: {text}"
                );
                // the recipe of the question, where the documentation has one
                let recipe = "The numbers of an earlier day, from the record: SQL recipe 12.";
                assert_eq!(text.contains(recipe), name == "authors", "{target}: {text}");
            }
            assert!(own.len() >= 3, "{target}: {own:?}");
            for href in own {
                let answer = asked(addr, href.split('#').next().unwrap(), OPS).await;
                assert_eq!(answer.status, 200, "{target}: {href}: {}", answer.text());
            }

            for sql in within(&page, "cite").iter().filter(|tag| tag.name == "pre") {
                let sql = sql.text.replace("bb.", &format!("{}.bb_", db.name()));
                let rows = format!("SELECT count() FROM ({sql})");
                let rows: u64 = db.clickhouse().query(&rows).fetch_one().await.unwrap();
                assert!(rows > 0, "{target}: {sql}");
            }
        }
    }
}

// Property (`web::questions_equal_documents`): the numbers of each page are the items of its document, in the order of time,
// with "low coverage" beside a month that few relays gave and "so far" beside the one that runs. Source of truth: the
// documents that the page names, over the same socket.
#[tokio::test]
async fn questions_equal_documents() {
    let db = a_year().await;
    let addr = open(&db).await;

    // the keys: by month those on two days stand beside all of them
    let keys = page(addr, "/stats/authors?period=month&since=all").await;
    let doc = document(addr, &keys, 0).await;
    let low = |month: &str| {
        let coverage = doc["coverage"].as_array().unwrap();
        coverage
            .iter()
            .any(|of| of["month"] == month && of["low_coverage"] == true)
    };
    let wanted: Vec<[String; 3]> = doc["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            let month = &item["start"].as_str().unwrap()[..7];
            let days = match &item["two_days"] {
                Value::Null => "not yet: after the end of the month".to_owned(),
                days => count(days),
            };
            [month.to_owned(), count(&item["authors"]), days]
        })
        .collect();
    let seen = rows(&keys, "nums-over-time");
    let cells: Vec<[String; 3]> = seen
        .iter()
        .map(|row| [row[0].clone(), row[1].clone(), row[2].clone()])
        .collect();
    assert_eq!(cells, wanted);
    assert_eq!(
        cells
            .iter()
            .filter(|cells| cells[2].contains("not yet"))
            .count(),
        1
    );
    assert!(low("2026-03"));
    for row in &seen {
        let note = row.last().unwrap();
        // a month that still runs is not judged yet
        let is_running = row[0] == "2026-12";
        assert_eq!(note.contains("so far"), is_running, "{row:?}");
        let is_low = low(&row[0]) && !is_running;
        assert_eq!(note.contains("low coverage"), is_low, "{row:?}");
    }
    let text = words(&keys);
    assert!(
        text.contains("42.0 k keys that signed an event in November 2026"),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "{} one-time keys are counted apart.",
            count(&doc["one_time_keys"])
        )),
        "{text}"
    );
    let weeks = page(addr, "/stats/authors?period=week&since=2026-11").await;
    let doc = document(addr, &weeks, 0).await;
    let starts: Vec<&str> = doc["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["start"].as_str().unwrap())
        .collect();
    let seen = rows(&weeks, "nums-over-time");
    assert_eq!(seen.iter().map(|row| &*row[0]).collect::<Vec<_>>(), starts);

    // the keys of each kind, NIP and family
    for by in ["", "?by=nip", "?by=family", "?by=all"] {
        let volume = page(addr, &format!("/stats/author-volume{by}")).await;
        let doc = document(addr, &volume, 2).await;
        let items = doc["items"].as_array().unwrap();
        let wanted: Vec<[String; 3]> = items
            .iter()
            .map(|item| ["authors", "events", "in_no_other"].map(|field| count(&item[field])))
            .collect();
        let seen: Vec<[String; 3]> = rows(&volume, "parts")
            .into_iter()
            .map(|row| [row[1].clone(), row[2].clone(), row[3].clone()])
            .collect();
        assert_eq!(seen, wanted, "{by}");
        assert!(!wanted.is_empty(), "{by}");
    }

    // the relays of each event: the share by month, the histogram of the last one
    let relays = page(addr, "/stats/replication").await;
    let doc = document(addr, &relays, 0).await;
    let items = doc["items"].as_array().unwrap();
    let share =
        |item: &Value| format!("{:.1} %", item["one_relay_share"].as_f64().unwrap() * 100.0);
    let seen = rows(&relays, "nums-over-time");
    assert_eq!(
        seen.iter().filter(|row| row[1] != "no event seen").count(),
        items.len()
    );
    for item in items {
        let row = seen
            .iter()
            .find(|row| row[0] == item["month"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            row[2..5],
            [
                count(&item["events"]),
                item["relays_p50"].to_string(),
                item["relays_p90"].to_string()
            ]
        );
    }
    let last = items
        .iter()
        .find(|item| item["month"] == "2026-11")
        .unwrap();
    let text = words(&relays);
    assert!(
        text.contains(&format!(
            "{} of the notes of November 2026 were seen on one relay only",
            share(last)
        )),
        "{text}"
    );
    let of = |from: u64, to: u64| {
        let buckets = last["buckets"].as_array().unwrap().iter();
        let own = buckets.filter(|b| (from..=to).contains(&b["relays_min"].as_u64().unwrap()));
        thousands(own.map(|b| b["events"].as_u64().unwrap()).sum())
    };
    let histogram = rows(&relays, "nums-relays");
    for (name, from, to) in [
        ("1", 1, 1),
        ("2", 2, 2),
        ("3 to 5", 3, 5),
        ("11 to 20", 11, 20),
        ("51 or more", 51, 100),
    ] {
        let row = histogram
            .iter()
            .find(|row| row[0] == name)
            .unwrap_or_else(|| panic!("{name}: {histogram:?}"));
        assert_eq!(row[1], of(from, to), "{name}");
    }
    assert_eq!(histogram.last().unwrap()[3], "100.0 %");

    // the delay: a histogram, whose months stand under it
    let delay = page(addr, "/stats/delay").await;
    let doc = document(addr, &delay, 0).await;
    let items = doc["items"].as_array().unwrap();
    let months = rows(&delay, "months");
    let wanted: Vec<[String; 3]> = items
        .iter()
        .map(|item| {
            [
                item["month"].as_str().unwrap().to_owned(),
                count(&item["events"]),
                count(&item["events_live"]),
            ]
        })
        .collect();
    let seen: Vec<[String; 3]> = months
        .iter()
        .map(|row| [row[0].clone(), row[1].clone(), row[2].clone()])
        .collect();
    assert_eq!(seen, wanted);
    let last = items
        .iter()
        .find(|item| item["month"] == "2026-11")
        .unwrap();
    let under = format!("under {} s", last["p50_s"]["to_s"]);
    let row = months.iter().find(|row| row[0] == "2026-11").unwrap();
    assert_eq!(row[3], under);
    let chart = words(within(&delay, "over-time"));
    assert!(
        chart.contains("half by here") && chart.contains("95 % by here"),
        "{chart}"
    );
    assert!(
        words(&delay).contains(&format!(
            "{under} after its date, half of the notes of November 2026 that came live"
        )),
        "{}",
        words(&delay)
    );
    let late: u64 = last["buckets"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| b["late"] == "sync")
        .map(|b| b["events"].as_u64().unwrap())
        .sum();
    let shown: u64 = rows(&delay, "nums-delay")
        .iter()
        .map(|row| row[2].replace(',', "").parse::<u64>().unwrap())
        .sum();
    assert_eq!(shown, late);

    // the requests, and what they mark
    let requests = page(addr, "/stats/deletions").await;
    let doc = document(addr, &requests, 0).await;
    let seen = rows(&requests, "nums-over-time");
    let of = |month: &str, kind: u64| {
        let items = doc["items"].as_array().unwrap();
        items
            .iter()
            .find(|item| item["month"] == month && item["kind"] == kind)
            .map(|item| count(&item["requests"]))
    };
    for row in &seen {
        assert_eq!(of(&row[0], 5).as_ref(), Some(&row[1]), "{row:?}");
        assert_eq!(of(&row[0], 62).as_ref(), Some(&row[2]), "{row:?}");
    }
    assert_eq!(seen.len(), 12);
    for (id, fields) in [
        (
            "targets",
            &["id", "id_not_stored", "coordinate", "vanish"][..],
        ),
        (
            "marked",
            &[
                "deletion_requested_by_id",
                "deletion_requested_by_coordinate",
                "vanish_requested",
            ],
        ),
    ] {
        let wanted: Vec<String> = fields.iter().map(|field| count(&doc[id][field])).collect();
        let seen: Vec<String> = rows(&requests, id)
            .into_iter()
            .map(|row| row[1].clone())
            .collect();
        assert_eq!(seen, wanted, "{id}");
    }
}

// Property (`web::stats_part_not_kept`): at an earlier insert day a part that has no count of that day says so, with the way
// to the newest numbers, and no number stands in its place. Source of truth: `missing` of the document,
// docs/spec/web.md#states.
#[tokio::test]
async fn a_part_that_is_not_kept_says_so() {
    let db = a_year().await;
    let addr = open(&db).await;
    let target = "/stats/deletions?as_of=2026-12-08";
    let old = page(addr, target).await;
    let doc = document(addr, &old, 0).await;
    assert_eq!(
        doc["missing"]["targets"], "not_kept_per_insert_day",
        "{doc}"
    );
    for id in ["targets", "marked"] {
        assert!(rows(&old, id).is_empty(), "{id}");
        let block = within(&old, id);
        let text = words(block);
        assert!(text.contains("not kept per insert day"), "{text}");
        assert_eq!(links(block), ["/stats/deletions"], "{id}");
    }
}

// Property (`web::stats_index_from_list`): the catalogue has each question of its one document under its theme, with the
// number that the document gives and its month; a question with a page leads to it, and no number is 0 where there is none.
// Source of truth: `/v1/stats` over the same socket, docs/spec/web.md#stats-index.
#[tokio::test]
async fn the_catalogue_is_the_list() {
    let db = a_year().await;
    let addr = open(&db).await;
    let index = page(addr, "/stats").await;
    assert_eq!(documents(&index), ["/v1/stats"]);
    let doc = document(addr, &index, 0).await;
    let items = doc["items"].as_array().unwrap();
    assert!(
        items.iter().filter(|item| item["now"].is_object()).count() >= 4,
        "{doc}"
    );
    // the rows of each theme stand after its name
    let mut themes: BTreeMap<String, Vec<Vec<String>>> = BTreeMap::new();
    let mut theme = String::new();
    for row in rows(&index, "questions") {
        if let [name] = row.as_slice() {
            theme.clone_from(name);
        } else {
            themes.entry(theme.clone()).or_default().push(row);
        }
    }
    let name_of = |token: &str| {
        let href = format!("#{token}");
        let link = index.iter().find(|tag| tag.get("href") == Some(&*href));
        link.unwrap_or_else(|| panic!("{href}")).text.clone()
    };
    for item in items {
        let rows = &themes[&name_of(item["theme"].as_str().unwrap())];
        let asks = item["asks"].as_str().unwrap();
        let row = rows
            .iter()
            .find(|row| row[0] == asks)
            .unwrap_or_else(|| panic!("{asks}: {rows:?}"));
        if let Some(value) = item["now"]["value"].as_f64() {
            let value = match item["now"]["unit"].as_str() {
                Some("share") => format!("{:.1} %", value * 100.0),
                _ => count(&item["now"]["value"]),
            };
            assert!(
                row[1].starts_with(&value) && row[1].contains("November 2026"),
                "{asks}: {row:?}"
            );
        } else {
            assert!(!row[1].starts_with('0'), "{asks}: {row:?}");
        }
    }
    // the label of the field, as its schema has it
    let text = words(within(&index, "questions"));
    for wanted in [
        "52,000 events, November 2026",
        "42,000 authors, November 2026",
        "31.2 % seen on one relay only, November 2026",
    ] {
        assert!(text.contains(wanted), "{wanted}: {text}");
    }
    // each way in is a page, and each theme of the specification has its place
    for href in links(within(&index, "main")) {
        if let Some(theme) = href.strip_prefix('#') {
            assert!(!within(&index, theme).is_empty(), "{href}");
        } else if href.starts_with("/stats") {
            assert_eq!(asked(addr, href, OPS).await.status, 200, "{href}");
        }
    }
    for theme in [
        "size", "keys", "relays", "spread", "speed", "removal", "outbox", "protocol", "money",
    ] {
        assert!(!within(&index, theme).is_empty(), "{theme}");
    }
}

// Property (`web::stats_index_states`): a question that this installation cannot answer says why in its row, with no number
// in its place: each one that needs the events where only the census runs, and the deletion requests where the events are
// stored without their tags. Source of truth: docs/spec/web.md#states and #stats-index.
#[tokio::test]
async fn the_catalogue_says_why_there_is_no_number() {
    let numbers = async |db: &TempDb, level: Level| -> Vec<(Value, String)> {
        let store = db.store_as(&db.reader().await).await;
        let core = query_storing(db, store, KindPolicy::all(level)).await;
        let pages = web::with_api(web::pages());
        let addr = start(private(db, core).await, http::api(), pages).await;
        let index = page(addr, "/stats").await;
        let doc = document(addr, &index, 0).await;
        let shown = rows(&index, "questions");
        let row = |item: &Value| {
            let own = shown.iter().find(|row| item["asks"] == row[0]);
            own.unwrap_or_else(|| panic!("{item}"))[1].clone()
        };
        let items = doc["items"].as_array().unwrap();
        items
            .iter()
            .map(|item| (item["question"].clone(), row(item)))
            .collect()
    };
    let census = TempDb::new().await;
    governor::upsert(census.postgres(), &tick()).await.unwrap();
    census.postgres().batch_execute(ROLES).await.unwrap();
    for (question, now) in numbers(&census, Level::Skip).await {
        assert!(!now.starts_with('0'), "{question}: {now}");
        if question != "relay-reach" {
            let wanted = "not collected: this installation runs only the census";
            assert!(now.contains(wanted), "{question}: {now}");
        }
    }
    let lean = a_year().await;
    let found = numbers(&lean, Level::Meta).await;
    let (_, now) = found
        .iter()
        .find(|(question, _)| question == "deletions")
        .unwrap();
    assert!(
        now.starts_with("not measured by this installation: kinds 5, 62"),
        "{now}"
    );
    assert!(
        found.iter().all(|(_, now)| !now.starts_with('0')),
        "{found:?}"
    );
}

// Property (`web::summary_rows_equal_log`): each month of each headline has the value that was shown last and the one that
// was shown first, with their days, the words of low coverage beside both, and the page of its number of today. Source of
// truth: the document that the page names, over the same socket.
#[tokio::test]
async fn the_summary_is_the_log() {
    let db = a_year().await;
    let addr = open(&db).await;
    let summary = page(addr, "/stats/summary").await;
    let doc = document(addr, &summary, 0).await;
    let items = doc["items"].as_array().unwrap();
    let table = rows(&summary, "months");
    let events: Vec<&Value> = items
        .iter()
        .filter(|item| item["name"] == "events_month")
        .collect();
    let row = table
        .iter()
        .find(|row| row[0].starts_with("Events seen"))
        .unwrap();
    assert_eq!(row.len(), 1 + events.len());
    // 2026-01 to 2026-12, whose last month has not ended
    assert_eq!(events.len(), 11);
    for (cell, item) in row[1..].iter().zip(&events) {
        let [last, first] = ["last", "first"].map(|of| count(&item[of]["value"]));
        assert!(cell.starts_with(&last), "{cell}: {item}");
        assert!(
            cell.contains(&format!("9 Decfirst {first}, 30 Nov")) || cell.contains("low coverage"),
            "{cell}"
        );
        let is_low = item["coverage"]["low_coverage"] == true;
        let words = cell.matches("low coverage").count();
        assert_eq!(words, if is_low { 2 } else { 0 }, "{cell}: {item}");
    }
    let page_of = |item: &Value| item["links"]["now"].as_str().unwrap().replace("/v1", "");
    let named = links(within(&summary, "months"));
    for item in &events {
        assert!(named.contains(&&*page_of(item)), "{item}");
        assert_eq!(asked(addr, &page_of(item), OPS).await.status, 200);
    }
    // a headline that the log does not have says so, with no 0
    let new = table
        .iter()
        .find(|row| row[0] == "Keys seen for the first time");
    assert_eq!(new.unwrap()[1..], ["not in the log"]);

    // the file has the same values
    let csv = links(&summary)
        .into_iter()
        .find(|href| href.starts_with("/v1/stats/summary") && href.contains("format=csv"));
    let file = asked(addr, csv.unwrap(), OPS).await;
    let mut lines = file.text().lines();
    let cells = |line: &str| -> Vec<String> {
        line.split(',')
            .map(|cell| cell.trim_matches('"').to_owned())
            .collect()
    };
    let heads = cells(lines.next().unwrap());
    let at = |name: &str| {
        heads
            .iter()
            .position(|head| *head == name)
            .unwrap_or_else(|| panic!("{name}: {heads:?}"))
    };
    let (name, last, first) = (at("name"), at("last.value"), at("first.value"));
    let of_events: Vec<[String; 2]> = lines
        .map(cells)
        .filter(|cells| cells[name] == "events_month")
        .map(|cells| [cells[last].to_owned(), cells[first].to_owned()])
        .collect();
    let of_document = |item: &&Value| ["last", "first"].map(|of| item[of]["value"].to_string());
    assert_eq!(
        of_events,
        events.iter().map(of_document).collect::<Vec<_>>()
    );
}

// Property (`web::a_question_says_what_it_shows`): the chart of a request begins with it, also where the months that it
// stands against are not recorded; the row of the kinds names those of the chart; a list is read as its example is
// written; and the headline numbers of an installation that collects nothing say why there are none. Source of truth: the
// rows written here, and docs/spec/web.md#stats-page and #states.
#[tokio::test]
async fn a_question_says_what_it_shows() {
    let db = a_year().await;
    for sql in [
        "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
         SELECT 20150 + number * 30, 1, 20170 + number * 25, 50, 1, 0 FROM numbers(4)",
        "INSERT INTO seen_day (ins, month, events) \
         SELECT 20170 + number * 25, toStartOfMonth(toDate(20150 + number * 30)), 50 FROM numbers(4)",
        "INSERT INTO config_log (at, provenance, levels, since) VALUES \
         ('2025-03-10 00:00:00', 'off', '{\"default\":\"full\"}', 0), \
         ('2025-06-20 00:00:00', 'all', '{\"default\":\"full\"}', 0)",
    ] {
        ch(&db, sql).await;
    }
    let addr = open(&db).await;
    let relays = page(addr, "/stats/replication?compare=year").await;
    let doc = document(addr, &relays, 0).await;
    assert!(!doc["not_recorded"].as_array().unwrap().is_empty(), "{doc}");
    let seen = rows(&relays, "nums-over-time");
    assert_eq!((seen.len(), &*seen[0][0]), (12, "2026-01"));

    let volume = page(addr, "/stats/author-volume?kinds=7&family=note").await;
    let text = words(within(&volume, "over-time"));
    assert!(text.contains("noteskind 7"), "{text}");

    let written = "/stats/summary?name=events_month,%20authors_month";
    let written = asked(addr, written, OPS).await;
    let clean = "/stats/summary?name=events_month,authors_month";
    assert_eq!(
        (written.status, written.header("location")),
        (303, Some(clean))
    );
    page(addr, clean).await;

    let census = TempDb::new().await;
    governor::upsert(census.postgres(), &tick()).await.unwrap();
    census.postgres().batch_execute(ROLES).await.unwrap();
    let store = census.store_as(&census.reader().await).await;
    let core = query_storing(&census, store, KindPolicy::all(Level::Skip)).await;
    let pages = web::with_api(web::pages());
    let addr = start(private(&census, core).await, http::api(), pages).await;
    let text = words(&page(addr, "/stats/summary").await);
    assert!(
        text.contains("this installation runs only the census"),
        "{text}"
    );
}
