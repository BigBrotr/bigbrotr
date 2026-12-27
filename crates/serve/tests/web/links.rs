//! No link leads to nothing (docs/spec/web.md#access): a crawl of every page that a page names.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::sync::{Arc, LazyLock};

use bigbrotr_serve::http;
use bigbrotr_store::testkit::TempDb;
use serde_json::Value;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::common::{OPS, asked, get};
use crate::first_day::{collecting, first_hour, serve};
use crate::markup::{Tag, tags};
use crate::story::story;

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

/// Follows every link of this site from the home on, as an operator or as a visitor, and gives the forms of the addresses.
async fn crawl(addr: SocketAddr, is_operator: bool) -> BTreeSet<String> {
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
    forms.into_keys().collect()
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
        }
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
// parts. Source of truth: the answers themselves, and docs/spec/web.md#text, "An internal name".
#[tokio::test]
async fn every_link_leads_somewhere() {
    let small = story("mara", "a text").await;
    crate::author::listed(&small).await;
    collecting(&small).await;
    let first = first_hour().await;
    let every = async |db: &TempDb| {
        let addr = serve(db).await;
        for is_operator in [false, true] {
            let forms = crawl(addr, is_operator).await;
            let has = |form: &str| forms.iter().any(|of| of.starts_with(form));
            for page in [
                "/?",
                "/events?",
                "/events/…?",
                "/authors/…?",
                "/coverage?",
                "/map?",
                "/stats?",
                "/stats/summary?",
                "/stats/events?",
                "/stats/authors?",
                "/stats/author-volume?",
                "/stats/replication?",
                "/stats/delay?",
                "/stats/deletions?",
                "/about?",
                "/relays?",
                "/relays/…?",
                "/relays/…/…?",
                "/relays/…/…?view",
            ] {
                assert!(has(page), "{page}: {forms:?}");
            }
            let of_operator = has("/status?") && has("/config?");
            assert_eq!(of_operator, is_operator, "{forms:?}");
        }
    };
    tokio::join!(every(&small), every(&first));
}
