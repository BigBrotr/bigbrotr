//! What a page asks of the record (docs/spec/web.md#speed), over a socket: the statements that ClickHouse logged.

use bigbrotr_serve::{http, web};

use crate::common::{OPS, app, asked, get, start};
use crate::first_day::collecting;
use crate::home::numbers;
use crate::markup::{tags, within};
use crate::recorded::{AUTHOR, world_with};

/// The tables with a row for each event, for each of its tags or for each relay that had it.
const RAW: [&str; 7] = [
    "events",
    "sightings",
    "id_index",
    "tags",
    "by_time",
    "by_author",
    "by_arrival",
];

// Property (`web::no_chart_reads_raw_events`): on a record with complete days, the pages of the network read no table with
// a row for each event, nor its marks, but the list of the cited events, which reads those that it shows by their keys; the
// page of an author reads them as often as the documents of the author and of its latest events do
// (docs/spec/web.md#author), so no part of it has a read of its own; and no page sends more statements than its number
// here. Source of truth: the statements that ClickHouse logged for each page and for the two documents, with the tables
// that each of them read.
#[tokio::test]
async fn no_chart_reads_raw_events() {
    let db = world_with(&numbers()).await;
    collecting(&db).await;
    let pages = web::with_api(web::pages());
    let addr = start(app(&db).await, http::api(), pages).await;
    let moved = get(addr, &format!("/authors/{AUTHOR}")).await;
    let author = moved.header("location").unwrap().to_owned();
    let document = format!("/v1/authors/{AUTHOR}");
    let latest = format!("/v1/events?authors={AUTHOR}&limit=10");
    // Four statements of a relay document, and three of the list, are the facts of a choice (docs/spec/api.md#relay-facts):
    // the authors that name the relay, its horizon, its direct messages without AUTH and its first arrivals. They read
    // `retention` and tables of the statistics. Two of a page with bands are how far back each relay is now.
    let doors = [
        ("/", 17),
        ("/coverage", 15),
        ("/map", 6),
        // one of them is the health of all the relays, which the home has too
        ("/relays?view=collection", 13),
        ("/relays?view=directory", 13),
        ("/relays/wss/r1.example", 34),
        ("/relays/wss/r1.example?view=checks", 20),
        // one of them is the levels of the periods: an absence has a number only where the requests are known
        ("/relays/wss/r1.example?view=collection", 70),
        ("/relays/wss/r1.example?view=sessions", 21),
        ("/relays/wss/r1.example?view=docs", 21),
        ("/relays/compare", 0),
        ("/relays/compare?r=wss://r1.example&r=wss://r2.example", 76),
        ("/status", 2),
        ("/status?last=month", 2),
        ("/status?last=all", 2),
        ("/stats/events", 22),
        ("/stats/events?period=month", 22),
        ("/stats/events?kinds=1", 22),
        ("/stats/events?kinds=1,7&compare=previous", 23),
        // six of them are the runs of the questions that a job counts by the month, and three say why a question has no
        // number: the levels of the periods, the first start of collect, and which of these questions have an item. The others
        // are the first row of the map and of the kinds
        ("/stats", 24),
        ("/stats/summary", 5),
        ("/kinds", 26),
        ("/kinds/1", 31),
        ("/stats/authors", 17),
        ("/stats/authors?period=month&compare=year", 18),
        ("/stats/author-volume?compare=previous", 26),
        ("/stats/replication?compare=previous", 26),
        // two documents, each with the days on which live ran, by which a month has a delay
        ("/stats/delay", 12),
        ("/stats/deletions?compare=previous", 20),
        ("/stats/zaps", 4),
        ("/stats/zaps?target_type=p", 8),
        // one of them asks whether an event of the list that has no place is being stored now
        ("/stats/cited", 10),
        ("/rank", 0),
        ("/stats/overlap", 21),
        ("/stats/arrival-spread", 10),
        ("/stats/spot-checks", 4),
        ("/stats/deletion-compliance", 7),
        // each document asks the levels of the periods: with no requests, or some without tags, it has no items
        ("/stats/no-holder-left", 12),
        ("/stats/selective-absence", 10),
        ("/stats/relay-reach", 4),
        ("/stats/relay-census", 6),
        ("/stats/relay-census?by=software", 3),
        // the document of the months, and that of the month of the answer, which the line to cite names
        ("/stats/one-group", 22),
        ("/stats/one-group?by=country", 21),
        // one of them is the months that the author has, so that the others open no other one
        (author.as_str(), 13),
        (document.as_str(), 9),
        (latest.as_str(), 4),
    ];
    let mark = "SELECT 'the next page'";
    for (door, _) in doors {
        db.clickhouse().query(mark).execute().await.unwrap();
        let answer = asked(addr, door, OPS).await;
        assert_eq!(answer.status, 200, "{door}: {}", answer.text());
    }
    let sent: Vec<(String, String)> = db
        .query_log(
            "SELECT query, arrayStringConcat(tables, ' ') FROM system.query_log WHERE type != 'QueryStart' AND current_database = ? \
             AND query_kind = 'Select' AND query NOT LIKE '%query_log%' \
             ORDER BY query_start_time_microseconds",
            doors.len() * 2,
        )
        .await;
    let of_doors: Vec<_> = sent
        .split(|(sql, _)| sql.starts_with(mark))
        .skip(1)
        .collect();
    let raw_of = |sent: &[(String, String)]| -> Vec<String> {
        let is_raw = |table: &str| RAW.iter().any(|raw| table.ends_with(&format!(".{raw}")));
        // the log names no table for a table function, and the marks of a table grow with its rows
        let raw = sent.iter().filter(|(sql, tables)| {
            sql.contains("mergeTreeIndex(") || tables.split(' ').any(is_raw)
        });
        raw.map(|(sql, _)| sql.clone()).collect()
    };
    let read: Vec<(usize, Vec<String>)> = of_doors
        .iter()
        .map(|sent| (sent.len(), raw_of(sent)))
        .collect();
    assert_eq!(read.len(), doors.len());
    let raw_at = |door: &str| -> &[String] {
        let at = doors.iter().position(|(d, _)| *d == door).unwrap();
        &read[at].1
    };
    let of_documents = [raw_at(&document), raw_at(&latest)].concat();
    assert!(!of_documents.is_empty());
    for (door, _) in doors.iter().filter(|(door, _)| !door.starts_with("/v1/")) {
        let raw = raw_at(door);
        let wanted = match *door {
            door if door == author => of_documents.len(),
            // the place of each event of the list by its id, whether one that has none is being stored now
            // (docs/spec/data.md#locators), and then the events by their whole keys
            "/stats/cited" => 3,
            _ => 0,
        };
        assert_eq!(raw.len(), wanted, "{door}: {raw:#?}");
    }
    // one assertion for every page, so that one run says all that send more
    let over = doors.iter().zip(&of_doors);
    let over = over.filter(|((_, most), sent)| sent.len() > *most);
    let over = over.map(|((door, most), sent)| {
        let sent: Vec<&str> = sent.iter().map(|(sql, _)| sql.as_str()).collect();
        format!("{door}: {} for {most}\n{}", sent.len(), sent.join("\n"))
    });
    let over: Vec<String> = over.collect();
    assert!(over.is_empty(), "{}", over.join("\n\n"));
}

// Property (`web::every_page_goes_on`): a page ends with two or three links to go on, also where it has nothing to show or
// where the request is wrong; each leads to a page that answers, and a link to a question has the words of its title. Source
// of truth: the pages that they lead to, over the same socket.
#[tokio::test]
async fn every_page_goes_on() {
    let db = world_with(&numbers()).await;
    collecting(&db).await;
    let addr = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
    let moved = get(addr, &format!("/authors/{AUTHOR}")).await;
    let author = moved.header("location").unwrap().to_owned();
    let event = format!("/events/{}", crate::recorded::id(3));
    let holders = format!("{event}?presence=served");
    let mut leads = std::collections::BTreeMap::new();
    for (path, status) in [
        ("/relays", 200),
        ("/relays?q=nowhere", 200),
        ("/relays/compare", 200),
        ("/relays/compare?r=wss://r1.example&r=wss://r2.example", 200),
        ("/map", 200),
        ("/relays/wss/r1.example", 200),
        ("/relays/wss/r1.example?view=sessions", 200),
        ("/events", 200),
        ("/events?kinds=x", 400),
        (event.as_str(), 200),
        (holders.as_str(), 200),
        (author.as_str(), 200),
        ("/kinds", 200),
        ("/kinds/1", 200),
        ("/stats", 200),
        ("/stats/events", 200),
        ("/coverage", 200),
        ("/rank", 200),
        ("/about", 200),
    ] {
        let answer = asked(addr, path, OPS).await;
        assert_eq!(answer.status, status, "{path}: {}", answer.text());
        let page = tags(answer.text());
        let links = within(&page, "related").iter();
        let links: Vec<(String, String)> = links
            .filter_map(|t| Some((t.get("href")?.to_owned(), t.text.trim().to_owned())))
            .filter(|(href, _)| !href.starts_with("#s-"))
            .collect();
        assert!((2..=3).contains(&links.len()), "{path}: {links:?}");
        leads.extend(links);
    }
    assert!(leads.len() > 15, "{leads:?}");
    for (href, words) in leads {
        let answer = asked(addr, &href, OPS).await;
        assert_eq!(answer.status, 200, "{href}: {}", answer.text());
        let page = tags(answer.text());
        let title = page.iter().find(|t| t.name == "h1").unwrap();
        let is_question = href.starts_with("/stats/");
        assert!(
            !is_question || title.text.trim() == words,
            "{href}: {words}"
        );
    }
}
