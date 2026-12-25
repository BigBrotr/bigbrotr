//! What a page asks of the record (docs/spec/web.md#speed), over a socket: the statements that ClickHouse logged.

use bigbrotr_serve::{http, web};

use crate::common::{OPS, app, asked, get, start};
use crate::first_day::collecting;
use crate::home::numbers;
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
// a row for each event; the page of an author reads them for the list of its latest events and for nothing else, as often
// as the document of that list; and no page sends more statements than its number here. Source of truth: the statements
// that ClickHouse logged for each page and for that document, with the tables that each of them read.
#[tokio::test]
async fn no_chart_reads_raw_events() {
    let db = world_with(&numbers()).await;
    collecting(&db).await;
    let pages = web::with_api(web::pages());
    let addr = start(app(&db).await, http::api(), pages).await;
    let moved = get(addr, &format!("/authors/{AUTHOR}")).await;
    let author = moved.header("location").unwrap().to_owned();
    let latest = format!("/v1/events?authors={AUTHOR}&limit=10");
    let doors = [
        ("/", 0),
        ("/coverage", 0),
        ("/map", 0),
        ("/status", 0),
        ("/status?last=month", 0),
        ("/status?last=all", 0),
        (author.as_str(), 0),
        (latest.as_str(), 0),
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
    let of_doors = sent.split(|(sql, _)| sql.starts_with(mark)).skip(1);
    let raw_of = |sent: &[(String, String)]| -> Vec<String> {
        let is_raw = |table: &str| RAW.iter().any(|raw| table.ends_with(&format!(".{raw}")));
        let raw = sent
            .iter()
            .filter(|(_, tables)| tables.split(' ').any(is_raw));
        raw.map(|(sql, _)| sql.clone()).collect()
    };
    let read: Vec<(usize, Vec<String>)> = of_doors.map(|sent| (sent.len(), raw_of(sent))).collect();
    assert_eq!(read.len(), doors.len());
    let (_, of_list) = read.last().unwrap();
    assert!(!of_list.is_empty());
    for ((door, _), (_, raw)) in doors.iter().zip(&read) {
        let list = if door.contains(AUTHOR) || *door == author {
            of_list.len()
        } else {
            0
        };
        assert_eq!(raw.len(), list, "{door}: {raw:#?}");
    }
    // one assertion for every page, so that one run says all the numbers
    let sent: Vec<(&str, usize)> = doors
        .iter()
        .zip(&read)
        .map(|((door, _), (n, _))| (*door, *n))
        .collect();
    let is_within = sent.iter().zip(&doors).all(|((_, n), (_, most))| n <= most);
    assert!(is_within, "{sent:?}");
}
