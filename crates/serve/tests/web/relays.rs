//! The list of relays (docs/spec/web.md#relay-list), over a socket, against `/v1/relays`.

use std::net::SocketAddr;

use bigbrotr_core::Level;
use bigbrotr_core::doc::thousands;
use bigbrotr_core::policy::KindPolicy;
use bigbrotr_core::time::created_month;
use bigbrotr_serve::{http, web};
use serde_json::Value;

use crate::common::{OPS, asked, get, private, query_storing, start};
use crate::first_day::first_hour;
use crate::markup::{Tag, within};
use crate::watched::{
    ALIAS, ONION, cell, chosen, hrefs, page, percent, rows, serve, watched, words,
};

type Row = Vec<(String, String)>;

/// The rows of the list, by the address of their relay: the first word of its cell, before what is under it.
fn list(page: &[Tag]) -> Vec<(String, Row)> {
    let rows = rows(within(page, "list")).into_iter();
    let named = rows.map(|row| {
        let named = |(label, _): &&(String, String)| label.is_empty();
        let cell = &row.iter().find(named).unwrap().1;
        (cell.split(' ').next().unwrap().to_owned(), row)
    });
    named.collect()
}

fn row<'a>(list: &'a [(String, Row)], url: &str) -> &'a Row {
    let found = list.iter().find(|(name, _)| name == url);
    &found
        .unwrap_or_else(|| panic!("no row of {url}: {list:?}"))
        .1
}

/// The labels of the cells of the first row.
fn labels(list: &[(String, Row)]) -> Vec<&str> {
    let first = &list.first().unwrap().1;
    first.iter().map(|(label, _)| label.as_str()).collect()
}

/// The addresses that a page sorts, filters and turns by, with the parameters in any order.
fn has_link(page: &[Tag], href: &str) -> bool {
    hrefs(page).contains(&href)
}

async fn json(addr: SocketAddr, target: &str) -> Value {
    asked(addr, target, OPS).await.ok()
}

// Property (`web::relay_list_fields`): each cell of the view `collection` says its field of `/v1/relays`: a relay that
// refuses since 3 days waits with its last check, one that refuses since 10 says so in the place of its health, one with
// no evidence that still holds is `unknown` with the time of its last check, one that an audit compared has the share
// that is gone with no cause and the ids of the audit, one that nobody audited is "not audited", and a relay behind a CDN
// has its health like any other. The number of the relays that covered the month stands once, in the
// head of the column, and in "The numbers" each count of relays has its addresses and its CDN addresses beside it. The
// file of the page has its relays, in its order. Source of truth:
// `/v1/relays` over the same socket, and the words of docs/spec/census.md#refusals for the two refusals of `watched`.
#[tokio::test]
async fn relay_list_fields() {
    let db = watched().await;
    let addr = serve(&db).await;
    let answer = asked(addr, "/relays?view=collection&limit=100", OPS).await;
    let page = page(&answer);
    let doc = json(addr, "/v1/relays?sort=events_30d&limit=100").await;
    let items = doc["items"].as_array().unwrap();
    let list = list(&page);
    assert_eq!(list.len(), items.len());
    let columns = [
        "",
        "health",
        "events seen, 30 d",
        "on no other relay",
        "gone with no cause",
        "history",
        "last check",
    ];
    assert_eq!(labels(&list), columns);
    assert!(has_link(
        &page,
        "/relays?view=collection&limit=100&sort=unexplained_share"
    ));
    let links = hrefs(&page);
    let csv = links.iter().find(|href| href.ends_with("&format=csv"));
    let csv = csv.unwrap_or_else(|| panic!("no file: {links:?}"));
    let file = asked(addr, csv, OPS).await;
    assert_eq!(file.header("content-type"), Some("text/csv; charset=utf-8"));
    let of_file = file.text().split_terminator("\r\n").skip(1);
    let of_file: Vec<&str> = of_file.map(|row| row.split(',').next().unwrap()).collect();
    let of_page: Vec<String> = list.iter().map(|(url, _)| format!("\"{url}\"")).collect();
    assert_eq!(of_file, of_page);
    for (item, (url, row)) in items.iter().zip(&list) {
        assert_eq!(item["relay"], url.as_str());
        let since = item["live"]["refused_since_ms"].as_i64();
        let health = cell(row, "health");
        match url.as_str() {
            "wss://r4.example" => assert!(health.starts_with("refuses this installation since 20")),
            "wss://r2.example" => {
                let of = &item["failing"];
                let (failed, checks) = (&of["failed"], &of["checks"]);
                let says = format!("up {failed} of {checks} checks failed since ");
                assert!(health.starts_with(&says), "{says}: {health}");
            }
            "wss://r6.example" => {
                assert!(health.starts_with("unknown last check at 20"), "{health}");
                assert_eq!(item["health"], "unknown");
            }
            _ => assert_eq!(item["health"], health, "{url}"),
        }
        assert_eq!(
            since.is_some(),
            ["wss://r3.example", "wss://r4.example"].contains(&url.as_str())
        );
        let events = item["events_30d"].as_u64().unwrap().to_string();
        assert_eq!(cell(row, "events seen, 30 d"), events);
        let alone = item["seen_on_no_other"]["share"].as_f64().map(percent);
        let shown = cell(row, "on no other relay").trim_end_matches(" low coverage");
        if let Some(alone) = alone {
            assert_eq!(shown, alone, "{url}");
        } else {
            assert!(!shown.contains('%'), "{url}: {shown}");
        }
        // only the first relay has an audit: 5 of 1,000 ids
        let removals = &item["removals"];
        let share = removals["unexplained_share"].as_f64();
        assert_eq!(share, (url == "wss://r1.example").then_some(0.005), "{url}");
        let gone = share.map_or("not audited".to_owned(), |share| {
            let ids = thousands(removals["audited"].as_u64().unwrap());
            format!("{} of {ids} ids", percent(share))
        });
        assert_eq!(cell(row, "gone with no cause"), gone, "{url}");
        match &item["history"] {
            Value::Null => assert_eq!(cell(row, "history"), "not asked"),
            history => {
                let from = created_month(history["t_from"].as_u64().unwrap());
                assert!(cell(row, "history").starts_with(&format!("back to {from}")));
            }
        }
        let check = cell(row, "last check");
        match item["last_check_ms"].as_i64() {
            None => assert_eq!(check, "—", "{url}"),
            Some(_) => assert!(check.starts_with(|c: char| c.is_ascii_digit()), "{check}"),
        }
        let reason = item["last_check_reason"].as_str();
        assert_eq!(check.contains('·'), reason.is_some(), "{url}: {check}");
        assert!(check.contains(reason.unwrap_or_default()));
        // under seven days of refusals the relay waits, and its health stays as it was
        let waits = check.contains("waiting (rate limit) until ");
        assert_eq!(waits, url == "wss://r3.example", "{url}: {check}");
    }
    let covered = items
        .iter()
        .find_map(|item| item["seen_on_no_other"]["relays_covered"].as_u64());
    let among = format!("among {} covering", covered.unwrap());
    let whole = words(&page);
    assert_eq!(whole.matches(&among).count(), 1, "{whole}");

    let c = &doc["counts"];
    let numbers = words(within(&page, "numbers"));
    for of in ["collected", "known"] {
        let n = |field: &str| c["addresses"][field].as_u64().unwrap();
        let addresses = if n(of) == 1 { "address" } else { "addresses" };
        let cdn = format!("{of}_cdn");
        let edges = if n(&cdn) == 1 { "address" } else { "addresses" };
        let line = format!(
            "{of}{} relays on {} {addresses} and {} CDN {edges}",
            c[of],
            n(of),
            n(&cdn)
        );
        assert!(numbers.contains(&line), "{line}: {numbers}");
    }
    for (name, count) in [
        (
            "aliases",
            format!(
                "{}another address of a known relay; the known ones count it too",
                c["aliases"]
            ),
        ),
        (
            "candidates",
            format!("{}addresses that were", c["candidates"]),
        ),
        (
            "waiting (rate limit)",
            format!("{} relayit asked", c["paused"]),
        ),
        ("refusing", format!("{} relayit refuses", c["refusing"])),
    ] {
        let line = format!("{name}{count}");
        assert!(numbers.contains(&line), "{line}: {numbers}");
    }
    // the known ones count the alias, as the list does
    let known = json(addr, "/v1/relays?scope=known&limit=1").await;
    assert_eq!(known["matching"], c["known"]);
    let alias = json(addr, "/v1/relays?scope=known&state=alias&limit=1").await;
    assert_eq!(alias["matching"], c["aliases"]);
    assert!(has_link(
        &page,
        "/relays?view=collection&scope=known&state=alias"
    ));
    assert_eq!(
        (&c["aliases"], &c["paused"], &c["refusing"]),
        (&1.into(), &1.into(), &1.into())
    );
}

// Property (`web::the_answer_is_of_the_scope`): the answer of the list is how many relays the scope has, and under it how
// many of them are up and down, whatever the other filters; a scope that no check has judged has no "0 up". Source of truth:
// `/v1/relays` and `/v1/relays/count?by=health` over the same socket, and the rows of `watched`.
#[tokio::test]
async fn the_answer_is_of_the_scope() {
    let db = watched().await;
    let addr = serve(&db).await;
    let counts = json(addr, "/v1/relays?limit=1").await["counts"].clone();
    for (query, scope) in [
        ("", "collected"),
        ("?health=down", "collected"),
        ("?scope=known", "known"),
    ] {
        let found = page(&asked(addr, &format!("/relays{query}"), OPS).await);
        let doc = json(addr, &format!("/v1/relays/count?by=health&scope={scope}")).await;
        let of = |word: &str| {
            let mut items = doc["items"].as_array().unwrap().iter();
            let item = items.find(|item| item["value"] == word);
            item.map_or(0, |item| item["relays"].as_u64().unwrap())
        };
        let [up, down, unknown] = ["up", "down", "unknown"].map(of);
        assert!(up > 0 && down > 0 && unknown > 0, "{doc}");
        let says = words(within(&found, "main"));
        let answer = format!(
            "{} relays are {scope}{up} up{down} down, {unknown} not checked yet or not sure",
            counts[scope]
        );
        assert!(says.contains(&answer), "{answer}: {says}");
    }
    crate::world::pg(&db, "UPDATE relay SET health = 'unknown'").await;
    let unjudged = page(&asked(serve(&db).await, "/relays", OPS).await);
    let says = words(within(&unjudged, "main"));
    let n = &counts["collected"];
    let answer = format!("{n} relays are collected{n} not checked yet or not sure");
    assert!(says.contains(&answer), "{says}");
}

// Property (`web::directory_fields`): each cell of the view `directory` says its field of `/v1/relays`: the time to a CDN
// is "edge" and a time over Tor is "tor", the reachable share has its hours beside it, and the strong NIPs are exactly
// those that were seen to work. Source of truth: `/v1/relays` over the same socket.
#[tokio::test]
async fn directory_fields() {
    let db = watched().await;
    let addr = serve(&db).await;
    let answer = asked(addr, "/relays?view=directory&limit=100", OPS).await;
    let found = page(&answer);
    let doc = json(addr, "/v1/relays?sort=reachable_share&limit=100").await;
    let items = doc["items"].as_array().unwrap();
    let list = list(&found);
    let urls: Vec<&str> = list.iter().map(|(url, _)| url.as_str()).collect();
    let wanted: Vec<&str> = items
        .iter()
        .map(|item| item["relay"].as_str().unwrap())
        .collect();
    assert_eq!(urls, wanted);
    for (item, (url, row)) in items.iter().zip(&list) {
        let reach = cell(row, "reachable, 30 d");
        match &item["reach"] {
            Value::Null => assert!(
                !reach.contains(|c: char| c.is_ascii_digit()),
                "{url}: {reach}"
            ),
            of => {
                let hours = (of["measured_s"].as_f64().unwrap() / 3_600.0).round();
                let share = percent(of["reachable_share"].as_f64().unwrap());
                assert_eq!(reach, format!("{share} of {hours} h"));
            }
        }
        let open = cell(row, "open, median 24 h");
        match item["open_p50_ms"].as_u64() {
            None => assert_eq!(open, "—", "{url}"),
            Some(ms) if ms < 1_000 => {
                let edge = if item["cdn"].is_null() { "" } else { " edge" };
                assert_eq!(open, format!("{ms} ms{edge}"));
            }
            // 1,940 ms of the relay 2, and 2,340 ms of the one on Tor
            Some(_) if url == ONION => assert_eq!(open, "2.3 s tor"),
            Some(_) => assert_eq!(open, "1.9 s"),
        }
    }
    let of_cdn = row(&list, "wss://r5.example");
    assert_eq!(cell(of_cdn, "open, median 24 h"), "12 ms edge");

    // a time compares only inside one network: with two the list has no way to sort by it
    assert!(
        !hrefs(&found)
            .iter()
            .any(|href| href.contains("open_p50_ms"))
    );
    let one = asked(addr, "/relays?view=directory&network=clearnet", OPS).await;
    let one = page(&one);
    assert!(has_link(
        &one,
        "/relays?view=directory&network=clearnet&sort=open_p50_ms"
    ));
}

// Property (`web::directory_choice`): the directory says of each relay what a person chooses it by, in the words of the
// document: what it asks for and which source says so, what it did with a written event, how far back it goes beside what
// it declares, how many authors name it, and under the name of a relay that it gives direct messages to anyone. What was
// not measured has its word and never a "no"; the collection has none of these columns. Source of truth:
// `/v1/relays` over the same socket, and the rows of `chosen` by hand.
#[tokio::test]
async fn directory_choice() {
    let db = chosen().await;
    let addr = serve(&db).await;
    let found = page(&asked(addr, "/relays?view=directory&limit=100", OPS).await);
    let list = list(&found);
    let of = |url: &str| {
        let row = row(&list, url);
        ["access", "writes", "keeps", "declared by, authors"].map(|name| cell(row, name).to_owned())
    };
    assert_eq!(
        of("wss://r8.example"),
        ["open", "stored, kept 24 h", "90 d measured", "1,234"]
    );
    assert_eq!(
        of("wss://r9.example"),
        ["auth", "refused", "no limit seen", "1"]
    );
    let doc = json(addr, "/v1/relays?sort=reachable_share&limit=100").await;
    let mut unknown = 0;
    for item in doc["items"].as_array().unwrap() {
        let url = item["relay"].as_str().unwrap();
        let [access, writes, keeps, _] = of(url);
        let missing = |field: &str| item["missing"][field].as_str();
        if missing("writes") == Some("not_tested") {
            assert_eq!(writes, "not tested", "{url}");
            unknown += 1;
        }
        if missing("keeps.audited_ms") == Some("not_audited") {
            assert_eq!(keeps, "not audited", "{url}");
        }
        assert_eq!(
            missing("access") == Some("not_measured"),
            access == "not measured by this installation",
            "{url}: {access}"
        );
    }
    assert!(unknown > 10, "{unknown}");
    let titles: Vec<&str> = found.iter().filter_map(|t| t.get("title")).collect();
    let title = "no NIP-11 document is read; it asked here for: auth";
    assert!(titles.contains(&title), "{titles:?}");
    let line = "serves direct-message kinds without AUTH";
    let main = words(within(&found, "main"));
    assert_eq!(main.matches(line).count(), 1, "{main}");
    assert!(main.contains(&format!("r9.example {line}")), "{main}");

    let collection = page(&asked(addr, "/relays?view=collection", OPS).await);
    let main = words(within(&collection, "main"));
    assert!(
        !main.contains(line) && !main.contains("not tested"),
        "{main}"
    );
}

// Property (`web::directory_missing_columns`): a view has no column of a field that no relay has, and no empty one: with
// no reach the directory is sorted by the events seen and shows them. Source of truth: `/v1/relays` over the same socket.
#[tokio::test]
async fn directory_missing_columns() {
    let db = watched().await;
    let addr = serve(&db).await;
    let with = page(&asked(addr, "/relays?view=directory", OPS).await);
    let with = list(&with);
    let columns = labels(&with);
    assert!(columns.contains(&"reachable, 30 d") && !columns.contains(&"events seen, 30 d"));
    // the checks read these relays; nothing wrote to them, no audit compared them and no day of the relay lists is closed
    assert!(columns.contains(&"access"));
    for field in ["writes", "keeps", "declared by, authors"] {
        assert!(!columns.contains(&field), "{field}");
    }
    crate::world::ch(&db, "TRUNCATE TABLE relay_reach").await;
    let addr = serve(&db).await;
    let found = page(&asked(addr, "/relays?view=directory&limit=100", OPS).await);
    let without = list(&found);
    let columns = labels(&without);
    assert!(!columns.contains(&"reachable, 30 d"), "{columns:?}");
    assert!(columns.contains(&"events seen, 30 d"));
    let doc = json(addr, "/v1/relays?sort=events_30d&limit=100").await;
    let items = doc["items"].as_array().unwrap().iter();
    let wanted: Vec<&str> = items.map(|item| item["relay"].as_str().unwrap()).collect();
    let urls: Vec<&str> = without.iter().map(|(url, _)| url.as_str()).collect();
    assert_eq!(urls, wanted);
    // every column has a value in some row
    for label in columns {
        let mut cells = without.iter().map(|(_, row)| cell(row, label));
        assert!(
            label == "compare" || cells.any(|cell| cell != "—"),
            "{label}"
        );
    }
}

// Property (`web::directory_default_view`): the list opens on what a relay offers for a reader without a token, and on
// what this installation has for the operator; each view leads to the other one with the filters of the page and without
// its order, and has the name of its table. Source of truth: docs/spec/web.md#relay-list.
#[tokio::test]
async fn directory_default_view() {
    let db = watched().await;
    let addr = serve(&db).await;
    let here = |page: &[Tag]| -> String {
        let mut on = page
            .iter()
            .filter(|t| t.get("aria-current") == Some("true"));
        on.next().unwrap().text.clone()
    };
    let visitor = page(&get(addr, "/relays?network=clearnet&sort=relay").await);
    let operator = page(&asked(addr, "/relays?network=clearnet&sort=relay", OPS).await);
    for (page, name) in [
        (&visitor, "What each relay offers"),
        (&operator, "What this installation has from each relay"),
    ] {
        assert_eq!(here(page), name);
        assert!(words(within(page, "list")).starts_with(name), "{name}");
    }
    for (page, other) in [(&visitor, "collection"), (&operator, "directory")] {
        assert!(has_link(
            page,
            &format!("/relays?network=clearnet&view={other}")
        ));
    }
}

// Property: the command under the list has every filter of the request, so it prints the same relays. Source of truth: the
// options of `relay list` in docs/spec/cli.md#relay, by hand.
#[tokio::test]
async fn the_command_has_each_filter() {
    let db = watched().await;
    let addr = serve(&db).await;
    let given = [
        ("scope", "known"),
        ("state", "active,dormant"),
        ("health", "up"),
        ("socket", "connected,probe"),
        ("network", "clearnet"),
        ("nip", "77"),
        ("software", "strfry"),
        ("requires", "auth"),
        ("writes", "kept,stored"),
        ("country", "DE"),
        ("q", "example"),
        ("sort", "relay"),
    ];
    let query = given
        .map(|(name, value)| format!("{name}={value}"))
        .join("&");
    let found = page(&asked(addr, &format!("/relays?{query}"), OPS).await);
    let command = found
        .iter()
        .find(|t| t.text.starts_with("bigbrotr relay list"))
        .unwrap();
    for (name, value) in given {
        let option = format!("--{name} {value}");
        assert!(command.text.contains(&option), "{option}: {}", command.text);
    }
}

// Property (`web::directory_presets_and_form`): each ready filter is a link that `/v1/relays` accepts, and so is each
// value of a filter on what a relay declares; the ticked rows go to the comparison as `r=`, each with the whole address of its
// relay. Source of truth: docs/spec/web.md#relay-list and the status of the document.
#[tokio::test]
async fn directory_presets_and_form() {
    let db = watched().await;
    let addr = serve(&db).await;
    let found = page(&asked(addr, "/relays?view=directory", OPS).await);
    let from = found.iter().position(|t| t.is("presets")).unwrap();
    let end = found[from..].iter().position(|t| t.name == "/nav").unwrap();
    let links = &found[from..from + end];
    let presets: Vec<(&str, &str)> = links
        .iter()
        .filter_map(|t| Some((t.text.as_str(), t.get("href")?)))
        .collect();
    let wanted = [
        ("Tor", "network=tor"),
        ("NIP-77 tested", "nip=77"),
        ("Search (NIP-50)", "nip=50"),
        ("Paid", "requires=payment"),
        ("Largest", "sort=events_30d"),
    ];
    for (name, query) in wanted {
        let link = format!("/relays?view=directory&{query}");
        assert!(presets.contains(&(name, &link)), "{name}: {presets:?}");
    }
    assert_eq!(presets.len(), wanted.len());
    let declared = [
        "requires=auth",
        "software=strfry",
        "nip=42",
        "nip=45",
        "software=khatru&writes=kept",
    ];
    for query in wanted.map(|(_, query)| query).into_iter().chain(declared) {
        let answer = asked(addr, &format!("/v1/relays?{query}"), OPS).await;
        assert_eq!(answer.status, 200, "{query}");
    }
    for query in &declared[..4] {
        assert!(
            has_link(&found, &format!("/relays?view=directory&{query}")),
            "{query}: {:?}",
            hrefs(&found)
        );
    }
    // a filter that the page has no list of stands on it while the request has it
    for (query, word) in [("writes=kept", "kept"), ("socket=backoff", "backoff")] {
        let target = format!("/relays?view=directory&{query}");
        let filtered = page(&asked(addr, &target, OPS).await);
        assert!(filtered.iter().any(|t| t.text == word), "{query}");
        assert!(!found.iter().any(|t| t.text == word), "{query}");
    }

    let form = found
        .iter()
        .position(|t| t.name == "form" && t.is("listform"))
        .unwrap();
    assert_eq!(found[form].get("action"), Some("/relays/compare"));
    assert_ne!(found[form].get("method"), Some("post"));
    let end = found[form..]
        .iter()
        .position(|t| t.name == "/form")
        .unwrap();
    let boxes = found[form..form + end].iter();
    let boxes = boxes.filter(|t| t.get("type") == Some("checkbox"));
    let boxes: Vec<(&str, &str)> = boxes
        .map(|t| (t.get("name").unwrap(), t.get("value").unwrap()))
        .collect();
    assert_eq!(boxes.len(), list(&found).len());
    assert!(boxes.contains(&("r", ONION)) && boxes.iter().all(|(name, _)| *name == "r"));
    let ticked = asked(
        addr,
        "/relays/compare?r=wss%3A%2F%2Fr1.example&r=wss%3A%2F%2Fr2.example",
        OPS,
    );
    let ticked = words(&page(&ticked.await));
    assert!(ticked.contains("2 relays side by side"), "{ticked}");
}

// Property: the pages of the list follow each other in one order and hold each relay once, the size of a page and a part
// of a host stay in every link, an empty field of the form is no filter, a space around a part of a host is none of it and
// the file has the relays of the page, and a filter that no relay has says so. Source of truth: the 23 relays of
// `watched`, by hand.
#[tokio::test]
async fn relay_list_pages() {
    let db = watched().await;
    let addr = serve(&db).await;
    let mut target = "/relays?view=directory&scope=known&q=&limit=5".to_owned();
    let mut seen: Vec<String> = Vec::new();
    loop {
        let found = page(&asked(addr, &target, OPS).await);
        let of_page = list(&found);
        assert!(of_page.len() <= 5);
        seen.extend(of_page.into_iter().map(|(url, _)| url));
        let next = found.iter().find(|t| t.text == "Next page");
        let Some(next) = next else {
            assert!(words(&found).contains("the end of the list"));
            let first = found.iter().find(|t| t.text == "First page").unwrap();
            let first = first.get("href").unwrap();
            assert!(
                first.contains("limit=5") && !first.contains("cursor="),
                "{first}"
            );
            break;
        };
        target = next.get("href").unwrap().to_owned();
        assert!(target.contains("limit=5") && target.contains("sort=") && !target.contains("q="));
    }
    let mut once = seen.clone();
    once.sort();
    once.dedup();
    assert_eq!((seen.len(), once.len()), (23, 23), "{seen:?}");
    let known = page(&asked(addr, "/relays?scope=known&limit=100", OPS).await);
    let known = list(&known);
    assert_eq!(cell(row(&known, ALIAS), "state"), "alias");
    let since: String = db
        .postgres()
        .query_one(
            "SELECT to_char(at AT TIME ZONE 'UTC', 'YYYY-MM-DD') FROM relay_state_log WHERE relay = 19",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        cell(row(&known, "wss://r19.example"), "state"),
        format!("dormant down since {since}")
    );

    let part = page(&asked(addr, "/relays?q=r1.example", OPS).await);
    let field = part.iter().find(|t| t.get("id") == Some("f-q")).unwrap();
    assert_eq!(field.get("value"), Some("r1.example"));
    assert_eq!(list(&part).len(), 2);
    let spaced = page(&asked(addr, "/relays?q=%20r1.example%20", OPS).await);
    assert_eq!(list(&spaced).len(), 2);
    let links = hrefs(&spaced);
    let csv = links.iter().find(|href| href.ends_with("&format=csv"));
    let file = asked(addr, csv.unwrap(), OPS).await;
    assert_eq!(file.text().split_terminator("\r\n").count(), 1 + 2);
    let none = page(&asked(addr, "/relays?q=nowhere", OPS).await);
    assert!(words(&none).contains("No relay here has all of these filters"));
    for wrong in [
        "/relays?limit=501",
        "/relays?view=map",
        "/relays?wrong=1",
        "/relays?sort=fast",
    ] {
        assert_eq!(asked(addr, wrong, OPS).await.status, 400, "{wrong}");
    }
}

// Property: before the first closed day the collection says once that the daily counts are not here yet, and has no
// column of them; every relay still has its row. Source of truth: docs/spec/web.md#relay-list, and the first hour of
// `first_day`, by hand.
#[tokio::test]
async fn relay_list_before_the_first_closed_day() {
    let db = first_hour().await;
    let addr = serve(&db).await;
    let doc = asked(addr, "/v1/relays?limit=50", OPS).await.ok();
    let items = doc["items"].as_array().unwrap();
    assert!(!items.is_empty());
    assert!(items.iter().all(|item| item["events_30d"].is_null()));
    let found = page(&asked(addr, "/relays?view=collection", OPS).await);
    let rows = list(&found);
    assert_eq!(rows.len(), items.len());
    let labels = labels(&rows);
    assert!(!labels.contains(&"events seen, 30 d"), "{labels:?}");
    assert!(!labels.contains(&"on no other relay"), "{labels:?}");
    let says = words(within(&found, "list"));
    let once =
        "With no value here: events seen, 30 d; on no other relay. not yet: after the next count";
    assert_eq!(
        says.matches("not yet: after the next count").count(),
        1,
        "{says}"
    );
    assert!(says.contains(once), "{says}");
}

// Property: the SQL of the closed part gives the relays of the page, the aliases among them, and a list with a filter that
// SQL does not have here names none. Source of truth: the rows that ClickHouse gives for the SQL, and `/v1/relays`.
#[tokio::test]
async fn relay_list_sql_is_the_list() {
    let db = watched().await;
    // the import has a pseudo relay, which is no relay of the registry
    let logged = "INSERT INTO relay_state_log (relay, at, from_state, to_state, health, reason) \
        SELECT id, now64(3), 'active', multiIf(id = 22, 'alias', id IN (19, 20), 'dormant', 'active'), if(id = 7, 'down', 'up'), 'x' \
        FROM relays FINAL WHERE network != 'import'";
    crate::world::ch(&db, logged).await;
    let addr = serve(&db).await;
    for query in [
        "",
        "scope=known",
        "scope=known&state=alias",
        "state=dormant",
        "network=tor",
    ] {
        let found = page(&asked(addr, &format!("/relays?{query}"), OPS).await);
        let mut texts = found.iter().map(|t| t.text.as_str());
        let sql = texts.find(|text| text.starts_with("SELECT url"));
        let sql = sql.unwrap_or_else(|| panic!("no SQL: {query}"));
        let rows: Vec<String> = db
            .clickhouse()
            .query(&format!(
                "SELECT url FROM ({})",
                sql.replace("bb.", &format!("{}.bb_", db.name()))
            ))
            .fetch_all()
            .await
            .unwrap();
        let doc = json(addr, &format!("/v1/relays?sort=relay&limit=100&{query}")).await;
        let items = doc["items"].as_array().unwrap().iter();
        let mut wanted: Vec<&str> = items.map(|item| item["relay"].as_str().unwrap()).collect();
        wanted.sort_unstable();
        assert_eq!(rows, wanted, "{query}: {sql}");
    }
    let store = db.store_as(&db.reader().await).await;
    let core = query_storing(&db, store, KindPolicy::all(Level::Skip)).await;
    let pages = web::with_api(web::pages());
    let off = start(private(&db, core).await, http::api(), pages).await;
    for (addr, query) in [
        // the view says `up` of r4, which refuses, and of r6, whose check is too old
        (addr, "health=up"),
        (addr, "nip=77"),
        (addr, "q=r1"),
        (addr, "requires=auth"),
        (off, "scope=collected"),
    ] {
        let found = page(&asked(addr, &format!("/relays?{query}"), OPS).await);
        assert!(
            !found.iter().any(|t| t.text.starts_with("SELECT url")),
            "{query}"
        );
    }
}

// Property: the filter on a relay with a secret path leads to that relay, and its text hides the path. Source of truth: the
// address of the request, and docs/spec/api.md#access for the `/…` form.
#[tokio::test]
async fn relay_filter_with_a_secret_path() {
    let db = watched().await;
    let path = "0123456789abcdef".repeat(4);
    let target = format!("/relays?relay=wss://r1.example/{path}");
    let found = page(&asked(serve(&db).await, &target, OPS).await);
    let here = "/relays?relay=wss:%2F%2Fr1.example%2F".to_owned() + &path;
    let link = found.iter().position(|t| t.get("href") == Some(&here));
    let link = link.unwrap_or_else(|| panic!("no {here}: {:?}", hrefs(&found)));
    assert!(words(&found[link..=link + 1]).contains("wss://r1.example/…"));
}
