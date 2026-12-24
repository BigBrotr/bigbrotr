//! No link leads to nothing (docs/spec/web.md#access): a crawl of every page that a page names.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::SocketAddr;

use bigbrotr_store::testkit::TempDb;

use crate::common::{OPS, asked, get};
use crate::first_day::{first_hour, serve};
use crate::markup::tags;
use crate::story::story;

/// So many addresses of one form are asked: another event, or another filter, has the links of the first ones.
const OF_A_FORM: usize = 3;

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
    format!("/{first}{}?{}", "/…".repeat(parts.count()), names.join("&"))
}

/// Follows every link of this site from the home on, as an operator or as a visitor.
async fn crawl(addr: SocketAddr, is_operator: bool) -> BTreeSet<String> {
    let (mut seen, mut forms) = (BTreeSet::new(), BTreeMap::new());
    let mut todo = VecDeque::from([("/".to_owned(), "the start".to_owned())]);
    while let Some((href, from)) = todo.pop_front() {
        let target = href.split('#').next().unwrap_or_default().to_owned();
        if !target.starts_with('/') || !seen.insert(target.clone()) {
            continue;
        }
        let of_form: &mut usize = forms.entry(form(&target)).or_default();
        *of_form += 1;
        if *of_form > OF_A_FORM {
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
        if answer
            .header("content-type")
            .is_some_and(|t| t.starts_with("text/html"))
        {
            let page = tags(answer.text());
            let links = page.iter().filter_map(|tag| tag.get("href"));
            todo.extend(links.map(|href| (href.to_owned(), target.clone())));
        }
    }
    forms.into_keys().collect()
}

// Property (`web::every_link_leads_somewhere`): no link of any page that a reader can reach from the home answers an
// error, on a small record and in the first hour, for a visitor and for an operator; the crawl meets each page of this
// build. Source of truth: the answers themselves.
#[tokio::test]
async fn every_link_leads_somewhere() {
    let small = story("mara", "a text").await;
    crate::author::listed(&small).await;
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
                "/about?",
            ] {
                assert!(has(page), "{page}: {forms:?}");
            }
            let of_operator = has("/status?") && has("/config?");
            assert_eq!(of_operator, is_operator, "{forms:?}");
        }
    };
    tokio::join!(every(&small), every(&first));
}
