//! The frame of a page as a reader and a crawler get it: the context line, the text to share, the headers.

use std::net::SocketAddr;
use std::sync::Arc;

use askama::Template;
use axum::routing::get as on_get;
use bigbrotr_serve::http::{self, App};
use bigbrotr_serve::web::{self, Html, Page, Place, Share, Visit};
use bigbrotr_store::pg::rows::governor;
use bigbrotr_store::testkit::TempDb;

use crate::common::{
    Answer, CONFIG_HASH, OPS, READ, access, asked, get, named, private, query, send, start, tick,
};
use crate::markup::{Tag, tags, within};
use crate::recorded::canon_loader;
use crate::world::{self, R};

/// 2026-12-09 10:42:17 UTC.
const AS_OF_MS: i64 = 1_796_812_937_104;
const CARD: &str = "1,294 of 1,482 collected relays covered 2026-11 & \"more\".";

#[derive(Template)]
#[template(
    source = r#"{% extends "base.html" %}{% block main %}<h1>A page</h1>{% endblock %}"#,
    ext = "html"
)]
struct Probe {
    page: Page,
}

/// A page with data of `as_of_ms`, mounted where the page of `path` will be.
fn probe(visit: &Visit, path: &str, as_of_ms: i64) -> Html {
    Html::of(&Probe {
        page: Page {
            place: Some(Place::Coverage),
            share: Some(Share {
                path: path.to_owned(),
                description: CARD.to_owned(),
            }),
            as_of_ms: Some(as_of_ms),
            ..visit.page("Coverage")
        },
    })
}

/// A serve of `app` with a page in each class of the table of docs/spec/web.md#crawlers.
async fn serve(app: Arc<App>) -> SocketAddr {
    let mut pages = web::pages();
    for path in ["/probe/coverage", "/events/probe"] {
        pages = pages.public(
            path,
            on_get(async move |visit: Visit| probe(&visit, path, AS_OF_MS)),
        );
    }
    let pages = pages
        .public(
            "/probe/later",
            on_get(async |visit: Visit| probe(&visit, "/probe/coverage", AS_OF_MS + 60_000)),
        )
        .public(
            "/probe/early",
            on_get(async |visit: Visit| probe(&visit, "/probe/early", 0)),
        )
        .ops(
            "/probe/status",
            on_get(async |visit: Visit| probe(&visit, "/probe/status", AS_OF_MS)),
        );
    start(app, http::api(), pages).await
}

/// `public` mode over `db`, of an installation with `name`.
async fn public(db: &TempDb, name: Option<&str>) -> Arc<App> {
    let user = "bigbrotr";
    let operator = query(db, user).await;
    let anonymous = query(db, user).await;
    let installation = named(&db.postgres_url(), name).await;
    Arc::new(App::public(access(), operator, anonymous, installation))
}

/// The text of the element with `class` as a reader sees it, up to the end of the element `name` around it.
fn words(page: &Answer, class: &str, name: &str) -> String {
    let tags = tags(page.text());
    let from = tags.iter().position(|t| t.is(class)).unwrap();
    let end = format!("/{name}");
    let inside = tags[from..].iter().take_while(|t| t.name != end);
    let text: String = inside.map(|t| t.text.as_str()).collect();
    text.replace('\u{a0}', " ")
}

fn meta<'a>(tags: &'a [Tag], name: &str) -> Vec<&'a str> {
    let named = |t: &&Tag| t.get("property") == Some(name) || t.get("name") == Some(name);
    let found = tags.iter().filter(|t| t.name == "meta").filter(named);
    found.map(|t| t.get("content").unwrap()).collect()
}

fn canonical(tags: &[Tag]) -> Option<&str> {
    let link = tags.iter().find(|t| t.get("rel") == Some("canonical"));
    link.map(|t| t.get("href").unwrap())
}

// Property (`web::context_line`): the line under the bar names the installation and the time of the data to an
// anonymous reader, the version to a token, and to the scope `ops` also the hash that serve loaded and the verdict of
// `/v1/status`. No line of another reader holds the hash. Source of truth: docs/spec/web.md#context.
#[tokio::test]
async fn context_line() {
    let db = TempDb::with_views().await;
    governor::upsert(db.postgres(), &tick()).await.unwrap();
    let version = env!("CARGO_PKG_VERSION");
    let hash = &CONFIG_HASH[..8];

    let named = serve(public(&db, Some("Example <b>Observatory")).await).await;
    let page = get(named, "/probe/coverage").await;
    assert_eq!(
        words(&page, "ctx", "section"),
        "Example <b>Observatory · a BigBrotr installation · data as of 2026-12-09 10:42 UTC · About"
    );
    assert!(
        tags(page.text())
            .iter()
            .any(|t| t.get("href") == Some("/about") && t.text == "About")
    );
    assert!(!page.text().contains(hash), "{}", page.text());
    let early = get(named, "/probe/early").await;
    let events = tags(early.text())
        .into_iter()
        .find(|t| t.text == "Events")
        .unwrap();
    // collect has written nothing, and the record can hold the events of an import
    assert_eq!(
        (events.get("href"), events.get("title")),
        (Some("/events"), None)
    );
    assert_eq!(
        words(&early, "ctx", "section"),
        "Example <b>Observatory · a BigBrotr installation · nothing collected yet · About"
    );

    let unnamed = serve(public(&db, None).await).await;
    assert_eq!(
        words(&get(unnamed, "/probe/coverage").await, "ctx", "section"),
        "A BigBrotr installation · data as of 2026-12-09 10:42 UTC · About"
    );

    for addr in [
        named,
        serve(private(&db, query(&db, "bigbrotr").await).await).await,
    ] {
        let page = asked(addr, "/probe/coverage", READ).await;
        assert_eq!(
            words(&page, "ctx", "section"),
            format!("BigBrotr {version} · data as of 2026-12-09 10:42 UTClog out")
        );
        assert!(!page.text().contains(hash), "{}", page.text());

        let status = asked(addr, "/v1/status", OPS).await.ok();
        let state = status["verdict"]["state"].as_str().unwrap();
        let reason = status["verdict"]["reason"].as_str();
        let verdict = reason.map_or(state.to_owned(), |reason| format!("{state} {reason}"));
        let page = asked(addr, "/probe/coverage", OPS).await;
        assert_eq!(
            words(&page, "ctx", "section"),
            format!(
                "BigBrotr {version} · config {hash} · data as of 2026-12-09 10:42 UTC\
                 status {verdict}· operator log out"
            )
        );
    }
}

// Property (`web::share_tags`): a public page has its title, one sentence and its absolute address, the same in the
// canonical link; in `private` mode it has none of them. Source of truth: docs/spec/web.md#share.
#[tokio::test]
async fn share_tags() {
    let db = TempDb::with_views().await;
    let addr = serve(public(&db, Some("Example Observatory")).await).await;
    let page = get(addr, "/probe/coverage?view=table").await;
    let found = tags(page.text());
    let title = found.iter().find(|t| t.name == "title").unwrap();
    assert_eq!(title.text, "Coverage · Example Observatory");
    assert_eq!(meta(&found, "og:title"), [title.text.as_str()]);
    for name in ["description", "og:description"] {
        assert_eq!(meta(&found, name), [CARD]);
    }
    assert_eq!(meta(&found, "og:type"), ["website"]);
    assert_eq!(meta(&found, "og:site_name"), ["Example Observatory"]);
    assert_eq!(meta(&found, "og:url"), ["http://serve/probe/coverage"]);
    assert_eq!(canonical(&found), Some("http://serve/probe/coverage"));
    let card = meta(&found, "og:image")[0];
    let card = get(addr, card.strip_prefix("http://serve").unwrap()).await;
    assert_eq!(card.header("content-type"), Some("image/png"));
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../design/brand/png/social-card.png"
    );
    assert!(card.body == std::fs::read(file).unwrap());

    let addr = serve(private(&db, query(&db, "bigbrotr").await).await).await;
    let page = asked(addr, "/probe/coverage", OPS).await;
    let found = tags(page.text());
    let title = found.iter().find(|t| t.name == "title").unwrap();
    assert_eq!(title.text, "Coverage · BigBrotr");
    assert_eq!(canonical(&found), None);
    assert!(!page.text().contains("og:") && meta(&found, "description").is_empty());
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

// Property (`web::robots_and_noindex`): in `private` mode `/robots.txt` closes everything, without a token, and every
// answer says so in its header; in `public` mode the two agree on the pages of events and keys, and the sitemap holds
// the open pages and one page per collected relay with no secret path, as absolute addresses, each only when this serve
// has the page. Source of truth: the table of docs/spec/web.md#crawlers, the registry written here, and the answer of
// each address.
#[tokio::test]
async fn robots_and_noindex() {
    let db = TempDb::with_views().await;
    canon_loader(&db).await;
    world::registry(
        &db,
        &[
            R::active(1, "wss://b.example", 1, "up"),
            R::active(2, "wss://a.example/x&y", 2, "down"),
            R::active(3, &format!("wss://c.example/{}", "5e".repeat(32)), 3, "up"),
            R::active(4, "wss://d.example", 4, "up").state("blocked"),
        ],
    )
    .await;

    let addr = serve(private(&db, query(&db, "bigbrotr").await).await).await;
    let robots = get(addr, "/robots.txt").await;
    assert_eq!(robots.status, 200);
    assert_eq!(robots.text(), "User-agent: *\nDisallow: /\n");
    for target in [
        "/robots.txt",
        "/probe/coverage",
        "/v1/events",
        "/login",
        "/none",
    ] {
        for answer in [get(addr, target).await, asked(addr, target, OPS).await] {
            let tag = answer.header("x-robots-tag");
            assert_eq!(tag, Some("noindex, nofollow"), "{target}");
        }
    }
    assert_eq!(asked(addr, "/sitemap.xml", OPS).await.status, 404);

    let addr = serve(public(&db, None).await).await;
    let robots = get(addr, "/robots.txt").await;
    let robots = robots.text();
    assert!(
        robots.contains("\nSitemap: http://serve/sitemap.xml\n"),
        "{robots}"
    );
    let table = include_str!("../../../../docs/spec/web.md");
    let row = table
        .lines()
        .find(|l| l.starts_with("| `public` | allows"))
        .unwrap();
    let (open, closed) = row.split_once("disallows").unwrap();
    let (closed, _) = closed.split_once(" and every URL").unwrap();
    let paths = |text: &str| -> Vec<String> {
        let quoted = text.split('`').filter(|part| part.starts_with('/'));
        quoted.map(ToOwned::to_owned).collect()
    };
    let (open, closed) = (paths(open), paths(closed));
    assert_eq!((open.len(), closed.len()), (7, 5), "{row}");
    for path in &open {
        assert!(allows(robots, path), "{path}: {robots}");
        assert!(!allows(robots, &format!("{path}?sort=relay")), "{path}");
    }
    for path in &closed {
        assert!(!allows(robots, path), "{path}: {robots}");
    }
    assert!(allows(robots, "/relays/wss/b.example"));
    assert!(!allows(robots, "/events/probe") && !allows(robots, "/go?q=1"));

    for (target, tag) in [
        ("/probe/coverage", None),
        ("/events/probe", Some("noindex")),
        ("/events", Some("noindex")),
        ("/authors/npub1", Some("noindex")),
        ("/go?q=1", Some("noindex")),
        ("/v1/events", Some("noindex")),
        ("/eventsource", None),
        ("/relays/wss/b.example", None),
        ("/stats", None),
    ] {
        let answer = get(addr, target).await;
        assert_eq!(answer.header("x-robots-tag"), tag, "{target}");
    }

    // Every page of the table, those that this serve does not have yet as a stand-in.
    let mut pages = web::pages();
    for path in open.iter().map(String::as_str).chain(["/relays/{relay}"]) {
        if !pages.marks().iter().any(|(mounted, _)| mounted == path) {
            pages = pages.public(path, on_get(async || ""));
        }
    }
    let whole = start(public(&db, None).await, http::api(), pages).await;
    let relays = ["/relays/wss/a.example/x&y", "/relays/wss/b.example"];
    let wanted: Vec<&str> = open.iter().map(String::as_str).chain(relays).collect();
    assert_eq!(sitemap(whole).await, wanted);
    let mut there = Vec::new();
    for path in wanted {
        if get(addr, path).await.status != 404 {
            there.push(path);
        }
    }
    assert_eq!(sitemap(addr).await, there);
}

// Property: each link of the page of an unknown address, those of the bar and of the footer too, leads to a page that this
// serve has, and the list of its pages leaves none out. Source of truth: the answer of each address.
#[tokio::test]
async fn an_unknown_address_links_what_is_there() {
    let db = TempDb::with_views().await;
    let mut whole = web::with_api(web::pages());
    for path in ["/relays", "/stats"] {
        if !whole.mounted().has(path) {
            whole = whole.public(path, on_get(async || ""));
        }
    }
    let now = web::with_api(web::pages());
    let mut listed = Vec::new();
    for pages in [whole, now, web::with_api(web::base())] {
        let addr = start(public(&db, None).await, http::api(), pages).await;
        let page = get(addr, "/none").await;
        assert_eq!(page.status, 404);
        let tags = tags(page.text());
        let links = |tags: &[Tag]| -> Vec<String> {
            let links = tags.iter().filter(|t| t.name == "a");
            let links = links.filter_map(|t| t.get("href").filter(|h| h.starts_with('/')));
            links.map(ToOwned::to_owned).collect()
        };
        for path in links(&tags) {
            assert_ne!(get(addr, &path).await.status, 404, "{path}");
        }
        let mut there = Vec::new();
        for path in ["/relays", "/events", "/stats", "/about"] {
            if get(addr, path).await.status != 404 {
                there.push(path.to_owned());
            }
        }
        listed.push(there.len());
        if there.is_empty() {
            // the API alone: its reference
            there = ["/docs", "/docs/methods", "/docs/problems"]
                .map(str::to_owned)
                .into();
        }
        assert_eq!(links(within(&tags, "places")), there);
    }
    assert_eq!((listed[0], listed[2]), (4, 0));

    // without a token in `private` mode, the page and the document name the login of a serve that has one
    for (pages, has_login) in [(web::pages(), true), (web::with_api(web::base()), false)] {
        let app = private(&db, query(&db, "bigbrotr").await).await;
        let addr = start(app, http::api(), pages).await;
        for target in ["/none", "/v1/none"] {
            let answer = get(addr, target).await;
            assert_eq!(answer.status, 401, "{target}");
            assert_eq!(answer.text().contains("/login"), has_login, "{target}");
            assert!(answer.text().contains("Bearer"), "{target}");
        }
    }
}

/// The paths of the sitemap of the serve at `addr`, whose addresses are all of this serve.
async fn sitemap(addr: SocketAddr) -> Vec<String> {
    let map = get(addr, "/sitemap.xml").await;
    assert_eq!(
        (map.status, map.header("content-type")),
        (200, Some("application/xml; charset=utf-8"))
    );
    let tags = tags(map.text());
    let addresses = tags.iter().filter(|t| t.name == "loc");
    let paths = addresses.map(|t| t.text.strip_prefix("http://serve").unwrap().to_owned());
    paths.collect()
}

// Property (`web::cache_headers`): a browser keeps a public page for a minute and asks again with its tag, which stays
// while only the time of the data moves; a page for a token, a page of the operator view and an error are not kept.
// Source of truth: the second table of docs/spec/web.md#speed.
#[tokio::test]
async fn cache_headers() {
    let db = TempDb::with_views().await;
    let addr = serve(public(&db, None).await).await;
    let first = get(addr, "/probe/coverage").await;
    assert_eq!(first.header("cache-control"), Some("public, max-age=60"));
    let tag = first.header("etag").unwrap();
    assert_eq!(get(addr, "/probe/later").await.header("etag"), Some(tag));
    assert_ne!(get(addr, "/events/probe").await.header("etag"), Some(tag));
    let again = format!("if-none-match: {tag}");
    let again = send(addr, "GET", "/probe/later", &[&again], "").await;
    assert_eq!((again.status, again.body.len()), (304, 0));
    assert_eq!(again.header("cache-control"), Some("public, max-age=60"));
    assert_eq!(again.header("etag"), Some(tag));

    for (target, token) in [
        ("/probe/coverage", READ),
        ("/probe/coverage", OPS),
        ("/probe/status", OPS),
    ] {
        let answer = asked(addr, target, token).await;
        assert_eq!(answer.status, 200);
        assert_eq!(answer.header("cache-control"), Some("no-store"), "{target}");
    }
    for target in ["/probe/status", "/none"] {
        assert_eq!(
            get(addr, target).await.header("cache-control"),
            Some("no-store")
        );
    }

    let addr = serve(private(&db, query(&db, "bigbrotr").await).await).await;
    let page = asked(addr, "/probe/coverage", OPS).await;
    assert_eq!(page.header("cache-control"), Some("no-store"));
}
