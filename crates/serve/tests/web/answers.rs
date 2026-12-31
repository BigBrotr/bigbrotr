//! The page of a question of `core::questions`: it shows the answer that the API gives to the same request, and says why
//! where there is no number. Over a socket.

use std::net::SocketAddr;

use bigbrotr_core::doc::thousands;
use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use crate::analytics::filled;
use crate::common::{OPS, asked};
use crate::markup::{tags, within};
use crate::questions::{count, has_cite, links, open, page, rows, words};
use crate::recorded::D;
use crate::world::ch;

const PAGE: &str = "/stats/arrival-spread";

fn number(row: &Value, name: &str) -> u64 {
    row[name].as_u64().unwrap()
}

/// `text` ends with the time `ms` as a person reads it: whole below 1 s, and never a larger one.
fn is_under(text: &str, ms: u64) -> bool {
    text.starts_with("under ") && (ms >= 1_000 || text == format!("under {ms} ms"))
}

// One year of made numbers for every case, because it costs most of the time of this file.
#[tokio::test]
async fn the_page_of_a_question() {
    let db = filled().await;
    let addr = open(&db).await;
    tokio::join!(
        a_page_shows_the_answer_of_its_request(addr),
        every_row_is_a_link_away(addr),
        a_wrong_value_stays_in_the_form(addr),
    );
    a_page_with_no_number_says_why(&db, addr).await;
}

/// The source of truth is the document of the same request over the same socket.
async fn a_page_shows_the_answer_of_its_request(addr: SocketAddr) {
    let page = page(addr, PAGE).await;
    let text = words(within(&page, "main"));
    let list = asked(addr, &format!("/v1{PAGE}?limit=25"), OPS).await.ok();
    let wanted = list["rows"].as_array().unwrap();

    let first = &wanted[0];
    let events = thousands(number(first, "events"));
    let said = format!("for half of the {events} events of kind {}", first["kind"]);
    assert!(text.contains(&said), "{said}: {text}");
    assert!(
        text.contains(
            "Counted at the end of 2026-12-09 (UTC): the events that came first up to 2026-12-01."
        ),
        "{text}"
    );
    assert!(has_cite(&page, list["cite"].as_str().unwrap()), "{text}");

    let seen = rows(&page, "rows");
    assert_eq!(seen.len(), wanted.len());
    for (row, wanted) in seen.iter().zip(wanted) {
        assert!(
            row[1].starts_with(&format!("kind {}", wanted["kind"])),
            "{row:?}"
        );
        assert_eq!(row[3], count(&wanted["events"]));
        assert!(
            is_under(&row[4], number(wanted, "half_under_ms")),
            "{row:?}: {wanted}"
        );
        assert!(
            is_under(&row[5], number(wanted, "most_under_ms")),
            "{row:?}: {wanted}"
        );
    }

    // The picture is of the month and the kind of that first row, from the fewest relays to the most.
    let of_kind = format!("/v1{PAGE}?limit=500&kinds={}", first["kind"]);
    let of_kind = asked(addr, &of_kind, OPS).await.ok();
    let of_kind = of_kind["rows"].as_array().unwrap();
    let mut lines: Vec<&Value> = of_kind
        .iter()
        .filter(|row| row["month"] == first["month"])
        .collect();
    lines.sort_by_key(|row| number(row, "relays_from"));
    let drawn = rows(&page, "nums-within");
    let names: Vec<&str> = drawn.iter().map(|row| &*row[0]).collect();
    let relays = [
        "2 relays",
        "3 to 4 relays",
        "5 to 9 relays",
        "10 to 19 relays",
        "20 to 49 relays",
        "50 or more relays",
    ];
    assert_eq!(names, relays);
    for (row, line) in drawn.iter().zip(&lines) {
        assert_eq!(row[1], count(&line["events"]));
        assert!(
            is_under(&row[2], number(line, "half_under_ms")),
            "{row:?}: {line}"
        );
    }

    // Every month of the year that has a number, the newest first; its first one has the times of the picture.
    let months = rows(&page, "months");
    assert_eq!((months.len(), &*months[0][0]), (11, "November 2026"));
    let halves: Vec<&String> = drawn.iter().map(|row| &row[2]).collect();
    assert_eq!(months[0][1..].iter().collect::<Vec<_>>(), halves);
}

/// Whatever a page has room for, its links lead to every row: page after page, and in one file.
async fn every_row_is_a_link_away(addr: SocketAddr) {
    let first = page(addr, &format!("{PAGE}?limit=100&since=all")).await;
    let file = links(within(&first, "cite"))
        .into_iter()
        .find(|href| href.contains("format=csv"));
    let file = asked(addr, file.unwrap(), OPS).await;
    assert_eq!(file.status, 200);
    let lines = file.text().lines().skip(1);
    let events: Vec<String> = lines
        .map(|line| line.split(',').nth(3).unwrap().to_owned())
        .collect();

    let (mut walked, mut page_) = (Vec::new(), first);
    loop {
        walked.extend(
            rows(&page_, "rows")
                .into_iter()
                .map(|row| row[3].replace(',', "")),
        );
        let next = links(within(&page_, "rows"))
            .into_iter()
            .find(|href| href.contains("cursor="));
        let next = next.filter(|_| words(within(&page_, "rows")).contains("Next page"));
        let Some(next) = next.map(str::to_owned) else {
            break;
        };
        page_ = page(addr, &next).await;
    }
    assert!(events.len() > 100, "{}", events.len());
    assert_eq!(walked, events);
}

/// The form keeps what was written, and a link leads out of it.
async fn a_wrong_value_stays_in_the_form(addr: SocketAddr) {
    for (query, wanted) in [
        ("kinds=a", "is no kind from 0 to 65535"),
        ("format=csv", "a page is no file"),
        (
            "relay=wss://r1.example",
            "there is no such parameter: arrival-spread takes since,",
        ),
        ("as_of=2027-01-01", "the numbers go to 2026-12-09"),
        ("cursor=20796-5-0", "all was counted again since"),
    ] {
        let answer = asked(addr, &format!("{PAGE}?{query}"), OPS).await;
        let text = words(&tags(answer.text()));
        assert_eq!(answer.status, 400, "{query}: {text}");
        assert!(
            text.contains(wanted) && text.contains("The same page without"),
            "{query}: {text}"
        );
    }
}

/// Writes into the database, so nothing else reads it meanwhile.
async fn a_page_with_no_number_says_why(db: &TempDb, addr: SocketAddr) {
    let text = words(&page(addr, &format!("{PAGE}?kinds=9")).await);
    assert!(
        text.contains("No number here") && text.contains("There is no such event."),
        "{text}"
    );

    // From August on nobody wrote down which relay had an event.
    let since = "INSERT INTO config_log (at, provenance, levels, since) VALUES ('2026-08-01 00:00:00', 'off', '{\"default\":\"full\"}', 0)";
    ch(db, since).await;
    let addr = open(db).await;
    let lost = page(addr, PAGE).await;
    let text = words(within(&lost, "main"));
    assert!(
        text.contains("did not write down which relays had all of the events of 2026-08"),
        "{text}"
    );
    let seen = rows(&lost, "rows");
    assert!(
        seen.iter().all(|row| !row[0].starts_with("November")),
        "{seen:?}"
    );

    // The first week of an installation: no count can bring a number before an event had its 7 days.
    for sql in [
        "TRUNCATE TABLE config_log".to_owned(),
        format!(
            "INSERT INTO config_log (at, provenance, levels, since) VALUES (toDateTime(toDate({D} - 1)), 'all', '{{\"default\":\"full\"}}', 0)"
        ),
        "TRUNCATE TABLE arrival_spread".to_owned(),
    ] {
        ch(db, &sql).await;
    }
    let text = words(&page(open(db).await, PAGE).await);
    let wanted = "Not counted yet: the first numbers come after the end of 2026-12-16 (UTC).";
    assert!(text.contains(wanted), "{text}");
}
