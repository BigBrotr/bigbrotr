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
    let over_time = of("/v1/stats/events?by=all&period=month&since=2026-10&limit=500");
    let month = of("/v1/stats/events?by=all&period=month&month=2026-11&compare=previous");
    let families = of("/v1/stats/events?by=family&period=month&month=2026-11&sort=events");
    let over_time = asked(addr, &over_time, OPS).await.ok();
    let month = asked(addr, &month, OPS).await.ok();
    let families = asked(addr, &families, OPS).await.ok();

    let text = words(&page);
    let item = &month["items"][0];
    let last = over_time["items"].as_array().unwrap().last().unwrap();
    let mut from = 0;
    for wanted in [
        "Statistics › Size and growth".to_owned(),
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
        ["2026-12", "2", "so far"],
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
            assert!(
                page.iter()
                    .all(|tag| tag.name != "b" || !tag.text.is_empty())
            );
        }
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

// Property (`web::a_question_with_no_number_says_why`): before the first closed day the page answers with the word of the
// closed list and when the first number comes, and shows no zero. Source of truth: docs/spec/web.md#states, "First day".
#[tokio::test]
async fn a_question_with_no_number_says_why() {
    let db = world_with(&[]).await;
    ch(&db, "TRUNCATE TABLE derived_state").await;
    let addr = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
    let page = get(addr, "/stats/events").await;
    assert_eq!(page.status, 200, "{}", page.text());
    let page = tags(page.text());
    let text = words(within(&page, "main"));
    assert!(
        text.contains("not yet: after the next closed day"),
        "{text}"
    );
    assert!(
        page.iter().all(|tag| !tag.is("ans") && !tag.is("chart")),
        "{text}"
    );
}
