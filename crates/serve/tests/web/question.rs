//! The page of a statistics question (docs/spec/web.md#stats-page), over a socket.

use bigbrotr_serve::{http, web};
use serde_json::Value;

use crate::common::{OPS, app, asked, get, start};
use crate::markup::{Tag, said, tags, within};
use crate::recorded::{D, world_with};
use crate::world::ch;

/// The events of three months: 20,730 is 2026-10-04, 20,790 is 2026-12-03.
fn months() -> Vec<String> {
    vec![format!(
        "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) VALUES \
         (20730, 1, {D}, 7, 70, 0), (20731, 7, {D}, 5, 5, 0), (20790, 1, {D}, 1301, 60, 0), ({D}, 7, {D}, 2, 2, 0)"
    )]
}

fn words(tags: &[Tag]) -> String {
    said(tags).split_whitespace().collect::<Vec<_>>().join(" ")
}

fn links(page: &[Tag]) -> Vec<&str> {
    page.iter().filter_map(|tag| tag.get("href")).collect()
}

fn count(n: &Value) -> String {
    bigbrotr_core::doc::thousands(n.as_u64().unwrap())
}

/// The cells of the rows of the table in the element `id`.
fn rows(page: &[Tag], id: &str) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    for tag in within(page, id) {
        match tag.name.as_str() {
            "tr" => rows.push(Vec::new()),
            "td" => rows.last_mut().unwrap().push(tag.text.clone()),
            _ => rows
                .last_mut()
                .and_then(|row| row.last_mut())
                .into_iter()
                .for_each(|cell| cell.push_str(&tag.text)),
        }
    }
    rows.retain(|row| !row.is_empty());
    rows
}

// Property (`web::a_question_has_one_form`): a question page has its parts in the one order: the question with what it
// means, the answer, what can be changed, one chart, of how many relays it is, what it is made of, the closed parts. Its
// numbers are those of the documents that it names, a month with low coverage says so on the chart and in the table, the
// running month is no closed one, and its cite line is the field of the document. Source of truth: the documents of the
// API, over the same socket, and docs/spec/web.md#stats-page.
#[tokio::test]
async fn a_question_has_one_form() {
    let db = world_with(&months()).await;
    let addr = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
    let at = "/stats/events?period=month&since=2026-10";
    let answer = asked(addr, at, OPS).await;
    assert_eq!(answer.status, 200, "{}", answer.text());
    let html = answer.text();
    let page = tags(html);
    let of = |start: &str| {
        let links = links(&page);
        let link = links
            .iter()
            .find(|href| href.starts_with(start) && !href.contains("format="));
        (*link.unwrap_or_else(|| panic!("no {start}: {links:?}"))).to_owned()
    };
    let over_time = of("/v1/stats/events?since=2026-10&by=all&period=month&limit=400");
    let month = of("/v1/stats/events?month=2026-11&by=all&period=month&compare=previous");
    let families = of("/v1/stats/events?month=2026-11&by=family&period=month&sort=events");
    // each document is a file too
    let named = links(&page);
    for document in [&over_time, &month, &families] {
        let csv = format!("{document}&format=csv");
        assert!(named.contains(&&*csv), "{csv}: {named:?}");
        let file = asked(addr, &csv, OPS).await;
        assert_eq!(file.header("content-type"), Some("text/csv; charset=utf-8"));
    }
    let over_time = asked(addr, &over_time, OPS).await.ok();
    let month = asked(addr, &month, OPS).await.ok();
    let families = asked(addr, &families, OPS).await.ok();

    let text = words(&page);
    let item = &month["items"][0];
    let last = over_time["items"].as_array().unwrap().last().unwrap();
    let mut from = 0;
    for wanted in [
        "Statistics › What is published".to_owned(),
        month["meaning"].as_str().unwrap().to_owned(),
        format!("{} events seen in November 2026", count(&item["events"])),
        format!("{} in December 2026 so far", count(&last["events"])),
        "3 months12 monthsall".to_owned(),
        "by dayby month".to_owned(),
        "Other dates and filters".to_owned(),
        "collected relays covered November 2026".to_owned(),
        "What they were, November 2026".to_owned(),
        families["items"][0]["family"].as_str().unwrap().to_owned(),
        "The numbers".to_owned(),
        "How it is counted".to_owned(),
        "complete to 2026-12-09".to_owned(),
        "Cite, download, query".to_owned(),
        over_time["cite"].as_str().unwrap().to_owned(),
    ] {
        let at = text[from..].find(&wanted);
        from += at.unwrap_or_else(|| panic!("{wanted}, after {from}: {text}")) + wanted.len();
    }

    // the block of the question among the methods
    let method = over_time["links"]["methods"].as_str().unwrap();
    assert!(links(&page).contains(&method), "{method}");
    let low = |start: &str| {
        let months = over_time["coverage"].as_array().unwrap();
        let of = months
            .iter()
            .find(|m| Some(m["month"].as_str().unwrap()) == start.get(..7));
        of.is_some_and(|m| m["low_coverage"] == true)
    };
    let items = over_time["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert!(items.iter().any(|i| low(i["start"].as_str().unwrap())));
    let wanted: Vec<Vec<String>> = items
        .iter()
        .map(|item| {
            let start = item["start"].as_str().unwrap();
            let note = match start {
                "2026-12-01" if low(start) => "so far, low coverage",
                "2026-12-01" => "so far",
                start if low(start) => "low coverage",
                _ => "",
            };
            vec![
                start[..7].to_owned(),
                count(&item["events"]),
                note.to_owned(),
            ]
        })
        .collect();
    assert_eq!(rows(&page, "nums-over-time"), wanted);
    let chart = words(within(&page, "over-time"));
    assert!(
        chart.contains("low coverage") && chart.contains("so far"),
        "{chart}"
    );

    // the address of the same numbers gives the same table
    let later = links(&page)
        .into_iter()
        .find(|href| href.starts_with("/stats/events") && href.contains("as_of=2026-12-09"));
    let later = asked(addr, later.unwrap(), OPS).await;
    assert_eq!(rows(&tags(later.text()), "nums-over-time"), wanted);
    assert!(words(&tags(later.text())).contains("as counted on 9 December 2026"));

    // with no start the page has the periods of the document, and so has the link to these numbers
    for period in ["day", "month"] {
        let at = format!("/stats/events?period={period}");
        let page = tags(asked(addr, &at, OPS).await.text());
        let doc = asked(addr, &format!("/v1{at}&by=all"), OPS).await.ok();
        let items = doc["items"].as_array().unwrap();
        let wanted: Vec<String> = items.iter().map(|item| count(&item["events"])).collect();
        let kept = links(&page).into_iter();
        let mut kept = kept.filter(|href| href.contains("as_of=2026-12-09"));
        let kept = tags(asked(addr, kept.next().unwrap(), OPS).await.text());
        for page in [&page, &kept] {
            let mut seen = rows(page, "nums-over-time");
            seen.retain(|row| !row[1].contains("no event seen"));
            let seen: Vec<String> = seen.into_iter().map(|row| row[1].clone()).collect();
            assert_eq!(seen, wanted, "{at}");
        }
    }
}

// Property (`web::a_question_changes_by_links`): each choice and each part of the answer is a page of the same question,
// a filter goes on with it, and the statement of the page gives its columns. Source of truth: the documents of the API
// with the same parameters, and the rows written here.
#[tokio::test]
async fn a_question_changes_by_links() {
    let db = world_with(&months()).await;
    let addr = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
    let door = "/stats/events?period=month&since=2026-10&family=reaction";
    let page = asked(addr, door, OPS).await;
    let page = tags(page.text());
    let wanted = [
        ["2026-10", "5", ""],
        ["2026-11", "", ""],
        ["2026-12", "2", "so far, low coverage"],
    ];
    let read = rows(&page, "nums-over-time");
    assert_eq!(read[0][..2], wanted[0][..2]);
    assert!(read[1][1].contains("no event seen"), "{read:?}");
    assert_eq!(read[2], wanted[2]);
    // one kind is no list of parts, and no answer stands in the place of a month with no event
    let text = words(&page);
    assert!(!text.contains("What they were"), "{text}");
    assert!(text.contains("every kindthe family reaction"), "{text}");
    let sql = within(&page, "cite")
        .iter()
        .find(|tag| tag.name == "pre")
        .unwrap();
    let sql = sql.text.replace("bb.", &format!("{}.bb_", db.name()));
    let sums = format!("SELECT groupArray(events) FROM ({sql})");
    let sums: Vec<u64> = db.clickhouse().query(&sums).fetch_one().await.unwrap();
    assert_eq!(sums, [5, 2]);
    let mut seen = 0;
    for href in links(&page) {
        if href.starts_with("/stats/events") && !href.contains("as_of") {
            let answer = asked(addr, href, OPS).await;
            assert_eq!(answer.status, 200, "{href}: {}", answer.text());
            assert!(
                href.contains("family=reaction") || !href.contains("family"),
                "{href}"
            );
            seen += 1;
        }
    }
    assert!(seen >= 6, "{seen}");

    // twelve months are one choice by day and by month, also where the address names their start
    let mut at = "/stats/events".to_owned();
    for (choice, marked) in [
        ("12 months", ["12 months", "by day"]),
        ("by month", ["12 months", "by month"]),
        ("by day", ["12 months", "by day"]),
    ] {
        let page = tags(asked(addr, &at, OPS).await.text());
        let link = page
            .iter()
            .find(|tag| tag.name == "a" && tag.text == choice);
        link.unwrap().get("href").unwrap().clone_into(&mut at);
        let page = tags(asked(addr, &at, OPS).await.text());
        let here = within(&page, "over-time").iter();
        let here = here.filter(|tag| tag.get("aria-current").is_some());
        let here: Vec<&str> = here.map(|tag| tag.text.as_str()).collect();
        // the period and the columns; the third choice is what they stand against
        assert_eq!(here[..2], marked, "{at}");
        let form = page.iter().find(|tag| tag.is("filters")).unwrap();
        assert!(form.get("open").is_none(), "{at}");
    }
}

// Property (`web::a_question_keeps_its_form`): a form sends its empty fields, and the address has none of them; a value
// that cannot be read is named beside the form, which keeps it, with the status of the document; and no value of the
// request is markup on the page. Source of truth: the answers of the API to the same parameters.
#[tokio::test]
async fn a_question_keeps_its_form() {
    let db = world_with(&months()).await;
    let addr = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
    let sent = "/stats/events?since=2026-10&until=&month=&kinds=1%2C+7&as_of=&period=month";
    let to = asked(addr, sent, OPS).await;
    let clean = "/stats/events?since=2026-10&kinds=1,7&period=month";
    assert_eq!((to.status, to.header("location")), (303, Some(clean)));
    for wrong in [
        "since=2026-13",
        "since=2026-12&until=2026-10",
        "kinds=x%3Cb%3E",
        "kinds=1&family=note",
        "period=week",
        "nothing=1",
        "as_of=2026-12-31",
    ] {
        let page = asked(addr, &format!("/stats/events?{wrong}"), OPS).await;
        let api = asked(addr, &format!("/v1/stats/events?by=kind&{wrong}"), OPS).await;
        assert_eq!(page.status, api.status, "{wrong}: {}", page.text());
        if api.status == 400 {
            let page = tags(page.text());
            let text = words(&page);
            assert!(text.contains("cannot be read"), "{wrong}: {text}");
            let form = page.iter().find(|tag| tag.is("filters")).unwrap();
            assert!(form.get("open").is_some(), "{wrong}: {text}");
            // no link of the choices goes back to the same refusal
            let links = within(&page, "over-time").iter();
            let links: Vec<&str> = links.filter_map(|tag| tag.get("href")).collect();
            assert!(links.len() >= 5, "{wrong}: {links:?}");
            for link in links {
                let out = asked(addr, link, OPS).await;
                assert_eq!(out.status, 200, "{wrong}: {link}: {}", out.text());
            }
        }
        assert!(!page.text().contains("x<b>"), "{wrong}");
    }
    let page = asked(addr, "/stats/events?since=2026-13&kinds=7", OPS).await;
    let page = tags(page.text());
    let value = |name: &str| {
        let field = page
            .iter()
            .find(|tag| tag.name == "input" && tag.get("name") == Some(name));
        field.unwrap().get("value").unwrap().to_owned()
    };
    assert_eq!(
        (value("since"), value("kinds")),
        ("2026-13".to_owned(), "7".to_owned())
    );
}

// Property (`web::a_long_filter_stands_in_the_form`): the form has a filter of hundreds of kinds and the period as fields,
// and sends the same question; one link leads out of the filter; the document of the chart is linked, and it is the filter
// that was asked. Source of truth: the 300 kinds written here, and `docs/spec/web.md#stats-page`.
#[tokio::test]
async fn a_long_filter_stands_in_the_form() {
    let db = world_with(&months()).await;
    let addr = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
    let kinds: Vec<String> = (1..=300).map(|kind: u16| kind.to_string()).collect();
    let kinds = kinds.join(",");
    let asked_for = format!("/stats/events?period=month&kinds={kinds}");
    let page = asked(addr, &asked_for, OPS).await;
    let page = tags(page.text());
    let form = page.iter().find(|tag| tag.is("filters")).unwrap();
    assert!(form.get("open").is_some());
    let sent: Vec<String> = page
        .iter()
        .filter(|tag| tag.name == "input" && tag.get("name").is_some_and(|name| name != "q"))
        .map(|tag| {
            let value = tag.get("value").unwrap_or_default();
            format!("{}={}", tag.get("name").unwrap(), value.replace(", ", ","))
        })
        .collect();
    assert!(sent.contains(&"period=month".to_owned()), "{sent:?}");
    let to = asked(addr, &format!("/stats/events?{}", sent.join("&")), OPS).await;
    assert_eq!(to.status, 303);
    let to = asked(addr, to.header("location").unwrap(), OPS).await;
    let numbers = |page: &[Tag]| rows(page, "nums-over-time");
    assert_eq!(numbers(&tags(to.text())), numbers(&page));
    let links = links(&page);
    assert!(links.contains(&"/stats/events?period=month"), "{links:?}");
    let of_filter: Vec<&&str> = links.iter().filter(|link| link.contains(&kinds)).collect();
    // the document, its file and the page as it is cited
    assert_eq!(of_filter.len(), 3, "{of_filter:?}");
    let document = of_filter
        .iter()
        .find(|link| link.starts_with("/v1/"))
        .unwrap();
    let document = asked(addr, document, OPS).await.ok();
    let items = document["items"].as_array().unwrap();
    assert!(items.len() > 1, "{items:?}");
    for item in items {
        let events = count(&item["events"]);
        let rows = numbers(&page);
        assert!(rows.iter().any(|row| row[1] == events), "{item}: {rows:?}");
    }
    // the words of a long link are the start of its address
    let long = |tag: &Tag| tag.get("href").is_some_and(|href| href.contains(&kinds));
    for (k, _) in page.iter().enumerate().filter(|(_, tag)| long(tag)) {
        let shown = words(&page[k..k + 2]);
        assert!(shown.ends_with('…') && shown.len() < 200, "{shown}");
    }
}

// Property (`web::a_question_with_no_number_says_why`): before the first closed day the page answers with the word of the
// closed list and when the first number comes, and shows no zero. Source of truth: docs/spec/web.md#states, "First day",
// the hour of a record that begins on 2099-02-28, by hand, and the refusal of the API.
#[tokio::test]
async fn a_question_with_no_number_says_why() {
    let db = world_with(&[]).await;
    for table in ["derived_state", "config_log", "imports"] {
        ch(&db, &format!("TRUNCATE TABLE {table}")).await;
    }
    let start_of_record = "INSERT INTO config_log (at, provenance, levels, since) \
                           VALUES ('2099-02-28 13:00:00', 'all', '{\"default\":\"full\"}', 0)";
    ch(&db, start_of_record).await;
    let addr = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
    let page = get(addr, "/stats/events").await;
    assert_eq!(page.status, 200, "{}", page.text());
    let page = tags(page.text());
    let text = words(within(&page, "main"));
    assert!(
        text.contains("The events by day and by month are not counted yet."),
        "{text}"
    );
    // the same words as every surface
    let refused = get(addr, "/v1/stats/events").await;
    let refused: Value = serde_json::from_str(refused.text()).unwrap();
    let when = "first full day is counted at 2099-03-01 00:30 UTC, in ";
    let detail = refused["detail"].as_str().unwrap();
    assert!(detail.starts_with(&format!("the {when}")), "{detail}");
    assert!(text.contains(&format!("The {when}")), "{when}: {text}");
    assert!(
        page.iter().all(|tag| !tag.is("ans") && !tag.is("chart")),
        "{text}"
    );
}

// Property (`web::an_unknown_relay_keeps_the_form`): a question about a relay that this installation does not know answers
// `404` with its own page: what is wrong, and the form with the address as it was written. Source of truth:
// docs/spec/web.md#states, and no relay of this name in the rows of the world.
#[tokio::test]
async fn an_unknown_relay_keeps_the_form() {
    let db = world_with(&[]).await;
    let addr = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
    for question in [
        "overlap",
        "spot-checks",
        "deletion-compliance",
        "selective-absence",
        "relay-reach",
    ] {
        let target = format!("/stats/{question}?relay=wss://nobody.example");
        let answer = asked(addr, &target, OPS).await;
        assert_eq!(answer.status, 404, "{target}: {}", answer.text());
        let page = tags(answer.text());
        let text = words(within(&page, "main"));
        assert!(
            text.contains("This installation knows no relay with this URL"),
            "{target}: {text}"
        );
        let has_it = |tag: &Tag| {
            tag.get("name") == Some("relay") && tag.get("value") == Some("wss://nobody.example")
        };
        assert!(page.iter().any(has_it), "{target}: {text}");
    }
}

// Property (`web::a_month_whose_count_failed_is_marked`): a warning over the answer names the month and why its count
// failed, and the month has a mark on the chart and beside its number, and no other month; the name of the table is for
// the operator alone. Source of truth: the row of maintain written here, docs/spec/web.md#state-of-a-period.
#[tokio::test]
async fn a_month_whose_count_failed_is_marked() {
    let db = world_with(&months()).await;
    let failed = "INSERT INTO role_status (role, at, state, since, fields) VALUES ('maintain', now(), 'running', now(), \
                  '{\"failed\": [{\"table\": \"kind_day\", \"waits_for\": null, \"why\": \"memory\", \
                      \"months\": [\"2026-10\"], \"tries\": 3, \"reason\": \"there was not enough memory for it\", \
                      \"since_ms\": 1796785200000, \"tried_ms\": 1796792820000, \"next_ms\": 4076008200000}]}') \
                  ON CONFLICT (role) DO UPDATE SET fields = excluded.fields";
    db.postgres().batch_execute(failed).await.unwrap();
    let addr = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
    let target = "/stats/events?period=month&since=2026-10&family=reaction";
    let of_operator = asked(addr, target, OPS).await;
    let of_visitor = get(addr, target).await;
    for (answer, is_operator) in [(of_operator, true), (of_visitor, false)] {
        assert_eq!(answer.status, 200, "{}", answer.text());
        let page = tags(answer.text());
        let text = words(within(&page, "main"));
        for part in [
            "The last count of October 2026 failed",
            "The cause: there was not enough memory for it.",
            "those of the other months are right",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert_eq!(text.contains("kind_day failed"), is_operator, "{text}");
        let table = rows(&page, "nums-over-time");
        let is_marked = |row: &&Vec<String>| row.last().unwrap().contains("its last count failed");
        let marked: Vec<&str> = table.iter().filter(is_marked).map(|row| &*row[0]).collect();
        assert_eq!(marked, ["2026-10"], "{table:?}");
        let chart = words(within(&page, "over-time"));
        assert!(chart.contains("its last count failed"), "{chart}");
    }
}

// Property: the list of a month with more kinds than one page of the document has no number of the kinds that it does not
// show, says where they are, and its shares are of every event of the month. Source of truth: the rows written here.
#[tokio::test]
async fn more_kinds_than_a_document_has() {
    // 20,770 is 2026-11-13: 4,000 events of kind 1 and 10 of each of 600 other kinds
    let db = world_with(&[format!(
        "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
         SELECT 20770, if(number = 0, 1, 10000 + number), {D}, if(number = 0, 4000, 10), 1, 0 FROM numbers(601)"
    )])
    .await;
    let addr = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
    let target = "/stats/events?by=kind&month=2026-11";
    let page = tags(asked(addr, target, OPS).await.text());
    let text = words(within(&page, "parts"));
    assert!(text.contains("40.0 %"), "{text}");
    assert!(!text.contains("more kinds"), "{text}");
    assert!(text.contains("Not every row has its room here"), "{text}");
}

// Property (`web::a_question_ends_where_its_numbers_do`): the chart goes up to the last day of the numbers, of the request
// or of `as_of`, and a day with no event says so, also when no day has one; a day of a month with low coverage has the
// words beside its number; a month before the history has low coverage; and the statement of the page gives the
// periods of the page alone. Source of truth: the rows written here, and docs/spec/web.md#stats-page.
#[tokio::test]
async fn a_question_ends_where_its_numbers_do() {
    // 20,650 is 2026-07-16, 20,690 is 2026-08-25, 20,700 is 2026-09-04, 20,740 is 2026-10-14, 20,840 is 2027-01-22
    let db = world_with(&[format!(
        "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) VALUES \
         (20650, 1, 20700, 40, 1, 0), (20690, 1, 20700, 50, 1, 0), (20740, 1, {D}, 11, 70, 0), \
         (20789, 9999, {D}, 4, 1, 0), (20790, 9999, {D}, 6, 1, 0), (20839, 1, {D}, 3, 1, 0), (20840, 1, {D}, 6, 1, 0)"
    )])
    .await;
    let addr = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
    let read = async |query: &str| {
        let answer = asked(addr, &format!("/stats/events?{query}"), OPS).await;
        assert_eq!(answer.status, 200, "{query}: {}", answer.text());
        let page = tags(answer.text());
        (
            words(within(&page, "main")),
            rows(&page, "nums-over-time"),
            page,
        )
    };
    let (text, table, _) = read("since=2026-11-28&kinds=9999").await;
    assert!(
        text.contains(
            "10 events of kind 9999 seen in December 2026 so far (low coverage)6 on 3 December 2026 (low coverage)"
        ),
        "{text}"
    );
    // days side by side with one reason are one row
    let days: Vec<&str> = table.iter().map(|row| &*row[0]).collect();
    assert_eq!(
        days,
        ["2026-12-02", "2026-12-03", "2026-12-04 to 2026-12-09"]
    );
    assert!(table[2][1].contains("no event seen"), "{table:?}");

    let (text, table, _) = read("since=2026-12&kinds=12345").await;
    assert!(
        text.contains(
            "No events of kind 12345 seenNone has a date from 1 December 2026 to 9 December 2026."
        ),
        "{text}"
    );
    assert!(text.contains("no event seen"), "{text}");
    let days: Vec<&str> = table.iter().map(|row| &*row[0]).collect();
    assert_eq!(days, ["2026-12-01 to 2026-12-09"]);

    // a month that still runs, with none before it
    let (text, _, _) = read("period=month&kinds=9999").await;
    assert!(
        text.contains("10 events of kind 9999 seen in December 2026 so far"),
        "{text}"
    );
    // a request after the numbers has no period to draw
    let late = asked(addr, "/stats/events?since=2027-01&kinds=12345", OPS).await;
    let text = words(within(&tags(late.text()), "main"));
    assert!(
        text.contains("No events of kind 12345 seenThe numbers end on 9 December 2026."),
        "{text}"
    );

    // with no kind too: the month of the answer is not in the request
    for (query, wanted) in [
        (
            "since=2027-02",
            "No events seenThe numbers end on 9 December 2026.",
        ),
        (
            "period=month&since=2026-12-05&kinds=12345",
            "No events of kind 12345 seenNo month begins from 5 December 2026 to 9 December 2026, and a month is here \
             with its first day.",
        ),
        (
            "period=month&since=2026-11-20&until=2026-11-25",
            "No events seenNo month begins from 20 November 2026 to 25 November 2026, and a month is here with its \
             first day.",
        ),
        (
            "month=2027-03",
            "No events seenThe numbers end on 9 December 2026.",
        ),
        // kind 1 has events in November and none in the month that still runs
        (
            "month=2026-12&kinds=1",
            "No events of kind 1 seenNone has a date from 1 December 2026 to 9 December 2026.",
        ),
    ] {
        let page = asked(addr, &format!("/stats/events?{query}"), OPS).await;
        let text = words(within(&tags(page.text()), "main"));
        assert!(text.contains(wanted), "{query}: {text}");
        assert!(!text.contains("seen in"), "{query}: {text}");
        assert!(!text.contains("No period to draw"), "{query}: {text}");
    }
    // a day after the numbers is in a month that no relay could give yet
    let (text, _, _) = read("since=2027-01&until=2027-01&kinds=1").await;
    assert!(
        text.contains(
            "9 events of kind 1 seen in January 2027 so far (low coverage)6 on 22 January 2027 (low coverage)"
        ),
        "{text}"
    );

    // the last 30 days up to that day, and not up to today
    let (text, table, _) = read("as_of=2026-09-10").await;
    assert!(
        text.contains("as counted on 10 September 2026, not the newest numbers"),
        "{text}"
    );
    assert!(text.contains("July: 40, low coverage"), "{text}");
    assert_eq!(table[0][0], "2026-08-25");
    assert_eq!(last_of(&table), "2026-09-10");
    let (text, _, _) = read("since=2026-11-28&as_of=2026-12-09").await;
    assert!(text.contains("as counted on 9 December 2026"), "{text}");
    assert!(!text.contains("not the newest"), "{text}");

    for (query, name, wanted) in [
        (
            "since=2026-11-20",
            "day",
            vec!["2026-11-28", "2026-12-02", "2026-12-03"],
        ),
        ("since=2026-12", "day", vec!["2026-12-02", "2026-12-03"]),
        (
            "since=2026-10-10&period=month",
            "month",
            vec!["2026-11-01", "2026-12-01"],
        ),
        (
            "since=2026-10&until=2026-11-10&period=month",
            "month",
            vec!["2026-10-01", "2026-11-01"],
        ),
    ] {
        let (_, table, page) = read(query).await;
        let sql = within(&page, "cite").iter().find(|tag| tag.name == "pre");
        let sql = sql
            .unwrap()
            .text
            .replace("bb.", &format!("{}.bb_", db.name()));
        let of = format!("SELECT groupArray((toString({name}), events)) FROM ({sql})");
        let of: Vec<(String, u64)> = db.clickhouse().query(&of).fetch_one().await.unwrap();
        let periods: Vec<&str> = of.iter().map(|(start, _)| start.as_str()).collect();
        assert_eq!(periods, wanted, "{query}");
        for (start, events) in &of {
            let row = table.iter().find(|row| start.starts_with(&row[0])).unwrap();
            assert_eq!(
                row[1],
                bigbrotr_core::doc::thousands(*events),
                "{query} {start}"
            );
        }
    }
}

/// The last period of a table: its last row can be of more than one, `2026-12-04 to 2026-12-09`.
fn last_of(table: &[Vec<String>]) -> &str {
    let last = &table.last().unwrap()[0];
    last.rsplit_once(" to ").map_or(last, |(_, end)| end)
}

/// The document has a next page, and the chart ends with this one.
fn text_has_next(page: &[Tag]) -> bool {
    words(within(page, "over-time")).contains("The periods after it")
}

// Property (`web::a_question_with_absurd_dates_is_one_page`): two events that are a century apart by their dates, or a
// year of days, make no page over its budget, and what the chart has no room for is one link away. Source of truth: the
// rows written here; 400 days or 120 months at most, and the 100 KB of docs/spec/web.md#speed.
#[tokio::test]
async fn a_question_with_absurd_dates_is_one_page() {
    let db = world_with(&[
        format!(
            "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) VALUES \
             (0, 9999, {D}, 1, 1, 0), (20790, 9999, {D}, 2, 1, 0), (49710, 9999, {D}, 3, 1, 0)"
        ),
        format!(
            "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
             SELECT 18600 + number, arrayJoin([1, 10000]), {D}, 1500000 + number, 60, 0 FROM numbers(2196)"
        ),
    ])
    .await;
    let addr = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
    // each link of the page has the whole filter; its words name the first eight
    let kinds = |kinds: std::ops::RangeInclusive<u16>| -> String {
        let kinds: Vec<String> = kinds.map(|kind| kind.to_string()).collect();
        format!("since=2025-12&kinds={}", kinds.join(","))
    };
    let many = kinds(1..=100);
    // a filter that every link would take over the budget, up to the most that the document takes
    let (long, longer) = (kinds(1..=300), kinds(1..=600));
    let longest = kinds(10_000..=10_999);
    // two months of days beside it, which have two forms with a short filter, and every month of the record
    let of_two = longest.replace("2025-12", "2026-10-11");
    let of_all = longest.replace("2025-12", "all&period=month");
    // more days than the document has on a page: the way to the earlier ones and to the later ones
    let of_six = longest.replace("2025-12", "2020-12");
    let page = asked(addr, &format!("/stats/events?{many}"), OPS).await;
    let text = words(within(&tags(page.text()), "main"));
    assert!(
        text.contains("kinds 1, 2, 3, 4, 5, 6, 7, 8 and 92 more"),
        "{text}"
    );
    for (query, most, early) in [
        (many.as_str(), 400, ""),
        (&long, 400, ""),
        (&longer, 292, "back 292 days at most. Earlier ones"),
        (&longest, 31, "back 31 days at most. Earlier ones"),
        (&of_two, 31, "back 31 days at most. Earlier ones"),
        (&of_all, 31, "back 31 months at most. Earlier ones"),
        (&of_six, 31, "back 31 days at most. Earlier ones"),
        (
            "since=1970-01&kinds=9999",
            400,
            "back 400 days at most. Earlier ones, from 1 January 1970 on",
        ),
        (
            "since=1970-01&until=2106-02-07&kinds=9999",
            400,
            "back 400 days at most. Earlier ones, from 1 January 1970 on",
        ),
        (
            "since=1970-01&period=month",
            120,
            "back 120 months at most. Earlier ones, from January 1970 on",
        ),
        // sixty days, the most with a wide and a narrow chart
        ("since=2026-10-11", 60, ""),
        ("since=2025-12", 400, ""),
        // each day has low coverage, and its words; they are more days than the document has on a page
        (
            "since=2020-12",
            400,
            "back 400 days at most. Earlier ones, from 4 December 2020 on",
        ),
    ] {
        let page = asked(addr, &format!("/stats/events?{query}"), OPS).await;
        assert_eq!(page.status, 200, "{query}");
        let bytes = page.text().len();
        let of = tags(page.text());
        let periods = rows(&of, "nums-over-time");
        assert!(periods.len() <= most, "{query}: {}", periods.len());
        // the last ones: up to the day of the numbers, where one page of the document has them all
        if !text_has_next(&of) && !query.contains("until") {
            let last = last_of(&periods);
            assert!("2026-12-09".starts_with(last), "{query}: {last}");
        }
        let text = words(within(&of, "over-time"));
        assert!(text.contains(early), "{query}: {text}");
        assert_eq!(text.contains("Earlier ones"), !early.is_empty());
        // room for what an installation of its own adds around the chart
        let most = if query.len() > 5_000 { 95_000 } else { 91_000 };
        assert!(bytes < most, "{query}: {bytes}");
    }
    // a filter that is short without its cursor has the same row of choices on each page
    let near = kinds(1..=167).replace("2025-12", "2020-12");
    let mut at = format!("/stats/events?{near}&limit=399");
    for _ in 0..2 {
        let page = asked(addr, &at, OPS).await;
        let page = tags(page.text());
        let text = words(within(&page, "over-time"));
        assert!(text.contains("by dayby month"), "{at}: {text}");
        let next = links(&page)
            .into_iter()
            .find(|link| link.contains("cursor="));
        next.unwrap().clone_into(&mut at);
    }
    // back to the first event, one page after the other
    let mut at = "/stats/events?since=1970-01&until=2106-02-07&kinds=9999".to_owned();
    let mut ends = Vec::new();
    loop {
        let page = asked(addr, &at, OPS).await;
        assert_eq!(page.status, 200, "{at}");
        let of = tags(page.text());
        ends.push(rows(&of, "nums-over-time").pop().unwrap());
        let mut links = within(&of, "over-time").iter();
        let earlier = links.find(|tag| tag.name == "a" && tag.text.contains("Earlier ones"));
        match earlier.and_then(|link| link.get("href")) {
            Some(href) => at = href.replace("&amp;", "&"),
            None => break,
        }
    }
    let ends = ends.iter().map(|row| (&*row[0], &*row[1]));
    assert_eq!(
        ends.collect::<Vec<_>>(),
        [
            ("2106-02-07", "3"),
            ("2026-12-03", "2"),
            ("1970-01-01", "1")
        ]
    );
}
