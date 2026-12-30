//! The kinds (docs/spec/web.md#kinds): the list of those with an event in the month, and the page of one. Over a socket.

use std::net::SocketAddr;

use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::{Kind, Level};
use bigbrotr_serve::{http, web};
use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use crate::analytics::filled;
use crate::common::{OPS, asked, private, query_storing, start};
use crate::markup::{Tag, within};
use crate::questions::{a_year, count, documents, page, rows};
use crate::recorded::D;
use crate::world::ch;

/// A number that no line of the registry names, and one that this installation does not collect.
const UNNAMED: u16 = 39_999;
const SKIPPED: u16 = 20_001;

/// `a_year` with a kind that nobody named, on a serve that skips one kind.
async fn open(db: &TempDb) -> SocketAddr {
    let of = format!(
        "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
         VALUES (toDate('2026-11-05'), {UNNAMED}, {D}, 77, 100, 0), (toDate('2026-11-05'), 1059, {D}, 900, 100, 0)"
    );
    ch(db, &of).await;
    let store = db.store_as(&db.reader().await).await;
    let skip = [(Selector::Kind(Kind(SKIPPED)), Level::Skip)];
    let policy = KindPolicy::new(&skip, Level::Full).unwrap();
    let core = query_storing(db, store, policy).await;
    let pages = web::with_api(web::pages());
    start(private(db, core).await, http::api(), pages).await
}

/// The words of the page, those of two elements apart.
fn words(page: &[Tag]) -> String {
    let texts: Vec<&str> = page.iter().map(|tag| tag.text.as_str()).collect();
    texts
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn links(page: &[Tag]) -> Vec<&str> {
    page.iter().filter_map(|tag| tag.get("href")).collect()
}

fn items(doc: &Value) -> &Vec<Value> {
    doc["items"].as_array().unwrap()
}

/// Each page and each document that `page` names answers: a link to a question that refuses the kind leads to nothing.
async fn all_lead_somewhere(addr: SocketAddr, page: &[Tag]) {
    for href in links(page) {
        let is_of_page = ["/v1/", "/stats/", "/events", "/kinds"]
            .iter()
            .any(|path| href.starts_with(path));
        if is_of_page {
            let answer = asked(addr, href, OPS).await;
            assert_eq!(answer.status, 200, "{href}: {}", answer.text());
        }
    }
}

/// The item of `month` in a document by month.
fn of_month<'a>(doc: &'a Value, month: &str) -> &'a Value {
    let is_of = |item: &&Value| {
        let start = item["start"].as_str().or(item["month"].as_str());
        start.unwrap().starts_with(month)
    };
    items(doc).iter().find(is_of).unwrap()
}

/// `+4.0 %`, from the field `change`.
fn signed(change: &Value) -> String {
    let percent = change.as_f64().unwrap() * 100.0;
    format!("{percent:+.1} %")
}

// Property (`web::kinds_table`): each row is an item of the document of the month, in its order, the most events first,
// with the name, the NIP and the family of the registry and the keys of the document of the keys; a kind that
// the keys leave out says so and has no 0; a family keeps the rows of its kinds; the small lines have the months of their
// document; and the words that every row has stand once above the table. Source of truth: the documents over the same
// socket, and docs/spec/web.md#said-once.
#[tokio::test]
async fn kinds_table() {
    let db = a_year().await;
    let addr = open(&db).await;
    for (target, all) in [("/kinds", 8), ("/kinds?family=note", 2)] {
        let page = page(addr, target).await;
        let names = documents(&page);
        let doc = asked(addr, &names[0], OPS).await.ok();
        let before = asked(addr, &names[1], OPS).await.ok();
        let keys = asked(addr, &names[2], OPS).await.ok();
        let registry = asked(addr, &names[3], OPS).await.ok();
        assert_eq!(items(&doc).len(), all, "{target}: {doc}");
        let most = items(&doc)
            .iter()
            .map(|item| item["events"].as_u64().unwrap());
        assert!(most.is_sorted_by(|a, b| a >= b), "{doc}");
        let mut wanted: Vec<Vec<String>> = items(&doc)
            .iter()
            .map(|item| {
                let kind = &item["kind"];
                let of = items(&registry).iter().find(|of| of["kind_min"] == *kind);
                let of = of.unwrap();
                let name = of["name"].as_str().unwrap_or_default();
                let nip = of["nip"].as_str();
                let signers = items(&keys).iter().find(|of| of["kind"] == *kind);
                vec![
                    format!("kind {kind} {name}").trim_end().to_owned(),
                    nip.map_or("no NIP".to_owned(), |nip| format!("NIP-{nip}")),
                    of["family"].as_str().unwrap().to_owned(),
                    count(&item["events"]),
                    match &item["change"] {
                        Value::Null => String::new(),
                        _ if item["coverage_changed"] == true => {
                            "read from other relays".to_owned()
                        }
                        change => signed(change),
                    },
                    match signers {
                        Some(of) => count(&of["authors"]),
                        None if *kind == 1059 => "left out of this question".to_owned(),
                        None => "no key seen".to_owned(),
                    },
                ]
            })
            .collect();
        let shown: Vec<Vec<String>> = rows(&page, "list")
            .into_iter()
            .map(|row| row[..6].to_vec())
            .collect();
        let list = words(within(&page, "list"));
        let others = "read from other relays";
        let said = wanted.iter().filter(|row| !row[4].is_empty());
        let is_once = said.clone().count() > 1 && said.clone().all(|row| row[4] == others);
        for row in wanted.iter_mut().filter(|row| is_once && row[4] == others) {
            row[4] = "\u{2013}".to_owned();
        }
        let once = format!("On the month before: {others}");
        assert_eq!(list.contains(&once), is_once, "{target}: {list}");
        assert_eq!(shown, wanted, "{target}");
        // the numbers of the small lines: a column for each row, and the month of the rows is the last one
        let months = rows(&page, "nums-months");
        assert_eq!(
            (months.len(), &*months[0][0], &*months[12][0]),
            (13, "2025-11", "2026-11")
        );
        for (at, item) in items(&doc).iter().enumerate() {
            let own = items(&before)
                .iter()
                .filter(|of| of["kind"] == item["kind"]);
            for of in own.chain([item]) {
                let month = &of["start"].as_str().unwrap()[..7];
                let row = months.iter().find(|row| row[0] == month).unwrap();
                assert!(
                    row[at + 1].starts_with(&count(&of["events"])),
                    "{of}: {row:?}"
                );
            }
        }
        let text = words(&page);
        assert!(text.contains("The kinds of November 2026"), "{text}");
        assert!(
            text.contains("A family is a group of kinds with one use."),
            "{text}"
        );
        for item in items(&doc) {
            let href = format!("/kinds/{}", item["kind"]);
            assert!(links(within(&page, "list")).contains(&&*href), "{href}");
        }
    }
    // two pages of the list: the rows of the second go on after those of the first
    let name = |row: &Vec<String>| row[0].clone();
    let all: Vec<String> = rows(&page(addr, "/kinds").await, "list")
        .iter()
        .map(name)
        .collect();
    let first = page(addr, "/kinds?limit=5").await;
    let next = links(&first)
        .into_iter()
        .find(|href| href.contains("cursor=") && href.starts_with("/kinds"));
    let second = page(addr, next.unwrap()).await;
    let both = [rows(&first, "list"), rows(&second, "list")].concat();
    let both: Vec<String> = both.iter().map(name).collect();
    assert_eq!(both, all);

    let of = page(addr, "/kinds?family=machine").await;
    assert!(words(&of).contains("No event of a kind of the family seen in November 2026"));
    assert_eq!(documents(&of).len(), 1);
    let of = words(&page(addr, "/kinds?family=note").await);
    assert!(
        of.contains("AND family IN ('note')") && of.contains("--family note"),
        "{of}"
    );
    assert_eq!(asked(addr, "/kinds?family=notes", OPS).await.status, 400);
}

// Property: the largest page of the list, the kinds with the longest names and large numbers in each month, has room in the
// budget of a page, and leads to the next one. Source of truth: docs/spec/web.md#speed, which `page` asserts.
#[tokio::test]
async fn a_full_page_of_kinds_has_room() {
    let db = a_year().await;
    let of = format!(
        "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
         SELECT addMonths(toDate('2025-11-04'), m), kind, {D}, 123456789 + kind * 1000 + m * 777, 100, 0 \
         FROM (SELECT arrayJoin(range(14)) AS m) AS months \
         CROSS JOIN (SELECT kind FROM kinds ORDER BY length(name) DESC, kind LIMIT 60) AS longest"
    );
    ch(&db, &of).await;
    let addr = open(&db).await;
    let full = page(addr, "/kinds?limit=500").await;
    assert_eq!(rows(&full, "list").len(), 35);
    assert!(
        links(&full)
            .iter()
            .any(|href| href.starts_with("/kinds?") && href.contains("cursor="))
    );
}

// Property (`web::kind_page`): the figures of the page of a kind are the fields of its documents, and its two charts have
// their months; it leads to its events and to the same question for this kind alone. Source of truth: the documents that
// the page names, over the same socket.
#[tokio::test]
async fn kind_page() {
    let db = a_year().await;
    let addr = open(&db).await;
    let page = page(addr, "/kinds/1").await;
    let names = documents(&page);
    let mut docs = Vec::new();
    for name in &names {
        assert!(name.contains("kinds=1"), "{names:?}");
        docs.push(asked(addr, name, OPS).await.ok());
    }
    let [events, keys, relays, delay, registry] = docs.as_slice() else {
        panic!("{names:?}");
    };
    let text = words(within(&page, "main"));
    let of = &registry["items"][0];
    for wanted in [
        format!("Kind 1: {}", of["name"].as_str().unwrap()),
        format!("NIP-{}", of["nip"].as_str().unwrap()),
        format!("family {}", of["family"].as_str().unwrap()),
        "kept whole here".to_owned(),
        // the words of the protocol and of the file are in "How it is counted"
        format!(
            "class {} , level {}",
            of["class"].as_str().unwrap(),
            of["level"].as_str().unwrap()
        ),
    ] {
        assert!(text.contains(&wanted), "{wanted}: {text}");
    }
    let (seen, signed_by) = (of_month(events, "2026-11"), of_month(keys, "2026-11"));
    let held = of_month(relays, "2026-11");
    let live = of_month(delay, "2026-11");
    let share = |v: &Value| format!("{:.1} %", v.as_f64().unwrap() * 100.0);
    let rounded = |v: &Value| {
        let v = v.as_u64().unwrap();
        match v {
            0..10_000 => count(&v.into()),
            _ => format!("{}.{} k", v / 1_000, v % 1_000 / 100),
        }
    };
    for wanted in [
        format!("Events seen, November 2026 {}", rounded(&seen["events"])),
        format!(
            "October: {} , low coverage",
            count(&seen["compared"]["events"])
        ),
        format!(
            "Keys that signed one, November 2026 {}",
            rounded(&signed_by["authors"])
        ),
        format!(
            "{} of its events are from the 10 most active",
            share(&signed_by["top10_share"])
        ),
        format!(
            "Relays seen holding one, November 2026 {} the median",
            held["relays_p50"]
        ),
        format!(
            "{} of them on one relay only",
            share(&held["one_relay_share"])
        ),
        format!(
            "First live arrival, November 2026 under {} s",
            live["p50_s"]["to_s"]
        ),
        format!(
            "for half of the {} events that came live",
            count(&live["events_live"])
        ),
        "bb.relay_kind_month".to_owned(),
    ] {
        assert!(text.contains(&wanted), "{wanted}: {text}");
    }
    for (id, doc, field) in [
        ("nums-events", events, "events"),
        ("nums-keys", keys, "authors"),
    ] {
        let rows = rows(&page, id);
        let with: Vec<&Vec<String>> = rows
            .iter()
            .filter(|row| !row[1].contains("not yet"))
            .collect();
        assert_eq!(with.len(), items(doc).len(), "{id}: {rows:?}");
        for row in with {
            assert_eq!(
                row[1],
                count(&of_month(doc, &row[0])[field]),
                "{id}: {row:?}"
            );
        }
    }
    // what a person looks for stands under the title, and what only a query needs is in a fold
    let place = |of: &str| text.find(of).unwrap_or_else(|| panic!("{of}: {text}"));
    let order = [
        "The latest events of kind 1",
        "Events seen, November 2026",
        "How it is counted",
        "Where it is held",
        "SELECT relay, events",
    ];
    assert!(order.is_sorted_by_key(|of| place(of)), "{text}");
    let links = links(&page);
    for href in [
        "/kinds",
        "/events?kinds=1",
        "/stats/events?kinds=1&period=month",
        "/stats/author-volume?kinds=1",
        "/stats/replication?kinds=1",
        "/stats/delay?kinds=1",
    ] {
        assert!(links.contains(&href), "{href}: {links:?}");
        assert_eq!(asked(addr, href, OPS).await.status, 200, "{href}");
    }
}

// Property (`web::kind_states`): the page of a kind says what it cannot show and why, and never a 0: one that is not
// collected, one that nobody named, one that the keys and the relays leave out, one with no event, and every kind before
// the first closed day; a number that no kind can have is no page. Source of truth: docs/spec/web.md#kinds and #states,
// and the rows written here.
#[tokio::test]
async fn kind_states() {
    let db = a_year().await;
    let addr = open(&db).await;
    let said = async |kind: u16| {
        let page = page(addr, &format!("/kinds/{kind}")).await;
        let has_chart = page.iter().any(|tag| tag.name == "figure");
        (words(within(&page, "main")), has_chart)
    };
    let (text, has_chart) = said(SKIPPED).await;
    let why = "Kind 20001 is not collected by this installation (level skip)";
    assert!(text.contains(why) && !has_chart, "{text}");

    // what becomes of an event of a kind, by the class of its number (NIP-01)
    for (kind, title, wanted) in [
        (0, "Kind 0: ", "a newer one of its author replaces it"),
        (
            30023,
            "Kind 30023: ",
            "a newer one of its author with the same name replaces it",
        ),
        (20001, "Kind 20001", "relays need not store it"),
    ] {
        let (text, _) = said(kind).await;
        assert!(
            text.contains(title) && text.contains(wanted),
            "{kind}: {text}"
        );
    }

    let (text, has_chart) = said(UNNAMED).await;
    for wanted in [
        "no name in the kind registry of this release",
        "Events seen, November 2026 77",
        "no key seen",
        "no live arrival",
        // one month of the year has events: a number, and no drawing
        "77 events November 2026 · the rest: no event seen",
    ] {
        assert!(text.contains(wanted) && !has_chart, "{wanted}: {text}");
    }
    assert!(!text.contains("family"), "{text}");

    let (text, _) = said(1059).await;
    for wanted in [
        "Keys that signed one, November 2026 left out of this question",
        "Relays seen holding one, November 2026 left out of this question",
        "First live arrival, November 2026 left out of this question",
    ] {
        assert!(text.contains(wanted), "{wanted}: {text}");
    }
    assert!(!text.contains("not read this time"), "{text}");
    for kind in [1, UNNAMED, SKIPPED, 1059, 9735] {
        all_lead_somewhere(addr, &page(addr, &format!("/kinds/{kind}")).await).await;
    }
    let (text, has_chart) = said(9735).await;
    assert!(
        text.contains("No event of kind 9735 seen None has a date from 1 January 2026")
            && !has_chart,
        "{text}"
    );

    for path in [
        "/kinds/70000",
        "/kinds/01",
        "/kinds/+1",
        "/kinds/one",
        "/kinds/-1",
    ] {
        let none = asked(addr, path, OPS).await;
        assert_eq!(none.status, 404, "{path}: {}", none.text());
        assert!(none.text().contains("not-found"), "{path}");
    }

    let first = crate::first_day::first_hour().await;
    let store = first.store_as(&first.reader().await).await;
    let core = query_storing(&first, store, KindPolicy::all(Level::Full)).await;
    let pages = web::with_api(web::pages());
    let addr = start(private(&first, core).await, http::api(), pages).await;
    for path in ["/kinds", "/kinds/1"] {
        let text = words(&page(addr, path).await);
        assert!(
            text.contains("not yet: after the next count"),
            "{path}: {text}"
        );
    }
}

// Property: in the first month, whose days are counted and whose end has not come, the keys of a kind say when they are
// counted, and not that a read failed; and the relays of a kind have the coverage of the kind, which can be whole in a
// month that few relays gave whole. Source of truth: docs/spec/web.md#state-of-a-period, and the rows written here.
#[tokio::test]
async fn a_number_has_the_state_of_its_own_document() {
    let db = a_year().await;
    for sql in [
        "TRUNCATE TABLE author_volume_month".to_owned(),
        "DELETE FROM derived_state WHERE tbl = 'author_volume_month'".to_owned(),
        // most relays gave the month without the kind 5
        format!(
            "INSERT INTO coverage_month (relay, month, access, method, covered_s, window_s, kinds_skipped, as_of) \
             SELECT arrayJoin(range(2, 19)), 202611, 'anon', 'req', 2592000, 2592000, [(5, 5)], {D}"
        ),
    ] {
        ch(&db, &sql).await;
    }
    let addr = open(&db).await;
    for path in ["/kinds", "/kinds/1"] {
        let page = page(addr, path).await;
        let text = words(within(&page, "main"));
        assert!(
            text.contains("not yet: after the next count")
                && !text.contains("not read this time")
                && !text.contains("ClickHouse did not give it"),
            "{path}: {text}"
        );
        all_lead_somewhere(addr, &page).await;
    }
    let text = words(within(&page(addr, "/kinds/1").await, "main"));
    let of = asked(addr, "/v1/stats/replication?kinds=1&month=2026-11", OPS).await;
    assert_eq!(of.ok()["coverage"][0]["low_coverage"], false);
    for wanted in [
        "Events seen, November 2026 (low coverage)",
        "Relays seen holding one, November 2026 ",
    ] {
        assert!(text.contains(wanted), "{wanted}: {text}");
    }
    assert!(!text.contains("holding one, November 2026 (low"), "{text}");
}

// Property (`web::kind_links`, with the crawl of `web::every_link_leads_somewhere`): on the pages of the statistics each
// name of a kind leads to the page of the kind, and the number beside it to the same question for this kind. Source of
// truth: docs/spec/web.md#pages, "Links".
#[tokio::test]
async fn kind_links() {
    let db = filled().await;
    let addr = open(&db).await;
    let of_relay = "/relays/wss/r1.example?view=collection";
    for (target, path) in [
        ("/stats/events?period=month&by=kind", "/stats/events"),
        ("/stats/author-volume", "/stats/author-volume"),
        ("/stats/replication", "/stats/replication"),
        ("/stats/delay", "/stats/delay"),
        ("/stats/arrival-spread", "/stats/arrival-spread"),
        ("/stats/no-holder-left", "/stats/no-holder-left"),
        (of_relay, "/stats/selective-absence"),
    ] {
        let page = page(addr, target).await;
        let alone = crate::links::kinds_without_a_link(&page);
        assert!(alone.is_empty(), "{target}: {alone:?}");
        let links = links(within(&page, "main"));
        for kind in ["1", "7"] {
            let own = links.iter().any(|href| {
                href.starts_with(path)
                    && href.split(['?', '&']).any(|p| p == format!("kinds={kind}"))
            });
            assert!(own, "{target}: {kind}: {links:?}");
            assert!(
                links.contains(&&*format!("/kinds/{kind}")),
                "{target}: {kind}"
            );
        }
    }
    // a table of relays or months with more than one kind
    for target in [
        "/stats/deletion-compliance?kinds=1,7",
        "/stats/deletion-compliance?kinds=1,7&relay=wss://r1.example",
        "/stats/selective-absence?kinds=1,7",
        "/stats/selective-absence?kinds=1,7&relay=wss://r1.example",
    ] {
        let page = page(addr, target).await;
        let alone = crate::links::kinds_without_a_link(&page);
        assert!(alone.is_empty(), "{target}: {alone:?}");
        assert!(links(&page).contains(&"/kinds/7"), "{target}");
    }
}
