//! The home and the universal box (docs/spec/web.md#home), over a socket.

use std::time::SystemTime;

use bigbrotr_serve::{http, web};
use serde_json::Value;

use crate::common::{OPS, app, asked, get, start};
use crate::markup::{Tag, said, tags, within};
use crate::recorded::{AUTHOR, D, id, world_with};
use crate::world::ch;

/// The words of `tags` with one space where the page has any.
fn words(tags: &[Tag]) -> String {
    said(tags).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `1301` as a page writes it.
fn count(n: &Value) -> String {
    bigbrotr_core::doc::thousands(n.as_u64().unwrap())
}

/// An event of the author whose id is the key of the author: 64 hex characters that are two things.
fn both() -> String {
    format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES \
         (1, unhex('{AUTHOR}'), 1795874591, unhex('{AUTHOR}'), unhex(repeat('00', 64)), [], 'two things', 10, 'full', {D})"
    )
}

/// A value that the job of the day `D` showed, with the coverage of its month.
fn shown(name: &str, start: &str, value: u32) -> String {
    format!(
        "INSERT INTO headline_log VALUES ({D}, '{name}', '{start}', {value}, 2, 2, 0, now64(3))"
    )
}

/// The headline numbers of a record with complete days: two months, and three days with one of them missing.
pub(crate) fn numbers() -> Vec<String> {
    let rows = [
        ("events_month", "2026-10-01", 8),
        ("authors_month", "2026-10-01", 5),
        ("authors_month", "2026-11-01", 4),
        ("events_day", "2026-12-07", 5_300),
        ("events_day", "2026-12-09", 7_900),
        ("relays_answered", "2026-12-08", 3),
        ("relays_answered", "2026-12-09", 2),
        // a span ends with its first day
        ("events_day", "2026-11-09", 999),
    ];
    rows.map(|(name, start, value)| shown(name, start, value))
        .into()
}

// Property: the home shows each headline number as soon as the log has it, whatever other table of the day goes on: the
// events of the month and no keys, then both. Source of truth: the rows written here, docs/spec/web.md#home.
#[tokio::test]
async fn a_number_waits_for_no_other_one() {
    let first = shown("events_month", "2026-11-01", 11);
    let db = world_with(&[first]).await;
    let addr = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
    let home = async || words(&tags(asked(addr, "/", OPS).await.text()));
    let page = home().await;
    in_order(
        &page,
        &["Events seen, November 2026".to_owned(), "11".to_owned()],
    );
    assert!(!page.contains("Keys that signed an event"), "{page}");
    ch(&db, &shown("authors_month", "2026-11-01", 4)).await;
    in_order(
        &home().await,
        &[
            "Keys that signed an event, November 2026".to_owned(),
            "4".to_owned(),
        ],
    );
}

// Property: while the job of a day goes on, the page says which of its numbers are still those of the day before, and
// says it no more once they are counted. Source of truth: the rows written here, docs/spec/web.md#home.
#[tokio::test]
async fn a_number_of_the_day_before_is_named() {
    let of = |day: u16, name: &str| {
        shown(name, "2026-11-01", 4).replace(&format!("({D}, "), &format!("({day}, "))
    };
    let mark = |names: &str| {
        format!(
            "DELETE FROM job WHERE name = 'headline'; INSERT INTO job (name, state, checkpoint) \
             VALUES ('headline', 'done', '{{\"day\": {D}, \"written\": [{names}]}}')"
        )
    };
    let rows = [of(D - 1, "authors_month"), of(D, "events_month")];
    let db = world_with(&rows).await;
    let run = async |sql: String| db.postgres().batch_execute(&sql).await.unwrap();
    run(mark("\"events_month\"")).await;
    let addr = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
    let home = async || words(&tags(asked(addr, "/", OPS).await.text()));
    let page = home().await;
    assert!(page.contains("complete to 2026-12-09."), "{page}");
    let to_come = "Not counted up to 9 December 2026 yet: the keys.";
    assert!(page.contains(to_come), "{page}");
    ch(&db, &of(D, "authors_month")).await;
    run(mark("\"events_month\", \"authors_month\"")).await;
    let page = home().await;
    assert!(page.contains("complete to 2026-12-09."), "{page}");
    assert!(!page.contains("Not counted up to"), "{page}");
}

/// `words` stand in the order of the page, each behind the one before.
fn in_order(text: &str, words: &[String]) {
    let mut from = 0;
    for wanted in words {
        let at = text[from..].find(wanted.as_str());
        from += at.unwrap_or_else(|| panic!("{wanted}, after {from}: {text}")) + wanted.len();
    }
}

// Property (`web::home_numbers_are_fields`): each headline number, its change, its periods and the families are fields of
// the documents that the page names, for the last month whose every day is complete; a day with no value is a gap; and the
// page has the order of docs/spec/web.md#home. Source of truth: the documents of the API that the page names, over the
// same socket, and the rows written here.
#[tokio::test]
async fn home_numbers_are_fields() {
    let mut more = numbers();
    more.push(both());
    let db = world_with(&more).await;
    let health = "UPDATE relay SET health = CASE id WHEN 1 THEN 'up' WHEN 2 THEN 'up' WHEN 3 THEN 'down' ELSE health END";
    db.postgres().batch_execute(health).await.unwrap();
    db.census_measures(SystemTime::now()).await;
    // of the 18 relays the census has checked the three below
    let unchecked = "UPDATE relay SET health_until = NULL WHERE id > 3";
    db.postgres().batch_execute(unchecked).await.unwrap();
    let checked = "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, ip) \
         SELECT 'open', number, number, now64(3), 1, 1, 1, 'ok', \
                toIPv6(concat('::ffff:203.0.113.', toString(number))) FROM numbers(1, 3)";
    ch(&db, checked).await;
    let pages = web::with_api(web::pages());
    let addr = start(app(&db).await, http::api(), pages).await;
    let answer = asked(addr, "/", OPS).await;
    assert_eq!(answer.status, 200, "{}", answer.text());
    let page = tags(answer.text());
    let text = words(&page);

    let named = |start: &str| {
        let mut links = page.iter().filter_map(|tag| tag.get("href"));
        let found = links.find(|href| href.starts_with(start));
        found.unwrap_or_else(|| panic!("no {start}")).to_owned()
    };
    let months = named("/v1/stats/summary?name=events_month,authors_month");
    let days = named("/v1/stats/summary?name=events_day,relays_answered&since=2026-11-10");
    let families = named("/v1/stats/events?by=family&period=month&month=2026-11&sort=events");
    let months = asked(addr, &months, OPS).await.ok();
    let days = asked(addr, &days, OPS).await.ok();
    let families = asked(addr, &families, OPS).await.ok();
    let relays = asked(addr, "/v1/relays/count?by=health", OPS).await.ok();
    assert_eq!(months["complete_to"], "2026-12-09");
    let last = |doc: &Value, name: &str, start: &str| {
        let items = doc["items"].as_array().unwrap();
        let item = items
            .iter()
            .find(|i| i["name"] == name && i["start"] == start);
        count(&item.unwrap()["last"]["value"])
    };
    let health = |word: &str| {
        let items = relays["items"].as_array().unwrap();
        let item = items.iter().find(|item| item["value"] == word);
        item.map_or("0".to_owned(), |item| count(&item["relays"]))
    };
    let family = &families["items"][0];
    let (events, keys) = ("events_month", "authors_month");
    in_order(
        &text,
        &[
            "Events seen, November 2026".to_owned(),
            last(&months, events, "2026-11-01"),
            format!("up 2 on October ({})", last(&months, events, "2026-10-01")),
            "Keys that signed an event, November 2026".to_owned(),
            last(&months, keys, "2026-11-01"),
            format!("down 1 on October ({})", last(&months, keys, "2026-10-01")),
            "Relays up, now".to_owned(),
            health("up"),
            // the parts add up to the collected relays
            format!(
                "of {}, {} down, {} not checked yet or not sure",
                count(&relays["total"]),
                health("down"),
                health("unknown")
            ),
            // the record ends some time before the clock of the host
            "days behind: complete to 9 December 2026".to_owned(),
            "Events seen by day".to_owned(),
            "Events by family of kinds, November 2026".to_owned(),
            family["family"].as_str().unwrap().to_owned(),
            count(&family["events"]),
            "The numbers".to_owned(),
            "How it is counted".to_owned(),
            "complete to 2026-12-09".to_owned(),
            "Cite, download, query".to_owned(),
        ],
    );
    let rows = |id: &str| -> Vec<String> {
        let table = within(&page, id);
        let rows = said(table);
        rows.split_whitespace().map(str::to_owned).collect()
    };
    let by_day = rows("nums-events-day").join(" ");
    in_order(
        &by_day,
        &[
            "2026-12-07".to_owned(),
            last(&days, "events_day", "2026-12-07"),
            "2026-12-08".to_owned(),
            "not recorded".to_owned(),
            "2026-12-09".to_owned(),
            last(&days, "events_day", "2026-12-09"),
        ],
    );
    assert!(!by_day.contains("999"), "{by_day}");
    let answered = rows("nums-relays-answered").join(" ");
    assert!(
        answered.contains("2026-12-083") && answered.contains("2026-12-092"),
        "{answered}"
    );

    // a month that few relays gave stands with its value and no change
    let low = format!(
        "INSERT INTO headline_log VALUES ({D}, 'events_month', '2026-10-01', 8, 1, 2, 1, now64(3) + INTERVAL 1 SECOND)"
    );
    ch(&db, &low).await;
    let again = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
    let text = words(&tags(asked(again, "/", OPS).await.text()));
    assert!(text.contains("October: 8, low coverage"), "{text}");

    // the box: a text that is two things gives the choice, and each of them alone its page
    let choice = get(addr, &format!("/go?q={AUTHOR}")).await;
    assert_eq!(choice.status, 200, "{}", choice.text());
    let choice = tags(choice.text());
    let links: Vec<&str> = choice.iter().filter_map(|tag| tag.get("href")).collect();
    let npub = links
        .iter()
        .find(|href| href.starts_with("/authors/npub1"))
        .unwrap();
    assert!(
        links.contains(&format!("/events/{AUTHOR}").as_str()),
        "{links:?}"
    );
    let to = get(
        addr,
        &format!("/go?q={}", npub.trim_start_matches("/authors/")),
    )
    .await;
    assert_eq!((to.status, to.header("location")), (303, Some(*npub)));
    let event = id(1);
    let to = get(addr, &format!("/go?q={event}")).await;
    let target = format!("/events/{event}");
    assert_eq!(
        (to.status, to.header("location")),
        (303, Some(target.as_str()))
    );
    let to = get(addr, "/go?q=WSS://R1.example/").await;
    assert_eq!(
        (to.status, to.header("location")),
        (303, Some("/relays/wss/r1.example"))
    );
}

// Property: a block whose read fails has its notice, and the rest of the page is there; the headline numbers are the
// answer of the page. Source of truth: docs/spec/web.md#speed, "A block whose read fails"; tables of this test's own
// database that are not there.
#[tokio::test]
async fn a_block_fails_alone() {
    let db = world_with(&numbers()).await;
    let addr = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
    ch(&db, "DROP TABLE kind_day").await;
    let page = asked(addr, "/", OPS).await;
    assert_eq!(page.status, 200, "{}", page.text());
    let page = tags(page.text());
    in_order(
        &words(&page),
        &[
            "Events seen, November 2026".to_owned(),
            "The events of each family could not be read this time.".to_owned(),
            "Events seen by day".to_owned(),
        ],
    );
    ch(&db, "DROP TABLE headline_log").await;
    let page = asked(addr, "/", OPS).await;
    assert!(page.status >= 500, "{}", page.status);
}

// Property: the events by hour stay until the first closed day has its events, which the job counts some steps after the
// day of the first table, so at no moment the home has neither, nor both. Source of truth: docs/spec/web.md#first-day, and
// the rows written here.
#[tokio::test]
async fn the_hours_stay_until_a_day_has_its_events() {
    crate::first_day::in_one_hour(the_hours_stay).await;
}

async fn the_hours_stay() {
    let db = world_with(&[]).await;
    ch(&db, "TRUNCATE TABLE headline_log").await;
    crate::first_day::collecting(&db).await;
    let seen = "INSERT INTO seen (lane, events, relays, since, ins, events_ins, events_before) \
                VALUES ('live', 40, '{1}', $1, 1, 40, 0)";
    let now = SystemTime::now();
    db.postgres().execute(seen, &[&now]).await.unwrap();
    crate::first_day::hour(&db, 0, None).await;
    let has = async || {
        // a serve of its own: one keeps the answers of a closed day
        let addr = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
        let page = tags(asked(addr, "/", OPS).await.text());
        let there = |id: &str| page.iter().any(|tag| tag.get("id") == Some(id));
        (there("nums-events"), there("nums-events-day"))
    };
    assert_eq!(has().await, (true, false));
    ch(&db, &shown("events_day", "2026-12-09", 40)).await;
    assert_eq!(has().await, (false, true));
}

// Property (`web::a_day_that_is_not_counted_is_said`): the chart of the days says under it that the last day of the numbers is
// not counted yet, as long as it is not, and nothing after. Source of truth: the rows written here, whose table of the day `D`
// is complete, and docs/spec/web.md#home.
#[tokio::test]
async fn a_day_that_is_not_counted_is_said() {
    let db = world_with(&[]).await;
    let days = async || {
        let addr = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
        let page = tags(asked(addr, "/", OPS).await.text());
        words(within(&page, "days"))
    };
    let line = "The events of 9 December 2026 are not counted here yet.";
    ch(&db, &shown("events_day", "2026-12-08", 40)).await;
    let text = days().await;
    assert!(text.contains(line), "{text}");
    ch(&db, &shown("events_day", "2026-12-09", 40)).await;
    let text = days().await;
    assert!(
        text.contains("40") && !text.contains("not counted"),
        "{text}"
    );
}

// Property (`web::home_change_lines`, `web::home_change_low_coverage`): the line under a headline number is its change on the
// month before with the value of that month, both fields of the document; where one of the two months has low coverage the
// value of the month before stands alone with the reason, and no percent. Source of truth: the rows written here and the
// document over the same socket.
#[tokio::test]
async fn home_change_lines() {
    let db = world_with(&[]).await;
    for (name, start, value) in [
        ("events_month", "2026-10-01", 56_000_000),
        ("events_month", "2026-11-01", 58_240_000),
        ("authors_month", "2026-10-01", 400_000),
        ("authors_month", "2026-11-01", 392_000),
    ] {
        ch(&db, &shown(name, start, value)).await;
    }
    let lines = async || {
        let addr = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
        let doc = "/v1/stats/summary?name=events_month,authors_month";
        let doc = asked(addr, doc, OPS).await.ok();
        let page = tags(asked(addr, "/", OPS).await.text());
        (doc, words(&page))
    };
    let (doc, text) = lines().await;
    let items = doc["items"].as_array().unwrap();
    let is_newest = |item: &&Value| item["start"] == "2026-11-01";
    let changes: Vec<f64> = items
        .iter()
        .filter(is_newest)
        .map(|item| item["change"].as_f64().unwrap())
        .collect();
    let is_near = |(a, b): (&f64, f64)| (a - b).abs() < 1e-9;
    assert!(
        changes.len() == 2 && changes.iter().zip([0.04, -0.02]).all(is_near),
        "{doc}"
    );
    for wanted in [
        "58.2 M",
        "up 4.0 % on October (56.0 M)",
        "392.0 k",
        "down 2.0 % on October (400.0 k)",
    ] {
        assert!(
            text.replace('\u{a0}', " ").contains(wanted),
            "{wanted}: {text}"
        );
    }

    let low = format!(
        "INSERT INTO headline_log VALUES ({D}, 'events_month', '2026-10-01', 56000000, 1, 2, 1, now64(3) + INTERVAL 1 SECOND)"
    );
    ch(&db, &low).await;
    let (_, text) = lines().await;
    let line = "October: 56,000,000, low coverage";
    assert!(
        text.contains(line) && !text.contains("on October (56.0"),
        "{text}"
    );
    // what the mark means stands once, and is what the other pages say
    let means = "Low coverage: under 80 % of the collected relays gave the month";
    assert_eq!(text.matches(means).count(), 1, "{text}");
    assert_eq!(text.matches("Low coverage: ").count(), 1, "{text}");
}

// Property (`web::home_what_changed`): the sentences are those of the list of the document, in its order, six at most, each
// with both values and one link to the page of the number; with no change there is no block. Source of truth: `changes` of the
// document over the same socket, and docs/spec/web.md#home.
#[tokio::test]
async fn home_what_changed() {
    let db = crate::questions::a_year().await;
    // a day that counts more than nine days ago, and a month that fewer relays gave than the one before it
    for more in [
        format!(
            "INSERT INTO headline_log VALUES ({D} - 9, 'events_day', '2026-11-28', 1000, 17, 18, 0, now64(3)), \
             ({D}, 'events_day', '2026-11-28', 2000, 17, 18, 0, now64(3))"
        ),
        format!(
            "INSERT INTO headline_log SELECT insert_day, name, start, value, 10, 18, 1, at + INTERVAL 1 SECOND \
             FROM headline_log WHERE insert_day = toDate({D}) AND start = '2026-11-01'"
        ),
    ] {
        ch(&db, &more).await;
    }
    let addr = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
    let page = tags(asked(addr, "/", OPS).await.text());
    let doc = "/v1/stats/summary?name=events_month,authors_month";
    let doc = asked(addr, doc, OPS).await.ok();
    let changes: Vec<&Value> = doc["changes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|change| {
            let shown = ["events_month", "authors_month", "events_day"];
            change["what"] == "coverage_fell" || shown.iter().any(|name| change["name"] == *name)
        })
        .take(6)
        .collect();
    assert!(changes.len() > 1, "{doc}");
    let links = [
        "/coverage?month=2026-11",
        "/stats/events?until=2026-11-28",
        "/stats/authors?period=month&until=2026-10",
    ];
    for href in links {
        assert!(
            page.iter().any(|tag| tag.get("href") == Some(href)),
            "{href}: {doc}"
        );
    }
    let list = within(&page, "changes");
    let told: Vec<&[Tag]> = list.split(|tag| tag.name == "li").skip(1).collect();
    assert_eq!(told.len(), changes.len());
    for (told, change) in told.iter().zip(changes) {
        let text = words(told);
        for value in ["before", "last"] {
            let value = change[value]["value"].as_f64().unwrap();
            let value = match change["what"].as_str() {
                Some("coverage_fell") => format!("{:.1} %", value * 100.0),
                _ => bigbrotr_core::doc::thousands(format!("{value:.0}").parse().unwrap()),
            };
            assert!(text.contains(&value), "{value}: {text}: {change}");
        }
        let links: Vec<&str> = told.iter().filter_map(|tag| tag.get("href")).collect();
        assert_eq!(links.len(), 1, "{text}");
        assert_eq!(asked(addr, links[0], OPS).await.status, 200, "{}", links[0]);
    }

    let calm = world_with(&numbers()).await;
    let addr = start(app(&calm).await, http::api(), web::with_api(web::pages())).await;
    let page = tags(asked(addr, "/", OPS).await.text());
    assert!(!page.iter().any(|tag| tag.get("id") == Some("changes")));
}
