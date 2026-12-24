//! No link leads to nothing (docs/spec/web.md#access): a crawl of every page that a page names.

use std::collections::{BTreeSet, VecDeque};
use std::net::SocketAddr;

use crate::common::{OPS, asked, get};
use crate::first_day::{first_hour, serve};
use crate::markup::tags;
use crate::story::story;

/// The address without the values of its parameters: one page of each form is enough.
fn form(href: &str) -> String {
    let (path, query) = href.split_once('?').unwrap_or((href, ""));
    let mut names: Vec<&str> = query
        .split('&')
        .map(|pair| pair.split('=').next().unwrap_or_default())
        .collect();
    names.sort_unstable();
    names.dedup();
    format!("{path}?{}", names.join("&"))
}

/// Follows every link of this site from the home on, as an operator or as a visitor.
async fn crawl(addr: SocketAddr, is_operator: bool) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut todo = VecDeque::from([("/".to_owned(), "the start".to_owned())]);
    while let Some((href, from)) = todo.pop_front() {
        let target = href.split('#').next().unwrap_or_default().to_owned();
        if !target.starts_with('/') || !seen.insert(form(&target)) {
            continue;
        }
        let answer = if is_operator {
            asked(addr, &target, OPS).await
        } else {
            get(addr, &target).await
        };
        assert!(
            answer.status < 400,
            "{target}, a link of {from}: {}: {}",
            answer.status,
            answer.text()
        );
        if let Some(to) = answer.header("location") {
            todo.push_back((to.to_owned(), target.clone()));
        }
        if answer.header("content-type").is_some_and(|t| t.starts_with("text/html")) {
            let page = tags(answer.text());
            let links = page.iter().filter_map(|tag| tag.get("href"));
            todo.extend(links.map(|href| (href.to_owned(), target.clone())));
        }
    }
    seen
}

// Property (`web::every_link_leads_somewhere`): no link of any page that a reader can reach from the home answers an
// error, on a small record and in the first hour, for a visitor and for an operator; the crawl meets each page of this
// build. Source of truth: the answers themselves.
#[tokio::test]
async fn every_link_leads_somewhere() {
    let small = story("mara", "a text").await;
    crate::author::listed(&small).await;
    for db in [small, first_hour().await] {
        let addr = serve(&db).await;
        for is_operator in [false, true] {
            let seen = crawl(addr, is_operator).await;
            let has = |start: &str| seen.iter().any(|path| path.starts_with(start));
            for page in ["/events?", "/events/", "/authors/", "/coverage?", "/map?", "/about?"] {
                assert!(has(page), "{page}: {seen:?}");
            }
            assert_eq!(has("/status?") && has("/config?"), is_operator, "{seen:?}");
        }
    }
}
