//! What every page shares: its files, its headers, the login, and what a crawler may read.

use std::net::SocketAddr;
use std::sync::Arc;

use bigbrotr_pages::style;
use bigbrotr_serve::http::{self, App, Routes};
use bigbrotr_serve::web;
use bigbrotr_store::testkit::TempDb;

use crate::common::{OPS, READ, access, asked, bare, get, named, private, query, send, start};
use crate::world::{self, R};

/// What stands in `text` between `before` and the next `"`, each time.
pub(crate) fn quoted<'a>(text: &'a str, before: &'a str) -> impl Iterator<Item = &'a str> {
    let parts = text.split(before).skip(1);
    parts.filter_map(|part| part.split('"').next())
}

/// `public` mode over `db`.
async fn public(db: &TempDb) -> Arc<App> {
    let (operator, anonymous) = (query(db, "bigbrotr").await, query(db, "bigbrotr").await);
    let installation = named(&db.postgres_url(), None).await;
    Arc::new(App::public(access(), operator, anonymous, installation))
}

// Property: a page names files that serve has, whole, kept by a browser for a year; and another build or another name is not
// there. Source of truth: the files of `bigbrotr-pages`.
#[tokio::test]
async fn files_of_a_page() {
    let db = TempDb::unmigrated().await;
    let addr = start(bare(&db).await, Routes::default(), web::pages()).await;
    let page = get(addr, "/nothing").await;
    let mut links = quoted(page.text(), "href=\"/static/");
    let style = links.find(|link| link.ends_with(".css")).unwrap();
    let base = format!("/static/{}", style.strip_suffix("bigbrotr.css").unwrap());
    let version = format!("/static/{}-", env!("CARGO_PKG_VERSION"));
    assert!(base.starts_with(&version), "{base}");

    for (name, media, bytes) in style::FILES {
        let answer = get(addr, &format!("{base}{name}")).await;
        assert_eq!(answer.status, 200, "{name}");
        assert!(answer.body == bytes, "{name}");
        for (header, value) in [
            ("content-type", media),
            ("cache-control", "public, max-age=31536000, immutable"),
            ("x-content-type-options", "nosniff"),
        ] {
            assert_eq!(answer.header(header), Some(value), "{name}");
        }
    }
    for absent in [
        "/static/0.0.0-00000000/bigbrotr.css".to_owned(),
        format!("{base}charts.css"),
        format!("{base}../style/bigbrotr.css"),
        format!("{base}%2e%2e/bigbrotr.css"),
        base,
    ] {
        assert_eq!(get(addr, &absent).await.status, 404, "{absent}");
    }
}

/// The value of a header in the rule "Headers on every HTML response" of docs/spec/security.md#output.
fn specified(name: &str) -> &'static str {
    let rule = include_str!("../../../../docs/spec/security.md")
        .lines()
        .find(|l| l.starts_with("- Headers on every HTML response"))
        .unwrap();
    let value = rule.split(&format!("`{name}: ")).nth(1).unwrap();
    value.split('`').next().unwrap()
}

// Property: every page has exactly the three headers of the specification, whatever its status; an answer that is no page
// has no policy. Source of truth: the rule "Headers on every HTML response" of docs/spec/security.md#output, read from the
// file.
#[tokio::test]
async fn csp_on_every_html() {
    let db = TempDb::unmigrated().await;
    let addr = start(bare(&db).await, http::api(), web::pages()).await;
    for (target, status) in [
        ("/login", 200),
        ("/nothing", 404),
        ("/login?token=bbt_0", 401),
    ] {
        let page = get(addr, target).await;
        assert_eq!(page.status, status, "{target}");
        assert_eq!(
            page.header("content-type"),
            Some("text/html; charset=utf-8")
        );
        for (header, name) in [
            ("content-security-policy", "Content-Security-Policy"),
            ("x-content-type-options", "X-Content-Type-Options"),
            ("referrer-policy", "Referrer-Policy"),
        ] {
            assert_eq!(page.header(header), Some(specified(name)), "{target}");
        }
        assert!(!page.text().contains("<script") && !page.text().contains(" style="));
    }
    for other in ["/robots.txt", "/openapi.json"] {
        let answer = get(addr, other).await;
        assert_eq!(answer.header("content-security-policy"), None, "{other}");
    }
}

// Property: a browser keeps a public page for a minute and asks again with its tag; a page for a token and an error are not
// kept. Source of truth: the second table of docs/spec/web.md#speed.
#[tokio::test]
async fn a_public_page_is_kept_for_a_minute() {
    let db = TempDb::new().await;
    let addr = start(public(&db).await, http::api(), web::pages()).await;
    let first = get(addr, "/robots.txt").await;
    assert_eq!(first.header("cache-control"), Some("public, max-age=60"));
    let again = format!("if-none-match: {}", first.header("etag").unwrap());
    let again = send(addr, "GET", "/robots.txt", &[&again], "").await;
    assert_eq!((again.status, again.body.len()), (304, 0));
    for answer in [
        asked(addr, "/sitemap.xml", READ).await,
        get(addr, "/none").await,
    ] {
        assert_eq!(answer.header("cache-control"), Some("no-store"));
    }
}

// Property: without a token in `private` mode, the page and the document of the refusal name the login of a serve that has
// one. Source of truth: the answer of `/login`.
#[tokio::test]
async fn a_refusal_names_the_login_that_is_there() {
    let db = TempDb::unmigrated().await;
    for (pages, has_login) in [(web::pages(), true), (web::base(), false)] {
        let app = private(&db, query(&db, "bigbrotr").await).await;
        let addr = start(app, http::api(), pages).await;
        let is_there = asked(addr, "/login", OPS).await.status == 200;
        assert_eq!(is_there, has_login);
        for target in ["/none", "/v1/none"] {
            let answer = get(addr, target).await;
            let form = answer.text().contains("action=\"/login\"")
                || answer.text().contains("log in at /login");
            assert_eq!((answer.status, form), (401, has_login), "{target}");
        }
    }
}

/// Whether the rules of `robots`, for every crawler, let one fetch `target`: the longest rule that matches wins, and of
/// two as long as each other the one that allows (RFC 9309, 2.2.2 and 2.2.3).
fn allows(robots: &str, target: &str) -> bool {
    let matches = |rule: &str| {
        let mut rest = target;
        rule.split('*').enumerate().all(|(i, part)| {
            let at = if i == 0 {
                rest.starts_with(part).then_some(0)
            } else {
                rest.find(part)
            };
            at.is_some_and(|at| {
                rest = &rest[at + part.len()..];
                true
            })
        })
    };
    let rules = robots.lines().filter_map(|line| line.split_once(": "));
    rules
        .filter(|(name, rule)| ["Allow", "Disallow"].contains(name) && matches(rule))
        .map(|(name, rule)| (rule.len(), name == "Allow"))
        .max()
        .is_none_or(|(_, allowed)| allowed)
}

/// The addresses of the sitemap of the serve at `addr`, which are all of this serve.
async fn sitemap(addr: SocketAddr) -> Vec<String> {
    let map = get(addr, "/sitemap.xml").await;
    let media = Some("application/xml; charset=utf-8");
    assert_eq!((map.status, map.header("content-type")), (200, media));
    let parts = map.text().split("<loc>http://serve").skip(1);
    let paths = parts.map(|part| part.split('<').next().unwrap().replace("&amp;", "&"));
    paths.collect()
}

// Property: in `private` mode `/robots.txt` closes everything, without a token, and every answer says so in its header; in
// `public` mode the two agree on the pages of events and keys, and the sitemap holds the open pages and one page for each
// collected relay with no secret path. Source of truth: the table of docs/spec/web.md#crawlers and the registry written
// here.
#[tokio::test]
async fn robots_and_noindex() {
    let db = TempDb::new().await;
    crate::recorded::canon_loader(&db).await;
    let secret = format!("wss://c.example/{}", "5e".repeat(32));
    let relays = [
        R::active(1, "wss://b.example", 1, "up"),
        R::active(2, "wss://a.example/x&y", 2, "down"),
        R::active(3, &secret, 3, "up"),
        R::active(4, "wss://d.example", 4, "up").state("excluded"),
    ];
    world::registry(&db, &relays).await;

    let app = private(&db, query(&db, "bigbrotr").await).await;
    let addr = start(app, http::api(), web::pages()).await;
    let robots = get(addr, "/robots.txt").await;
    assert_eq!(robots.text(), "User-agent: *\nDisallow: /\n");
    for target in ["/robots.txt", "/v1/events", "/login", "/none"] {
        for answer in [get(addr, target).await, asked(addr, target, OPS).await] {
            let tag = answer.header("x-robots-tag");
            assert_eq!(tag, Some("noindex, nofollow"), "{target}");
        }
    }
    assert_eq!(asked(addr, "/sitemap.xml", OPS).await.status, 404);

    let addr = start(public(&db).await, http::api(), web::pages()).await;
    let robots = get(addr, "/robots.txt").await;
    let robots = robots.text();
    let map = "\nSitemap: http://serve/sitemap.xml\n";
    assert!(robots.contains(map), "{robots}");
    let paths = sitemap(addr).await;
    for path in &paths {
        assert!(allows(robots, path), "{path}: {robots}");
        assert!(!allows(robots, &format!("{path}?order=url")), "{path}");
        assert_eq!(get(addr, path).await.header("x-robots-tag"), None, "{path}");
    }
    let of_relays: Vec<&String> = paths.iter().filter(|p| p.starts_with("/relay/")).collect();
    assert_eq!(
        of_relays,
        ["/relay/wss/a.example/x&y", "/relay/wss/b.example"]
    );
    for path in [
        "/events",
        "/event/x",
        "/pubkeys",
        "/pubkey/x",
        "/search?q=1",
        "/v1/events",
    ] {
        assert!(!allows(robots, path), "{path}: {robots}");
        let answer = get(addr, path).await;
        assert_eq!(answer.header("x-robots-tag"), Some("noindex"), "{path}");
    }
    let other = get(addr, "/eventsource").await;
    assert_eq!(other.header("x-robots-tag"), None);
}
