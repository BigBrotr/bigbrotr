//! No link leads to nothing (docs/spec/web.md#access): a crawl of every page that a page names.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::sync::{Arc, LazyLock};

use bigbrotr_core::doc::{QUESTIONS, RouteAccess};
use bigbrotr_query::LOOK;
use bigbrotr_serve::{http, web};
use bigbrotr_store::testkit::TempDb;
use serde_json::Value;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::common::{OPS, asked, get, keeping, start};
use crate::first_day::{collecting, first_hour};
use crate::markup::{Tag, tags};
use crate::story::story;
use crate::watched::words;

/// So many addresses of one form are asked: another event, or another filter, has the links of the first ones.
const OF_A_FORM: usize = 2;

/// The page that answers an address: its first part, the number of the others, and the names of its parameters.
fn form(target: &str) -> String {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut names: Vec<&str> = query
        .split('&')
        .map(|pair| pair.split('=').next().unwrap_or_default())
        .collect();
    names.sort_unstable();
    names.dedup();
    let mut parts = path.trim_start_matches('/').split('/');
    let first = parts.next().unwrap_or_default();
    // each filter of the list of relays and each parameter of a question joins every other one: each pair of them is asked
    if ["relays", "stats"].contains(&first) {
        names.truncate(2);
    }
    // a question is a page of its own, and no id
    let page = match first {
        "stats" => path.to_owned(),
        _ => format!("/{first}{}", "/…".repeat(parts.count())),
    };
    format!("{page}?{}", names.join("&"))
}

/// Follows every link of this site from the home on, as an operator or as a visitor, and gives the paths that answered.
async fn crawl(addr: SocketAddr, is_operator: bool) -> BTreeSet<String> {
    let mut asked = BTreeSet::new();
    let (mut seen, mut forms) = (BTreeSet::new(), BTreeMap::new());
    // as many requests as one address may have at once
    let places = Arc::new(Semaphore::new(4));
    let mut level = vec![("/".to_owned(), "the start".to_owned())];
    while !level.is_empty() {
        let mut asks = JoinSet::new();
        for (href, from) in level.drain(..) {
            let target = href.split('#').next().unwrap_or_default().to_owned();
            if !target.starts_with('/') || !seen.insert(target.clone()) {
                continue;
            }
            let of_form: &mut usize = forms.entry(form(&target)).or_default();
            *of_form += 1;
            if *of_form <= OF_A_FORM {
                let path = target.split('?').next().unwrap_or_default();
                asked.insert(path.to_owned());
                let places = Arc::clone(&places);
                asks.spawn(async move {
                    let _place = places.acquire_owned().await.unwrap();
                    (links(addr, &target, &from, is_operator).await, target)
                });
            }
        }
        while let Some(done) = asks.join_next().await {
            let (links, from) = done.unwrap();
            level.extend(links.into_iter().map(|href| (href, from.clone())));
        }
    }
    asked
}

/// The routes that no page links: two forms, and two files that a crawler asks for by their names.
const UNLINKED: [&str; 4] = ["/go", "/logout", "/robots.txt", "/sitemap.xml"];

/// Whether `route`, `/relays/{*url}`, answers `path`.
fn answers(route: &str, path: &str) -> bool {
    let (mut route, mut path) = (route.split('/'), path.split('/'));
    loop {
        match (route.next(), path.next()) {
            (None, None) => return true,
            (Some(part), Some(own)) if part.starts_with("{*") => return !own.is_empty(),
            (Some(part), Some(own)) if part == own => {}
            (Some(part), Some(own)) if part.starts_with('{') && !own.is_empty() => {}
            _ => return false,
        }
    }
}

/// The crawl of `db` for a reader, over a serve that keeps its answers as an installed one: a page and the documents that it
/// names are one read. It meets each page of this build that the reader can open.
async fn every_link(db: &TempDb, is_operator: bool) {
    let pages = web::with_api(web::pages());
    let routes = pages.marks().to_vec();
    let addr = start(keeping(db, LOOK).await, http::api(), pages).await;
    let asked = crawl(addr, is_operator).await;
    for (route, access) in routes {
        let is_there = match access {
            _ if UNLINKED.contains(&&*route) => false,
            RouteAccess::Ops => is_operator,
            // who is logged in has no link to the login
            _ => route != "/login" || !is_operator,
        };
        let is_met = asked.iter().any(|path| answers(&route, path));
        assert_eq!(is_met, is_there, "{route}: {asked:?}");
    }
}

/// The documents that the fold "Cite, download, query" names after its source lines.
fn twins(found: &[Tag]) -> impl Iterator<Item = &str> {
    let lines = found.split(|t| t.is("twin")).skip(1);
    let links = lines.filter_map(|line| {
        let line = line.split(|t| t.name == "/p").next()?;
        line.iter().find_map(|t| t.get("href"))
    });
    links.filter(|href| href.starts_with("/v1/"))
}

/// The names of the fields and the parameters of the API that are no word: `created_at`.
static NAMES: LazyLock<BTreeSet<String>> = LazyLock::new(|| {
    fn add(value: &Value, names: &mut BTreeSet<String>) {
        if let Some(fields) = value["properties"].as_object() {
            names.extend(fields.keys().cloned());
        }
        if value["in"].is_string() {
            names.extend(value["name"].as_str().map(str::to_owned));
        }
        let parts = value.as_object().into_iter().flat_map(|of| of.values());
        let parts = parts.chain(value.as_array().into_iter().flatten());
        parts.for_each(|part| add(part, names));
    }
    let mut names = BTreeSet::new();
    let api = serde_json::from_str(&http::api().openapi()).unwrap();
    add(&api, &mut names);
    names.retain(|name| name.contains('_'));
    assert!(names.contains("created_at"), "{names:?}");
    names
});

/// The internal names (`created_at`, `bb.kind_day`) that a reader sees with every part of the page closed. A form of the
/// API, a command and a file have them in `code` and `pre`; a value of a closed list, `refused_size`, is no name.
fn names_in_sight(found: &[Tag]) -> Vec<&str> {
    let mut within = 0;
    let mut names = Vec::new();
    for tag in found {
        match tag.name.as_str() {
            "details" | "form" | "code" | "pre" => within += 1,
            "/details" | "/form" | "/code" | "/pre" => within -= 1,
            _ => {}
        }
        if within == 0 {
            let is_part = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '.';
            let words = tag.text.split(|c| !is_part(c));
            names.extend(words.filter(|word| word.starts_with("bb.") || NAMES.contains(*word)));
        }
    }
    names
}

/// A block where HTML allows none: in a `<span>`, which holds text, or in a `<summary>`, which holds text or one heading.
pub(crate) fn out_of_place(tags: &[Tag]) -> Option<&Tag> {
    const BLOCKS: [&str; 18] = [
        "article", "details", "div", "dl", "fieldset", "figure", "form", "h1", "h2", "h3", "nav",
        "ol", "p", "pre", "section", "table", "ul", "aside",
    ];
    let (mut spans, mut summaries) = (0, 0);
    tags.iter().find(|tag| {
        match tag.name.as_str() {
            "span" => spans += 1,
            "/span" => spans -= 1,
            "summary" => summaries += 1,
            "/summary" => summaries -= 1,
            name if BLOCKS.contains(&name) => {
                return spans > 0 || summaries > 0 && !["h2", "h3"].contains(&name);
            }
            _ => {}
        }
        false
    })
}

/// The kinds that a page names in sight, "kind 7 reaction", with no link to the page of the kind. A chart, a choice, the
/// title of the page and its answer name what they are of, and the closed parts and the forms are no place for a link.
pub(crate) fn kinds_without_a_link(tags: &[Tag]) -> Vec<String> {
    const ASIDE: [&str; 8] = ["head", "svg", "nav", "h1", "details", "form", "code", "pre"];
    let mut depth = 0;
    let (mut href, mut is_answer, mut is_meaning) = (None, false, false);
    // each character with the link that it is a part of
    let mut seen: Vec<(char, Option<&str>)> = Vec::new();
    for tag in tags {
        match tag.name.as_str() {
            "a" => href = tag.get("href"),
            "/a" => href = None,
            "p" => is_answer = tag.is("ans") || tag.is("also") || tag.is("chart-y"),
            "/p" => is_answer = false,
            // the closed text behind the "i" of a title: a sentence of the document, word for word
            "div" if tag.is("pop") => is_meaning = true,
            "/div" => is_meaning = false,
            name if ASIDE.contains(&name) => depth += 1,
            name if name
                .strip_prefix('/')
                .is_some_and(|name| ASIDE.contains(&name)) =>
            {
                depth -= 1
            }
            _ => {}
        }
        // the end of a cell or of a line is the end of a number
        if !["a", "/a", "span", "/span", "b", "/b", "code", "/code"].contains(&&*tag.name) {
            seen.push((' ', None));
        }
        if depth == 0 && !is_answer && !is_meaning {
            seen.extend(tag.text.replace('\u{a0}', " ").chars().map(|c| (c, href)));
        }
    }
    let text: Vec<char> = seen.iter().map(|(c, _)| *c).collect();
    let mut alone = Vec::new();
    for at in 0..text.len() {
        let word = ["kind ", "kinds "].into_iter().find(|word| {
            let is_start = at == 0 || !text[at - 1].is_alphanumeric();
            is_start && text[at..].iter().take(word.len()).copied().eq(word.chars())
        });
        let Some(word) = word else { continue };
        let mut from = at + word.len();
        // a list of kinds: `1, 7`
        loop {
            let number: String = text[from..]
                .iter()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if number.is_empty() {
                break;
            }
            if seen[from].1 != Some(&*format!("/kinds/{number}")) {
                alone.push(format!("{word}{number}"));
            }
            from += number.len();
            if !text[from..].starts_with(&[',', ' ']) {
                break;
            }
            from += 2;
        }
    }
    alone
}

/// The name of each page with one address (docs/spec/web.md#names); a page of the statistics has that of its question.
fn name_of(path: &str) -> Option<&'static str> {
    const PAGES: [(&str, &str); 16] = [
        ("/relays", "Relays"),
        ("/relays/compare", "Compare relays"),
        ("/map", "Relays by country and network"),
        ("/events", "Events"),
        ("/kinds", "Kinds"),
        ("/stats", "Statistics"),
        ("/stats/summary", "How did the main numbers change?"),
        ("/coverage", "Coverage"),
        ("/rank", "Ranking"),
        ("/about", "About"),
        ("/status", "Status"),
        ("/config", "Configuration"),
        ("/login", "Operator login"),
        ("/docs", "HTTP API"),
        ("/docs/methods", "How it is counted"),
        ("/docs/problems", "Error types"),
    ];
    let page = PAGES.iter().find(|(own, _)| *own == path);
    let question = || {
        let of = path.strip_prefix("/stats/")?.replace('-', "_");
        QUESTIONS.iter().find(|question| question.name == of)
    };
    page.map(|(_, name)| *name)
        .or_else(|| Some(question()?.asks))
}

/// The links of the page `target` that lead to another page as a whole and have other words than its name, or its name, a
/// colon and what it answers. One with a filter or an anchor leads to a view and says what that has, and one to the page
/// itself is a choice of it. A tab stands under its name, the verdict says the state, and the label of a number the number.
fn other_names(target: &str, tags: &[Tag]) -> Vec<String> {
    let own = target.split('?').next();
    let mut other = Vec::new();
    let mut within = "";
    for (at, tag) in tags.iter().enumerate() {
        match tag.name.as_str() {
            "nav" | "p" if tag.is("tabs") || tag.is("fig-label") => within = &tag.name,
            name if name.strip_prefix('/') == Some(within) => within = "",
            _ => {}
        }
        let path = tag
            .get("href")
            .filter(|_| tag.name == "a" && within.is_empty() && !tag.is("verdict"));
        let Some(name) = path.filter(|path| Some(*path) != own).and_then(name_of) else {
            continue;
        };
        let words = tags[at..].iter().take_while(|tag| tag.name != "/a");
        let words: String = words.map(|tag| tag.text.as_str()).collect();
        let words = words.replace('\u{a0}', " ");
        let rest = words.trim().strip_prefix(name);
        if !rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(": ")) {
            other.push(format!("{words:?} for {name:?}"));
        }
    }
    other
}

/// The addresses that the answer of `target`, a link of the page `from`, leads to.
async fn links(addr: SocketAddr, target: &str, from: &str, is_operator: bool) -> Vec<String> {
    let answer = if is_operator {
        asked(addr, target, OPS).await
    } else {
        get(addr, target).await
    };
    // a file of the design system is no text
    let text = String::from_utf8_lossy(&answer.body);
    let status = answer.status;
    assert!(status < 400, "{target}, a link of {from}: {status}: {text}");
    let kind = answer.header("content-type").unwrap_or_default();
    let mut links: Vec<String> = Vec::new();
    if kind.starts_with("text/html") {
        let found = tags(&text);
        // a link to a part of the page has one place to go
        let mut ids = BTreeSet::new();
        let mut all = found.iter().filter_map(|t| t.get("id"));
        let twice = all.find(|id| !ids.insert(*id));
        assert!(twice.is_none(), "{target}: {twice:?}");
        // blocks of one document have one source line between them
        let lines = found.split(|t| t.is("src")).skip(1);
        let of: Vec<&str> = lines
            .filter_map(|line| {
                let line = line.split(|t| t.name == "/div").next()?;
                line.iter().find_map(|t| t.get("href"))
            })
            .chain(twins(&found))
            .collect();
        let documents: BTreeSet<&&str> = of.iter().collect();
        assert_eq!(documents.len(), of.len(), "{target}: {of:?}");
        // the reference of the API and the page of the configuration are lists of names
        if !["/docs", "/config"].iter().any(|of| target.starts_with(of)) {
            let names = names_in_sight(&found);
            assert!(names.is_empty(), "{target}: {names:?}");
            // the kind that the address names is what the page is of
            let mut kinds = kinds_without_a_link(&found);
            kinds.retain(|kind| {
                let number = kind.rsplit(' ').next();
                !target
                    .split(['/', '?', '&', '=', ','])
                    .any(|part| Some(part) == number)
            });
            assert!(kinds.is_empty(), "{target}: {kinds:?}");
        }
        let other = other_names(target, &found);
        assert!(other.is_empty(), "{target}: {other:?}");
        let wrong = out_of_place(&found);
        assert!(wrong.is_none(), "{target}: {wrong:?} is out of place");
        links.extend(
            found
                .iter()
                .filter_map(|t| t.get("href"))
                .map(str::to_owned),
        );
    }
    links.extend(answer.header("location").map(str::to_owned));
    links
}

// Property (`web::every_link_leads_somewhere`): no link of any page that a reader can reach from the home answers an
// error, on a small record and in the first hour, for a visitor and for an operator; the crawl meets each page of this
// build, and none names one document in two source lines, has an id twice, or shows an internal name outside its closed
// parts; a link to a page has the name of that page; each kind that a page names is a link to the page of the kind (`web::kind_links`), and a `<summary>` and a
// `<span>` hold what HTML allows there. Each test is a whole crawl for its reader, side by side with the others. Source of truth: the answers
// themselves, the routes of the build, docs/spec/web.md#names, #text, "An internal name", and #pages, "Links", and the content
// models of `summary` and `span` in the HTML standard (phrasing content; in a summary also one heading).
#[tokio::test]
async fn every_link_leads_somewhere_for_a_visitor() {
    every_link(&small().await, false).await;
}

#[tokio::test]
async fn every_link_leads_somewhere_for_an_operator() {
    every_link(&small().await, true).await;
}

#[tokio::test]
async fn every_link_leads_somewhere_in_the_first_hour() {
    let first = first_hour().await;
    tokio::join!(every_link(&first, false), every_link(&first, true));
}

/// A record with a page of each kind.
async fn small() -> TempDb {
    let small = story("mara", "a text").await;
    crate::author::listed(&small).await;
    collecting(&small).await;
    small
}

// Property: a page that refuses a value names each one with a whole clause, and has a link to the same address without
// them, which answers. Source of truth: the `errors` that the page holds as JSON or that the document of the same address
// gives, and the answers themselves.
#[tokio::test]
async fn a_refused_value_leads_out() {
    let db = small().await;
    let addr = start(crate::common::app(&db).await, http::api(), web::pages()).await;
    for (target, wrong, rest) in [
        (
            "/relays?network=x&limit=10",
            &["network"][..],
            "/relays?limit=10",
        ),
        ("/relays?limit=0", &["limit"], "/relays"),
        ("/relays?nothing=1", &["nothing"], "/relays"),
        (
            "/coverage?network=x&nothing=1",
            &["network", "nothing"],
            "/coverage",
        ),
        ("/kinds?nothing=1", &["nothing"], "/kinds"),
        ("/rank?limit=x", &["limit"], "/rank"),
        (
            "/stats/events?since=2026-13&period=month",
            &["since"],
            "/stats/events?period=month",
        ),
        (
            "/stats/events?kinds=1&family=note",
            &["family"],
            "/stats/events?kinds=1",
        ),
        ("/stats/events?limit=5&limit=6", &["limit"], "/stats/events"),
    ] {
        let answer = asked(addr, target, OPS).await;
        assert_eq!(answer.status, 400, "{target}: {}", answer.text());
        let page = tags(answer.text());
        let from = page.iter().position(|t| t.text.contains("cannot be read"));
        let from = from.unwrap_or_else(|| panic!("{target}: {}", answer.text()));
        let to = page[from..].iter().position(|t| t.name == "/div").unwrap();
        let notice = &page[from..from + to];
        let words = words(notice);
        for name in wrong {
            let reason = words.split_once(&format!("{name}: ")).unwrap().1;
            let is_clause = !["not ", "given ", "after "]
                .iter()
                .any(|part| reason.starts_with(part));
            assert!(is_clause, "{target}: {words}");
        }
        let out = notice
            .iter()
            .find(|t| t.text.starts_with("The same page without"));
        assert_eq!(
            out.and_then(|t| t.get("href")),
            Some(rest),
            "{target}: {words}"
        );
        assert_eq!(asked(addr, rest, OPS).await.status, 200, "{target}: {rest}");
    }
}

// Property: a command for the host stands on a page of the one who can run it, and on none of a visitor, who has the
// words that say who can. Source of truth: docs/spec/web.md#states, and
// the two pages of one address.
#[tokio::test]
async fn a_visitor_gets_no_command() {
    let db = small().await;
    let addr = start(crate::common::app(&db).await, http::api(), web::pages()).await;
    let target = "/go?q=nowhere.example";
    let both = [get(addr, target).await, asked(addr, target, OPS).await];
    let [visitor, operator] = both.map(|answer| words(&tags(answer.text())));
    let says = "the operator of this installation adds it on the host";
    assert!(
        visitor.contains(says) && operator.contains(says),
        "{visitor}"
    );
    let command = "bigbrotr relay add";
    assert!(operator.contains(command), "{operator}");
    assert!(!visitor.contains(command), "{visitor}");

    let no_census = "DELETE FROM role_status WHERE role = 'census'";
    db.postgres().batch_execute(no_census).await.unwrap();
    let addr = start(crate::common::app(&db).await, http::api(), web::pages()).await;
    let both = [
        get(addr, "/relays").await,
        asked(addr, "/relays", OPS).await,
    ];
    let [visitor, operator] = both.map(|answer| words(&tags(answer.text())));
    let says = "The census does not run, so no relay is checked from here.";
    assert!(
        visitor.contains(says) && operator.contains(says),
        "{visitor}"
    );
    let command = "docker compose";
    assert!(operator.contains(command), "{operator}");
    assert!(!visitor.contains(command), "{visitor}");

    // a walk by arrival from before the weeks that are kept
    let older = "INSERT INTO by_arrival SELECT * REPLACE (epoch - 40 * 86400000 AS epoch) FROM by_arrival LIMIT 1";
    crate::world::ch(&db, older).await;
    let now = std::time::SystemTime::now();
    let gone = bigbrotr_store::ops::rebuild::trim_arrivals(db.store(), 7, now);
    assert!(gone.await.unwrap() > 0);
    let target = "/events?sort=arrived_ms&arrived_since=2020-01-01";
    let both = [get(addr, target).await, asked(addr, target, OPS).await];
    let [visitor, operator] = both.map(|answer| words(&tags(answer.text())));
    let says = "The walk by arrival no longer goes back so far";
    assert!(
        visitor.contains(says) && operator.contains(says),
        "{visitor}"
    );
    // the document under them is what the API gives to every reader
    let ways = |text: &str| {
        text.split("The same answer as JSON")
            .next()
            .unwrap()
            .to_owned()
    };
    for command in ["bigbrotr export", "MANIFEST.json of that folder"] {
        assert!(ways(&operator).contains(command), "{operator}");
        assert!(!ways(&visitor).contains(command), "{visitor}");
    }
}
