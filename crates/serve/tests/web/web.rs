use std::time::SystemTime;

use askama::Template;
use axum::routing::get as on_get;
use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::{PubKey, unix_ms};
use bigbrotr_query::missing::{self, Reason};
use bigbrotr_serve::http::{self, Asked, Mounted, Problem, Routes};
use bigbrotr_serve::web::blocks::{Add, Info, Notice, Source, Title, Tone};
use bigbrotr_serve::web::chart::{self, Axis, Chart, Frame, PartOf, Plot, Series, Value};
use bigbrotr_serve::web::{self, Context, Html, Page, Place, Reader, avatar, fmt, state};
use bigbrotr_store::testkit::TempDb;
use serde_json::json;

use crate::common::{Answer, OPS, app, asked, bare, get, send, start};
use crate::markup::{Tag, tags};
use crate::story::{WRITTEN, id, story};
use crate::world::{self, Chk, MIN};

/// What a stranger wrote: the texts of an event, of its author and of a relay.
#[derive(Clone)]
struct Written {
    name: String,
    url: String,
    content: String,
}

impl Written {
    /// The hostile texts with a letter in place of each character that could end or begin something, so every page has
    /// the same parts with both.
    fn harmless() -> Written {
        let calm = |text: String| {
            let dangerous = |c: char| "<>\"'`&{}!".contains(c) || !c.is_ascii() || c == '\u{7f}';
            text.replace(dangerous, "x")
        };
        let hostile = Written::hostile();
        Written {
            name: calm(hostile.name),
            url: calm(hostile.url),
            content: calm(hostile.content),
        }
    }

    /// The fixture of docs/spec/security.md#output: a kind 0 with HTML in `name`, and an event text with a script, a
    /// broken-out attribute, a `javascript:` link, a remote image and an override, 1 MB long.
    fn hostile() -> Written {
        let mut content = String::from(
            "<script>alert(1)</script>\n\"><img src=x onerror=alert(1)>\n<a href=\"javascript:alert(1)\">x</a> \
             javascript:alert(1) https://evil.example/pixel.png ' onmouseover='alert(1)' `x` </pre></main> {{ 7*7 }} \
             &lt;b&gt; <!-- \u{202e}gnp.exe",
        );
        content.push_str(&"<b>x</b> ".repeat(120_000));
        assert!(content.len() > 1_000_000);
        Written {
            name: "</title><script src=//evil.example/x.js></script>\" onclick=\"alert(1)\u{202e}\u{2066}\u{200b}".to_owned(),
            url: "wss://evil.example/\"><svg onload=alert(1)>\u{200b}".to_owned(),
            content,
        }
    }
}

/// A page made of every shared block, with a text of a stranger in each place that takes one.
#[derive(Template)]
#[template(
    source = r#"{% extends "base.html" %}{% import "blocks.html" as b %}{% block main %}{{ title }}{{ notice }}
{% call b::block("event", "Content") %}<p class="author-line">{{ avatar }}<b class="d" lang="">{{ name }}</b> {{ short }}</p>
<pre class="content" lang="" dir="auto">{{ content }}</pre>{{ source }}{% endcall %}{{ missing }}{{ value }}{{ chart.figure }}{% endblock %}"#,
    ext = "html"
)]
struct Blocks {
    page: Page,
    title: Html,
    notice: Html,
    avatar: Html,
    name: String,
    short: Html,
    content: String,
    source: Html,
    missing: Html,
    value: Html,
    chart: Chart,
}

fn blocks(written: &Written, reader: Reader, mounted: Mounted) -> Html {
    let (name, url) = (fmt::visible(&written.name), fmt::visible(&written.url));
    let source = Source {
        json: Some(format!("/v1/events?{name}")),
        sql: Some(format!("SELECT '{name}'")),
        ..Source::new(&["bb.event", &name], 1_795_874_591_000)
    };
    let chart = chart::series(
        &Frame {
            id: "days",
            what: &name,
            is_narrow: false,
        },
        &Plot {
            x: Axis::Days { first: 20_785 },
            period: "Insert day",
            unit: &name,
        },
        &[
            Series {
                name: &written.name,
                values: vec![Value::Whole(3.0), Value::None("not recorded")],
            },
            Series {
                name: &written.url,
                values: vec![
                    Value::Part(4.0, PartOf::Running(name.clone())),
                    Value::Whole(5.0),
                ],
            },
        ],
    );
    let page = Blocks {
        page: Page {
            title: name.clone(),
            context: Context {
                reader,
                mounted,
                ..Context::default()
            },
            place: Some(Place::Events),
            numbers: vec![chart.numbers.clone()],
            method: vec![Html::text(&url)],
            sources: vec![source.clone()],
            json: vec![format!("/v1/relays/{url}")],
            cli: Some(format!("bigbrotr relay {url}")),
            ..Page::default()
        },
        title: Title {
            kind: name.clone(),
            id: Some(Html::text(&url)),
            facts: vec![Html::text(&name)],
            info: Some(
                Info {
                    id: "name",
                    of: name.clone(),
                    text: url.clone(),
                }
                .into(),
            ),
        }
        .into(),
        notice: Notice {
            tone: Tone::Warning,
            lead: name.clone(),
            lines: vec![Html::text(&url)],
            adds: vec![Add {
                href: Some(format!("/events?{name}")),
                text: name.clone(),
                why: url.clone(),
            }],
            ways: vec![format!("bigbrotr event {name}")],
            is_unread: true,
        }
        .into(),
        avatar: avatar::avatar(&PubKey([7; 32]), 24),
        short: fmt::short_id(&name),
        name,
        content: fmt::visible(&written.content),
        source: source.into(),
        missing: state::block(
            Some(&url),
            bigbrotr_core::doc::MissingWord::NotRecorded,
            &Reason {
                text: url.clone(),
                fix: Some(missing::START_CENSUS),
            },
        ),
        value: state::unknown(&url),
        chart,
    };
    Html::of(&page)
}

/// The relay 1 answers with the texts: a refused upgrade, a header, and two versions of its NIP-11 document.
async fn said_by_a_relay(db: &TempDb, written: &Written) {
    let now = unix_ms(SystemTime::now());
    let leaked = |text: &str| -> &'static str { Box::leak(text.to_owned().into_boxed_str()) };
    let check = Chk {
        reason_text: leaked(&written.name),
        server: Some(leaked(&written.url)),
        ..Chk::census("open", 1, 1, now - MIN, "fail").http(403)
    };
    let http = Chk {
        server: check.server,
        ..Chk::census("http", 1, 1, now - MIN, "ok")
    };
    world::checks(db, &[check, http]).await;
    for (version, ago) in [("1", 20), ("2", 10)] {
        let doc = json!({
            "name": written.name, "software": written.url, "version": format!("{}{version}", written.name),
            written.name.as_str(): version, "supported_nips": [1],
        });
        world::fetched(db, 1, doc.to_string().as_bytes(), &[now - ago * MIN]).await;
    }
}

/// The pages of the record whose events or relays hold the texts of strangers, and the ones whose address does.
async fn recorded(written: &Written) -> Vec<(String, Answer)> {
    let db = story(&written.name, &written.content).await;
    said_by_a_relay(&db, written).await;
    let addr = start(app(&db).await, http::api(), web::pages()).await;
    let encoded: String = written.name.bytes().map(|b| format!("%{b:02X}")).collect();
    let event = format!("/events/{}", id(WRITTEN));
    let author = nip19::encode(&Input::Author(PubKey([0x11; 32])));
    let mut out = Vec::new();
    for (target, status) in [
        (event.clone(), 200),
        (format!("/authors/{author}"), 200),
        (format!("/authors/{encoded}"), 400),
        (format!("/go?q={encoded}"), 200),
        (format!("{event}?content=all"), 200),
        (format!("{event}?presence=unknown"), 200),
        ("/events?kinds=1".to_owned(), 200),
        (
            format!("/events?kinds=1&%23x={encoded}&%23t={encoded}"),
            200,
        ),
        (format!("/events?search={encoded}"), 422),
        (format!("/events?relay={encoded}"), 400),
        (format!("/events/{encoded}"), 400),
        (
            format!("/stats/events?since={encoded}&kinds={encoded}&{encoded}=1"),
            400,
        ),
        ("/stats/overlap".to_owned(), 200),
        (
            format!("/stats/overlap?relay={encoded}&since={encoded}"),
            400,
        ),
        ("/stats/arrival-spread".to_owned(), 200),
        ("/stats/spot-checks".to_owned(), 200),
        (format!("/stats/spot-checks?relay={encoded}"), 400),
        ("/stats/deletion-compliance".to_owned(), 200),
        ("/stats/no-holder-left".to_owned(), 200),
        ("/stats/selective-absence".to_owned(), 200),
        ("/stats/relay-reach".to_owned(), 200),
        ("/stats/relay-census".to_owned(), 200),
        (format!("/stats/relay-census?by={encoded}"), 400),
        ("/stats/one-group".to_owned(), 200),
        (format!("/stats/one-group?by={encoded}"), 400),
        (format!("/kinds?family={encoded}"), 400),
        (format!("/kinds/{encoded}"), 404),
        ("/kinds/1".to_owned(), 200),
        ("/relays?view=collection".to_owned(), 200),
        ("/relays?view=directory".to_owned(), 200),
        (format!("/relays?q={encoded}&network=tor"), 200),
        (format!("/relays?country={encoded}"), 400),
        ("/relays/wss/r1.example".to_owned(), 200),
        ("/relays/wss/r1.example?view=checks".to_owned(), 200),
        ("/relays/wss/r1.example?view=collection".to_owned(), 200),
        ("/relays/wss/r1.example?view=sessions".to_owned(), 200),
        ("/relays/wss/r1.example?view=docs".to_owned(), 200),
        (format!("/relays/wss/r1.example/{encoded}"), 404),
        (
            format!("/relays/compare?r={encoded}&r=wss://r1.example"),
            200,
        ),
        (format!("/relays/compare?r={encoded}"), 200),
    ] {
        let answer = asked(addr, &target, OPS).await;
        assert_eq!(answer.status, status, "{target:.60}: {}", answer.text());
        out.push((target.chars().take(90).collect(), answer));
    }
    out
}

/// Every other page, with its texts of strangers: the answers of a serve to each address.
async fn pages(written: &Written) -> Vec<(String, Answer)> {
    let mut pages = web::with_api(web::pages());
    for (path, reader) in [
        ("/probe/stranger", Reader::Stranger),
        ("/probe/visitor", Reader::Visitor),
        (
            "/probe/operator",
            Reader::Token {
                public: false,
                ops: true,
            },
        ),
    ] {
        let page = blocks(written, reader, pages.mounted());
        pages = pages.public(path, on_get(async move || page));
    }
    let pages = pages
        .public("/probe/events", on_get(async |_: Asked| Html::default()))
        .public(
            "/probe/problem/token",
            on_get(async || Problem::token_required()),
        )
        .public("/probe/problem/busy", on_get(async || Problem::busy()))
        .public(
            "/probe/problem/store",
            on_get(async || {
                Problem::from(bigbrotr_query::ReadError::Store(
                    bigbrotr_store::Error::Timeout {
                        at: "SELECT 1".to_owned(),
                        after_s: 5,
                    },
                ))
            }),
        );
    let db = TempDb::unmigrated().await;
    let addr = start(bare(&db).await, Routes::default(), pages).await;
    let encoded: String = written.name.bytes().map(|b| format!("%{b:02X}")).collect();
    let mut out = Vec::new();
    for target in [
        "/probe/stranger".to_owned(),
        "/probe/visitor".to_owned(),
        "/probe/operator".to_owned(),
        // the error pages: input that the problem echoes, and an address that it never does
        format!("/probe/events?{encoded}=1"),
        format!("/probe/events?limit={encoded}"),
        format!("/{encoded}"),
        format!("/relays/wss/{encoded}"),
        format!("/static/{encoded}/bigbrotr.css"),
        "/static/%FF/bigbrotr.css".to_owned(),
        format!("/{}", "a".repeat(9000)),
        "/docs".to_owned(),
        "/docs/problems".to_owned(),
        "/docs/methods".to_owned(),
        "/probe/problem/token".to_owned(),
        "/probe/problem/busy".to_owned(),
        "/probe/problem/store".to_owned(),
    ] {
        out.push((target.chars().take(60).collect(), get(addr, &target).await));
    }
    out.push((
        "POST".to_owned(),
        send(addr, "POST", "/probe/stranger", &[], "").await,
    ));
    for (target, answer) in &out {
        assert_eq!(
            answer.header("content-type"),
            Some("text/html; charset=utf-8"),
            "{target}"
        );
    }
    out
}

/// A tag without what it says: its name and the names of its attributes.
fn shape(tag: &Tag) -> (String, Vec<String>) {
    let names = tag.attributes.iter().map(|(name, _)| name.clone());
    (tag.name.clone(), names.collect())
}

/// Everything that a tag makes a browser load or follow.
fn addresses(tag: &Tag) -> impl Iterator<Item = &str> {
    [
        "src",
        "href",
        "action",
        "data",
        "poster",
        "srcset",
        "xlink:href",
        "formaction",
    ]
    .into_iter()
    .filter_map(|name| tag.get(name))
}

// Property: a text of a stranger never becomes markup: every page has, with the hostile fixture, the same tags with
// the same attributes in the same order as with a harmless text, no address of the fixture where a browser loads or
// follows one, and no raw control of the direction of a line. Source of truth: the fixture and the rule of
// docs/spec/security.md#output, read back by a tokenizer that knows no template.
#[tokio::test]
async fn hostile_content_is_inert() {
    let every = async |written: Written| {
        let pages = Box::pin(pages(&written)).await;
        [pages, Box::pin(recorded(&written)).await].concat()
    };
    let (harmless, hostile) = tokio::join!(every(Written::harmless()), every(Written::hostile()));
    for ((target, harmless), (_, hostile)) in harmless.iter().zip(&hostile) {
        let (safe, found) = (tags(harmless.text()), tags(hostile.text()));
        assert_eq!(harmless.status, hostile.status, "{target}");
        let at = safe
            .iter()
            .zip(&found)
            .position(|(a, b)| shape(a) != shape(b));
        assert_eq!(
            (safe.len(), at),
            (found.len(), None),
            "{target}: {:?}",
            at.map(|i| &found[i])
        );
        for tag in &found {
            for address in addresses(tag) {
                // the address of the page itself, which another site shows, has the host of the request, and the contact
                // of the operator and the pages of the project, for operators and of the recipes, are no text of a stranger
                let address = address.strip_prefix("http://serve").unwrap_or(address);
                let recipes = bigbrotr_net::site::here("sql-recipes");
                // one recipe is found by its number
                let is_number = |n: &str| n.parse::<u8>().is_ok();
                let is_recipe = match address.split_once('#') {
                    Some((page, n)) => page == recipes && is_number(n),
                    None => address == recipes,
                };
                let own = ["mailto:ops@example.org", "https://bigbrotr.com/operators"];
                if is_recipe || own.contains(&address) {
                    continue;
                }
                assert!(
                    address.starts_with(['/', '#']) && !address.starts_with("//"),
                    "{target}: {address:.80}"
                );
            }
        }
        assert!(
            !hostile
                .text()
                .contains(['\u{202e}', '\u{2066}', '\u{200b}']),
            "{target}"
        );
    }
    // the texts are there: as text
    let (_, page) = &hostile[0];
    let text: String = tags(page.text()).into_iter().map(|t| t.text).collect();
    assert!(text.contains("<script>alert(1)</script>\n\"><img src=x onerror=alert(1)>"));
    assert!(page.body.len() > 1_000_000);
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

// Property: every page has exactly the three headers of the specification, whatever its status, and loads nothing but
// files of its own origin; an answer that is no page has no policy. Source of truth: the rule "Headers on every HTML
// response" of docs/spec/security.md#output, read from the file.
#[tokio::test]
async fn csp_on_every_html() {
    let policy = specified("Content-Security-Policy");
    assert!(policy.starts_with("default-src 'none'; "), "{policy}");
    for (target, answer) in pages(&Written::harmless()).await {
        for (header, name) in [
            ("content-security-policy", "Content-Security-Policy"),
            ("x-content-type-options", "X-Content-Type-Options"),
            ("referrer-policy", "Referrer-Policy"),
        ] {
            assert_eq!(answer.header(header), Some(specified(name)), "{target}");
        }
        let mut loads = 0;
        for tag in tags(answer.text()) {
            if let Some(file) = tag
                .get("src")
                .or_else(|| tag.get("href").filter(|_| tag.name == "link"))
            {
                loads += 1;
                assert!(file.starts_with("/static/"), "{target}: {file}");
            }
        }
        assert_eq!(loads, 4, "{target}: the icon, two fonts, the stylesheet");
    }
}

// Property: a page holds no inline style and no inline script, which its policy would refuse and draw nothing for; and
// the stylesheet loads only files beside it. Source of truth: docs/spec/security.md#output.
#[tokio::test]
async fn no_inline_style_or_script() {
    for (target, answer) in pages(&Written::harmless()).await {
        for tag in tags(answer.text()) {
            let inline = tag.name == "style"
                || (tag.name == "script" && tag.get("src").is_none())
                || tag
                    .attributes
                    .iter()
                    .any(|(name, _)| name == "style" || name.starts_with("on"));
            assert!(!inline, "{target}: {tag:?}");
        }
    }
    let css = include_str!("../../../../design/study/system/bigbrotr.css");
    let urls: Vec<&str> = css
        .split("url(")
        .skip(1)
        .map(|u| u.split(')').next().unwrap())
        .collect();
    assert!(urls.len() > 6, "the fonts and the hatch");
    for url in urls {
        let url = url.trim_matches(['"', '\'']);
        assert!(
            url.starts_with("data:image/svg+xml") || url.starts_with("fonts/"),
            "{url:.80}"
        );
    }
    assert!(!css.contains("@import"));
}

// Property: a character that a reader does not see, or that turns the line, is written as its escape in a name and in
// a URL. Source of truth: the list of docs/spec/security.md#output and the code points of Unicode.
#[test]
fn visible_escapes() {
    let written = Written {
        name: "al\u{202e}ice\u{2066}".to_owned(),
        url: "wss://relay\u{200b}.example".to_owned(),
        content: String::new(),
    };
    let page = blocks(
        &written,
        Reader::Visitor,
        web::with_api(web::pages()).mounted(),
    );
    let text: String = tags(page.as_str()).into_iter().map(|t| t.text).collect();
    for shown in ["al\\u{202e}ice\\u{2066}", "wss://relay\\u{200b}.example"] {
        assert!(text.contains(shown), "{shown}");
    }
    for c in ('\u{200b}'..='\u{200f}')
        .chain('\u{202a}'..='\u{202e}')
        .chain('\u{2066}'..='\u{2069}')
    {
        assert_eq!(
            fmt::visible(&c.to_string()),
            format!("\\u{{{:x}}}", u32::from(c))
        );
        assert!(!page.as_str().contains(c));
    }
    assert_eq!(fmt::visible("né\n\tà 日本"), "né\n\tà 日本");
}

// Property: an avatar is the picture of its key: the same key gives the same one, another key another one, and it
// holds nothing but squares of a 5 by 5 field, each with its mirror. Source of truth: docs/spec/security.md#output
// ("the avatar is generated from the pubkey"), read back from the SVG.
#[test]
fn avatar_from_pubkey() {
    let of = |byte: u8| avatar::avatar(&PubKey([byte; 32]), 24).to_string();
    assert_eq!(of(1), of(1));
    let all: std::collections::BTreeSet<String> = (0..=20).map(of).collect();
    assert_eq!(all.len(), 21);
    for svg in &all {
        let tags = tags(svg);
        assert_eq!(
            (tags[0].name.as_str(), tags[0].get("viewbox")),
            ("svg", Some("0 0 5 5"))
        );
        let cells: Vec<(f64, f64)> = tags
            .iter()
            .filter(|t| t.name == "rect")
            .map(|t| (t.px("x"), t.px("y")))
            .collect();
        assert!(
            cells.iter().all(|(x, y)| cells.contains(&(4.0 - x, *y))),
            "{svg}"
        );
        assert!(
            tags.iter()
                .all(|t| matches!(t.name.as_str(), "svg" | "rect" | "/svg"))
        );
        assert!(!svg.contains("://") && !svg.contains("href"), "{svg}");
    }
}

// Property: a page names files that serve has, with the bytes of the design system, kept by a browser for a year; and
// another build or another name is not there. Source of truth: the files of design/study/system.
#[tokio::test]
async fn files_of_the_design_system() {
    let db = TempDb::unmigrated().await;
    let addr = start(bare(&db).await, Routes::default(), web::pages()).await;
    let page = get(addr, "/nothing").await;
    let css = tags(page.text())
        .into_iter()
        .find(|t| t.get("rel") == Some("stylesheet"))
        .and_then(|t| t.get("href").map(ToOwned::to_owned))
        .unwrap();
    let base = css.strip_suffix("bigbrotr.css").unwrap();
    assert!(
        base.starts_with(&format!("/static/{}-", env!("CARGO_PKG_VERSION"))),
        "{base}"
    );

    let system = concat!(env!("CARGO_MANIFEST_DIR"), "/../../design/study/system/");
    let served = get(addr, &css).await;
    assert_eq!(
        served.header("content-type"),
        Some("text/css; charset=utf-8")
    );
    let mut names = vec!["bigbrotr.css".to_owned(), "mark/favicon.svg".to_owned()];
    names.extend(
        served
            .text()
            .split("url(\"fonts/")
            .skip(1)
            .map(|u| format!("fonts/{}", u.split('"').next().unwrap())),
    );
    assert!(names.len() >= 8, "{names:?}");
    for name in names {
        let answer = get(addr, &format!("{base}{name}")).await;
        assert_eq!(answer.status, 200, "{name}");
        assert!(
            answer.body == std::fs::read(format!("{system}{name}")).unwrap(),
            "{name}"
        );
        assert_eq!(
            answer.header("cache-control"),
            Some("public, max-age=31536000, immutable")
        );
        assert_eq!(answer.header("x-content-type-options"), Some("nosniff"));
    }
    for absent in [
        "/static/0.0.0-00000000/bigbrotr.css".to_owned(),
        format!("{base}charts.css"),
        format!("{base}../system/bigbrotr.css"),
        format!("{base}%2e%2e/bigbrotr.css"),
        base.to_owned(),
    ] {
        assert_eq!(get(addr, &absent).await.status, 404, "{absent}");
    }
}

/// Whether a keyboard stops at `tag`.
fn is_stop(tag: &Tag) -> bool {
    match tag.name.as_str() {
        "a" => tag.get("href").is_some(),
        "button" | "input" | "select" | "textarea" | "summary" => tag.get("type") != Some("hidden"),
        _ => tag.get("tabindex") == Some("0"),
    }
}

// Property (`web::page_semantics`): every page has one `main`, whose skip link is the first stop of a keyboard; a page
// of a place of the bar marks that place and no other; and a text of a stranger names no language and takes its
// direction from itself. Source of truth: docs/spec/web.md#accessibility.
#[tokio::test]
async fn page_semantics() {
    for (target, page) in pages(&Written::harmless()).await {
        let tags = tags(page.text());
        let mains: Vec<&Tag> = tags.iter().filter(|t| t.name == "main").collect();
        assert_eq!(mains.len(), 1, "{target}");
        let first = tags.iter().find(|t| is_stop(t)).unwrap();
        assert!(first.is("skip"), "{target}: {first:?}");
        let to = first.get("href").and_then(|href| href.strip_prefix('#'));
        assert_eq!(to, mains[0].get("id"), "{target}");
        let wrong = crate::links::out_of_place(&tags);
        assert!(wrong.is_none(), "{target}: {wrong:?} is out of place");
        let current: Vec<_> = tags
            .iter()
            .filter(|t| t.name == "a" && t.get("aria-current").is_some())
            .map(|t| (t.get("aria-current").unwrap(), t.get("href").unwrap()))
            .collect();
        let place = ["/probe/visitor", "/probe/operator"].contains(&target.as_str());
        let expected: &[_] = if place { &[("page", "/events")] } else { &[] };
        assert_eq!(current, expected, "{target}");
        for text in tags.iter().filter(|t| t.is("content")) {
            assert_eq!(
                (text.get("lang"), text.get("dir")),
                (Some(""), Some("auto"))
            );
        }
    }
}

// Property: the bar and the footer offer a reader only what the reader can open, and only what the serve has. Source of
// truth: the table of docs/spec/web.md#access, and the pages mounted here.
#[test]
fn the_bar_hides_what_is_closed() {
    let of = |reader, mounted| -> Vec<String> {
        tags(blocks(&Written::harmless(), reader, mounted).as_str())
            .into_iter()
            .filter(|t| t.name == "a")
            .filter_map(|t| t.get("href").map(ToOwned::to_owned))
            .filter(|h| !h.starts_with("/v1/") && h != "#main" && h != "/")
            // what the notice of the fixture offers
            .filter(|h| !h.starts_with("/events?"))
            .collect()
    };
    let public = [
        "/relays",
        "/events",
        "/kinds",
        "/stats",
        "/coverage",
        "/rank",
        "/about",
    ];
    let mut all = web::with_api(web::pages());
    for path in public {
        if !all.mounted().has(path) {
            all = all.public(path, on_get(async || ""));
        }
    }
    let all = all.mounted();
    let links = |reader| of(reader, all.clone());
    assert_eq!(links(Reader::Stranger), ["/login"]);
    assert_eq!(
        links(Reader::Visitor),
        [&public[..], &["/about", "/docs", "/login"]].concat()
    );
    for mode in [false, true] {
        assert_eq!(
            links(Reader::Token {
                public: mode,
                ops: true
            }),
            [&public[..], &["/status", "/config", "/status", "/docs"]].concat()
        );
        assert_eq!(
            links(Reader::Token {
                public: mode,
                ops: false
            }),
            [&public[..], &["/docs"]].concat()
        );
    }
    let api = web::with_api(web::base()).mounted();
    assert_eq!(of(Reader::Visitor, api.clone()), ["/docs"]);
    assert_eq!(of(Reader::Stranger, api), [""; 0]);
    let has_twin = |mounted| {
        let page = blocks(&Written::harmless(), Reader::Visitor, mounted);
        let tags = tags(page.as_str());
        tags.iter().any(|t| t.text.contains("as JSON: "))
    };
    assert!(has_twin(all) && !has_twin(web::pages().mounted()));
}

// Property: an error page says what happened, its type and its status, and holds the same document as the API, as text.
// Source of truth: docs/spec/api.md#errors (every type has a page here; "about:blank" too) and the JSON of the page.
#[tokio::test]
async fn error_pages_hold_the_problem() {
    for (target, answer) in pages(&Written::hostile()).await {
        let is_page = target.starts_with("/probe/") || target.starts_with("/docs");
        if is_page && answer.status == 200 {
            continue;
        }
        let tags = tags(answer.text());
        let json = tags
            .iter()
            .find(|t| t.name == "pre" && t.get("data-lang") == Some("json"))
            .unwrap_or_else(|| panic!("{target}: {}", answer.text()));
        let doc: serde_json::Value = serde_json::from_str(&json.text).unwrap();
        assert_eq!(doc["format"], "bigbrotr.problem/1");
        assert_eq!(doc["status"], serde_json::json!(answer.status), "{target}");
        assert_eq!(doc["request_id"].as_str(), answer.header("x-request-id"));
        let title = tags.iter().position(|t| t.name == "h1").unwrap();
        assert_eq!(tags[title].text, doc["title"].as_str().unwrap(), "{target}");
        let text: String = tags.iter().map(|t| t.text.as_str()).collect();
        let detail = fmt::visible(doc["detail"].as_str().unwrap());
        assert!(text.contains(&detail), "{target}");
        assert_eq!(answer.header("cache-control"), Some("no-store"));
    }
}
