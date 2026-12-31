use std::collections::BTreeSet;
use std::io::Read as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, RawQuery};
use axum::http::StatusCode;
use bigbrotr_core::Level;
use bigbrotr_core::doc::{CountDoc, Instead, Sought, Source};
use bigbrotr_core::nip19::decode;
use bigbrotr_core::policy::KindPolicy;
use bigbrotr_core::time::created_day;
use bigbrotr_core::url::canonical;
use bigbrotr_query::{Budget, Newest, ReadError};
use bigbrotr_serve::http::{
    self, Asked, Caller, Document, Limits, Pages, Problem, Relay, Routes, Trust, link, params,
};
use bigbrotr_store::chain::Wall;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::locator::Locator;
use bigbrotr_store::testkit::{self, TempDb, without_cost};
use flate2::Compression;
use flate2::read::{GzDecoder, GzEncoder};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::api::{answer, in_time};
use crate::common::{
    ANSWER, Answer, HOUR, OPS, READ, app, bare, get, limited, log, private, query_of, send, start,
};
use crate::record::whole::Whole as _;

/// The insert day of the fixture: 2026-11-28.
const INS: i32 = 20_785;
const AUTHOR: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const MISSING: &str = "eeeeeeeeeeeeeeee00000000000000000000000000000000000000000000000e";

/// Three events of one author, one second apart, with their locators.
async fn events(db: &TempDb) {
    let rows: Vec<String> = (1..=3)
        .map(|i| {
            format!(
                "(1, unhex('{AUTHOR}'), {}, unhex('{:064x}'), unhex(repeat('00', 64)), [['t', 'a,b']], 'text', 4, 'full', {INS})",
                1_796_000_000 + i, i
            )
        })
        .collect();
    let sql = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES {}",
        rows.join(", ")
    );
    db.clickhouse().query(&sql).execute().await.unwrap();
    testkit::locate(
        db.store(),
        &[
            Locator::IdIndex,
            Locator::Tags,
            Locator::ByTime,
            Locator::ByAuthor,
        ],
        "1",
    )
    .await;
}

/// A list of the query core as `/v1/events` gives it: the ids, the next cursor, the time of the data.
#[utoipa::path(method(get, post), path = "/v1/probe/events")]
async fn list(caller: Caller, asked: Asked) -> Result<Document<Value>, Problem> {
    let page = caller
        .query()
        .events(
            &asked.filter,
            Newest::OfAnyDate,
            asked.cursor.as_ref(),
            ANSWER,
        )
        .await?;
    Ok(Document(json!({
        "ids": page.items.iter().flatten().map(|e| &e.event.id).collect::<Vec<_>>(),
        "next": page.page.next,
        "as_of_ms": page.page.as_of_ms,
    })))
}

#[utoipa::path(get, path = "/v1/probe/events/{id}")]
async fn event(
    caller: Caller,
    Path(id): Path<String>,
) -> Result<Document<bigbrotr_core::doc::EventDoc>, Problem> {
    let input = decode(&id).unwrap();
    let doc = caller.query().event(&input, None, Budget::OPERATOR).await?;
    Ok(Document(doc))
}

/// The filter as the extractor read it, with no read of an engine.
#[utoipa::path(method(get, post), path = "/v1/probe/asked")]
async fn echo(asked: Asked) -> Document<Value> {
    Document(json!({"filter": asked.filter.canonical()}))
}

// Property: each of the six relays of the specification, read from the registry, resolves with each of its
// sub-resources to its own route, whatever its path looks like, and every link that the answer holds leads back to the
// same relay. Source of truth: the `relay` rows that `relay_block` stored, and the test of docs/spec/api.md#relay-path.
#[tokio::test]
async fn relay_path_vs_subresource() {
    #[utoipa::path(get, path = "/v1/relays/{relay}")]
    async fn relay(Relay(relay): Relay) -> Document<Value> {
        Document(json!({
            "route": "relay",
            "url": relay.as_str(),
            "links": {
                "relay": link("/v1/relays", &relay, None),
                "sessions": link("/v1/relays", &relay, Some("sessions")),
                "checks": link("/v1/relays", &relay, Some("checks")),
                "docs": link("/v1/relays", &relay, Some("docs")),
                "docs/ab01": link("/v1/relays", &relay, Some("docs/ab01")),
                "stats": link("/v1/stats/relays", &relay, None),
            },
        }))
    }
    #[utoipa::path(get, path = "/v1/relays/{relay}/-/sessions")]
    async fn sessions(Relay(relay): Relay) -> Document<Value> {
        Document(json!({"route": "sessions", "url": relay.as_str()}))
    }
    #[utoipa::path(get, path = "/v1/relays/{relay}/-/checks")]
    async fn checks(Relay(relay): Relay) -> Document<Value> {
        Document(json!({"route": "checks", "url": relay.as_str()}))
    }
    #[utoipa::path(get, path = "/v1/relays/{relay}/-/docs")]
    async fn docs(Relay(relay): Relay) -> Document<Value> {
        Document(json!({"route": "docs", "url": relay.as_str()}))
    }
    #[utoipa::path(get, path = "/v1/relays/{relay}/-/docs/{sha256}")]
    async fn version(
        Relay(relay): Relay,
        Path((_, sha256)): Path<(String, String)>,
    ) -> Document<Value> {
        Document(json!({"route": format!("docs/{sha256}"), "url": relay.as_str()}))
    }
    #[utoipa::path(get, path = "/v1/relays/count")]
    async fn counts() -> Document<Value> {
        Document(json!({"route": "counts"}))
    }
    #[utoipa::path(get, path = "/v1/stats/relays/{relay}")]
    async fn stats(Relay(relay): Relay) -> Document<Value> {
        Document(json!({"route": "stats", "url": relay.as_str()}))
    }

    // no route of this test reads the record: the PostgreSQL half of the schema is enough
    let db = TempDb::unmigrated().await;
    db.postgres()
        .batch_execute(include_str!(
            "../../../../migrations/postgres/0001_record.sql"
        ))
        .await
        .unwrap();
    let registry = Coordination::connect(&db.postgres_url()).await.unwrap();
    for url in [
        "wss://example.com",
        "wss://example.com/checks",
        "wss://example.com/-/checks",
        "wss://example.com/%2D",
        "wss://example.com/%5B",
        "ws://[2606:4700:4700::1111]:7777/nostr",
    ] {
        registry
            .relay_block(&canonical(url).unwrap(), &Wall)
            .await
            .unwrap();
    }
    let stored: Vec<String> = db
        .postgres()
        .query("SELECT url FROM relay ORDER BY id", &[])
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(stored.len(), 6, "{stored:?}");

    let api = Routes::default()
        .public(__path_relay, relay)
        .public(__path_sessions, sessions)
        .public(__path_checks, checks)
        .public(__path_docs, docs)
        .public(__path_version, version)
        .public(__path_counts, counts)
        .public(__path_stats, stats);
    // the web form of a relay page: the same path, no sub-resource (docs/spec/web.md#pages)
    let web = Pages::default().public(
        "/relays/{relay}",
        axum::routing::get(async |Relay(relay): Relay| relay.as_str().to_owned()),
    );
    let addr = start(bare(&db).await, api, web).await;

    let mut paths = BTreeSet::new();
    for url in &stored {
        let relay = canonical(url).unwrap();
        let first = get(addr, &link("/v1/relays", &relay, None)).await.json();
        assert_eq!(
            (&first["route"], &first["url"]),
            (&json!("relay"), &json!(url))
        );
        for (route, path) in first["links"].as_object().unwrap() {
            let path = path.as_str().unwrap();
            let answer = get(addr, path).await;
            assert_eq!(answer.status, 200, "{path}");
            let answer = answer.json();
            assert_eq!(answer["route"], json!(route), "{path}");
            assert_eq!(answer["url"], json!(url), "{path}");
            assert!(paths.insert(path.to_owned()), "two meanings: {path}");
        }
        let page = get(addr, &link("/relays", &relay, None)).await;
        assert_eq!(page.text(), url);
    }

    // a literal route beside the relays, and what is no relay: never another relay, never another route
    assert_eq!(
        get(addr, "/v1/relays/count").await.json()["route"],
        "counts"
    );
    for absent in [
        "/v1/relays/relay",
        "/v1/relays/relay/-/checks",
        "/v1/relays/wss",
        "/v1/relays/wss/",
        "/v1/relays/wss/EXAMPLE.com",
        "/v1/relays/wss/example.com/",
        "/v1/relays/wss/example.com//checks",
        "/v1/relays/wss%2Fexample.com",
        "/v1/relays/wss/example.com%2F-%2Fchecks",
        "/v1/relays/wss/example.com/-/nothing",
        "/v1/relays/wss/example.com/-/checks/",
        "/v1/relays/wss/example.com/-",
        "/v1/relays/wss/example.com/-/counts",
        "/relays/wss/example.com/-/checks",
    ] {
        let answer = get(addr, absent).await;
        assert_eq!(answer.status, 404, "{absent}: {}", answer.text());
    }
}

/// The `(type, status)` pairs of the first table of docs/spec/api.md#errors, the types of the API.
fn documented_types() -> BTreeSet<(String, u16)> {
    let section = include_str!("../../../../docs/spec/api.md")
        .split("<a id=\"errors\"></a>")
        .nth(1)
        .unwrap();
    let table = section.split("| type | status | When |").nth(1).unwrap();
    table
        .lines()
        .skip(2)
        .take_while(|l| l.starts_with('|'))
        .map(|l| {
            let mut cells = l.split('|').skip(1).map(str::trim);
            let name = cells.next().unwrap().trim_matches('`').to_owned();
            (name, cells.next().unwrap().parse().unwrap())
        })
        .collect()
}

// Property: every type of the specification comes with its status and its headers, as a problem document that names
// the id of its request, and with input cut at 256 characters. Source of truth: the table of docs/spec/api.md#errors;
// the cases that this build can meet are met on the engines, by a request.
#[tokio::test]
async fn problem_types() {
    /// The type that no code of this build reaches yet (a cut that a question does not keep), and an engine that does
    /// not answer.
    #[utoipa::path(get, path = "/v1/probe/problem/{name}")]
    async fn problem(Path(name): Path<String>) -> Problem {
        match name.as_str() {
            "store" => ReadError::Store(bigbrotr_store::Error::Timeout {
                at: "SELECT 'secret-of-the-record'".to_owned(),
                after_s: 5,
            })
            .into(),
            _ => ReadError::CutNotKept {
                as_of: "2026-12-09".to_owned(),
                available: None,
                instead: Instead::Recipe(12),
            }
            .into(),
        }
    }
    #[utoipa::path(get, path = "/v1/probe/broad")]
    async fn broad(caller: Caller, asked: Asked) -> Result<Document<CountDoc>, Problem> {
        let budget = Budget {
            max_rows_to_read: 1,
            ..ANSWER
        };
        Ok(Document(
            caller.query().count(&asked.filter, None, budget).await?,
        ))
    }

    #[utoipa::path(get, path = "/v1/probe/ops")]
    async fn ops(_: Caller) -> Document<Value> {
        Document(json!({}))
    }

    let db = TempDb::new().await;
    events(&db).await;
    let api = Routes::default()
        .public(__path_problem, problem)
        .public(__path_broad, broad)
        .public(__path_list, list)
        .public(__path_event, event)
        .ops(__path_ops, ops);
    let addr = start(app(&db).await, api, Pages::default()).await;
    // The two serves in which no anonymous request finds a place.
    let refusing = async |limits: Limits| {
        let app = limited(&db, limits, Trust::default()).await;
        let api = Routes::default().public(__path_list, list);
        let addr = start(app, api, Pages::default()).await;
        get(addr, "/v1/probe/events?kinds=1").await
    };
    let read = format!("authorization: Bearer {READ}");

    let long = "é".repeat(300);
    let next = get(addr, "/v1/probe/events?%23t=a,b&limit=1").await.ok()["next"]
        .as_str()
        .unwrap()
        .to_owned();
    let body = format!("{{\"#t\":[\"{}\"]}}", "x".repeat(64 * 1024));
    let mut answers = vec![
        send(
            addr,
            "GET",
            &format!("/v1/probe/events?{}=1", "%C3%A9".repeat(300)),
            &[],
            "",
        )
        .await,
        get(addr, "/v1/probe/problem/cut-not-kept").await,
        get(addr, "/v1/probe/events?kinds=1&search=nostr").await,
        get(addr, &format!("/v1/probe/events?%23t=c&cursor={next}")).await,
        get(addr, "/v1/probe/ops").await,
        send(addr, "GET", "/v1/probe/ops", &[&read], "").await,
        get(addr, &format!("/v1/probe/events/{MISSING}")).await,
        get(addr, &format!("/v1/probe/events/30078:{MISSING}:")).await,
        send(addr, "POST", "/v1/probe/events", &[], &body).await,
        get(addr, "/v1/probe/broad?kinds=1").await,
        refusing(Limits {
            address_open: 0,
            ..HOUR
        })
        .await,
        refusing(Limits {
            anonymous_slots: 0,
            waiting: 0,
            ..HOUR
        })
        .await,
        get(addr, "/v1/probe/problem/store").await,
    ];
    // maintain removed the arrivals up to a day of 2024
    let removed = "INSERT INTO derived (tbl, done_ins, rolled, state, updated) \
                   VALUES ('by_arrival', 0, 20000, 'ok', now())";
    db.postgres().batch_execute(removed).await.unwrap();
    let old = "/v1/probe/events?sort=arrived_ms&arrived_since=2020-01-01";
    answers.push(get(addr, old).await);
    // a miss is no 404 while the index waits for its whole rebuild
    testkit::is_whole(db.postgres(), Locator::IdIndex, false).await;
    answers.push(get(addr, &format!("/v1/probe/events/{MISSING}")).await);
    // no search runs before the end of the build of the text index
    let building = "INSERT INTO role_status (role, at, state, since, fields) VALUES ('maintain', now(), 'running', \
        now(), '{\"text_index\": {\"state\": \"building\", \"progress\": 41, \"kinds\": [[1, 1]], \"stop\": null}}')";
    db.postgres().batch_execute(building).await.unwrap();
    answers.push(get(addr, "/v1/probe/events?kinds=1&search=nostr").await);
    // the engine refuses a read of a table that is gone
    let gone = "DROP TABLE events SYNC";
    db.clickhouse().query(gone).execute().await.unwrap();
    answers.push(get(addr, "/v1/probe/events?kinds=1").await);

    let mut met = BTreeSet::new();
    for answer in &answers {
        let doc = answer.json();
        let name = doc["type"]
            .as_str()
            .unwrap()
            .strip_prefix("/docs/problems#")
            .unwrap();
        assert_eq!(doc["format"], "bigbrotr.problem/1");
        assert_eq!(doc["status"], json!(answer.status), "{name}");
        assert_eq!(
            answer.header("content-type"),
            Some("application/problem+json"),
            "{name}"
        );
        assert_eq!(
            doc["request_id"].as_str(),
            answer.header("x-request-id"),
            "{name}"
        );
        assert_eq!(doc["request_id"].as_str().unwrap().len(), 26);
        assert_eq!(answer.header("cache-control"), Some("no-store"), "{name}");
        assert_eq!(
            answer.header("x-content-type-options"),
            Some("nosniff"),
            "{name}"
        );
        assert_eq!(
            answer.header("vary"),
            Some("authorization, cookie, accept-encoding, origin"),
            "{name}"
        );
        let waits = [
            "rate-limited",
            "index-incomplete",
            "search-building",
            "store-unavailable",
            "busy",
        ]
        .contains(&name);
        assert_eq!(answer.header("retry-after").is_some(), waits, "{name}");
        let wait = doc["retry_after_s"].as_u64().map(|s| s.to_string());
        assert_eq!(answer.header("retry-after"), wait.as_deref(), "{name}");
        assert_eq!(doc.get("needs").is_some(), name == "token-scope", "{doc}");
        assert_eq!(doc.get("quota").is_some(), name == "rate-limited", "{doc}");
        assert_eq!(
            answer.header("www-authenticate").is_some(),
            ["token-required", "restricted-kind"].contains(&name)
        );
        assert_eq!(doc.get("what").is_some(), name == "not-found", "{doc}");
        assert!(!answer.text().contains("secret-of-the-record"));
        met.insert((name.to_owned(), answer.status));
    }
    // no answer has these types yet: there is no ranking and no route of a statistic
    let mut documented = documented_types();
    for (later, status) in [("rank-unavailable", 503), ("statistics-unavailable", 503)] {
        assert!(
            documented.remove(&(later.to_owned(), status)),
            "{later} has no row"
        );
    }
    assert_eq!(met, documented);

    let echoed = &answers[0].json()["errors"][0]["field"];
    assert_eq!(
        echoed.as_str().unwrap(),
        long.chars().take(256).collect::<String>()
    );
}

// Property: two answers that state the same facts at two times have one weak etag, a changed fact has another, and a
// reader that sends the tag back gets `304` with no body; the header of the time is the `as_of_ms` of the document, and
// a document with a cut in its place has no such header. Source of truth: docs/spec/api.md#conventions, "The cut in
// the words of the vocabulary" of docs/spec/api.md#cut, and the weak comparison of RFC 9110, 13.1.2.
#[tokio::test]
async fn etag_304() {
    #[utoipa::path(get, path = "/v1/probe/cut")]
    async fn cut(RawQuery(query): RawQuery) -> Document<Value> {
        let pairs = params::pairs(&query.unwrap()).unwrap();
        let mut doc = json!({"cut": {"as_of": "2026-12-09"}});
        if let Ok(ms) = pairs[0].1.parse::<i64>() {
            doc["as_of_ms"] = json!(ms);
        }
        Document(doc)
    }
    #[utoipa::path(method(get, post), path = "/v1/probe/doc")]
    async fn doc(RawQuery(query): RawQuery) -> Document<Value> {
        let pairs = params::pairs(&query.unwrap()).unwrap();
        Document(
            json!({"fact": pairs[0].1, "nested": {"as_of_ms": 1}, "as_of_ms": pairs[1].1.parse::<i64>().unwrap(),
                "coverage": {"as_of_ms": pairs[1].1.parse::<i64>().unwrap() - 9, "relays_covered": 4}}),
        )
    }
    let db = TempDb::unmigrated().await;
    let api = Routes::default()
        .public(__path_doc, doc)
        .public(__path_cut, cut);
    let addr = start(bare(&db).await, api, Pages::default()).await;

    let first = get(addr, "/v1/probe/doc?fact=a&at=1796000000000").await;
    let later = get(addr, "/v1/probe/doc?fact=a&at=1796000009999").await;
    let changed = get(addr, "/v1/probe/doc?fact=b&at=1796000000000").await;
    let tag = first.header("etag").unwrap().to_owned();
    assert!(tag.starts_with("W/\"") && tag.ends_with('"'), "{tag}");
    assert_ne!(first.body, later.body);
    assert_eq!(later.header("etag"), Some(tag.as_str()));
    assert_ne!(changed.header("etag"), Some(tag.as_str()));
    assert_eq!(first.header("content-type"), Some("application/json"));
    assert_eq!(first.header("x-bigbrotr-as-of-ms"), Some("1796000000000"));
    // a statistic is complete to the insert day of its cut: no header says another time; a count has both
    let cut = get(addr, "/v1/probe/cut?as_of_ms=").await;
    assert_eq!(cut.ok()["cut"]["as_of"], "2026-12-09");
    assert_eq!(cut.header("x-bigbrotr-as-of-ms"), None);
    let count = get(addr, "/v1/probe/cut?as_of_ms=1796000000000").await;
    assert_eq!(count.header("x-bigbrotr-as-of-ms"), Some("1796000000000"));

    let strong = tag.trim_start_matches("W/");
    let known = "/v1/probe/doc?fact=a&at=1796000005555";
    for (method, sent, status) in [
        ("GET", tag.clone(), 304),
        ("GET", strong.to_owned(), 304),
        ("GET", format!("\"other\", {tag}"), 304),
        ("GET", "*".to_owned(), 304),
        ("HEAD", tag.clone(), 304),
        ("GET", "\"other\"".to_owned(), 200),
        ("GET", String::new(), 200),
        ("POST", tag.clone(), 200),
    ] {
        let answer = send(
            addr,
            method,
            known,
            &[&format!("if-none-match: {sent}")],
            "",
        )
        .await;
        assert_eq!(answer.status, status, "{method} {sent}");
        assert_eq!(answer.header("etag"), Some(tag.as_str()), "{method} {sent}");
        assert_eq!(answer.body.is_empty(), status == 304, "{method} {sent}");
        if status == 304 {
            assert_eq!(answer.header("content-type"), None);
            assert!(answer.header("vary").is_some() && answer.header("cache-control").is_some());
        }
    }

    // HEAD: the headers of the GET, and no body
    let head = send(addr, "HEAD", known, &[], "").await;
    assert_eq!((head.status, head.body.len()), (200, 0));
    assert_eq!(head.header("etag"), Some(tag.as_str()));
    assert_eq!(
        head.header("content-length"),
        Some(first.body.len().to_string().as_str())
    );
    let head = send(addr, "HEAD", "/v1/probe/nothing", &[], "").await;
    assert_eq!((head.status, head.body.len()), (404, 0));
}

// Property: a request leaves one line with its method, the template of its route, its status and its id, and no line
// of any level holds a byte of its path, its query string or its headers: a token is its name. Source of truth:
// docs/spec/code.md#logs.
#[tokio::test]
async fn log_has_route_template() {
    #[utoipa::path(get, path = "/v1/probe/events/{id}")]
    async fn missing(Path(_): Path<String>) -> Problem {
        Problem::not_found(Sought::Event, "no event with this reference")
    }
    let log = log();
    let db = TempDb::unmigrated().await;
    let api = Routes::default()
        .public(__path_missing, missing)
        .public(__path_echo, echo);
    let web = Pages::default().public("/login", axum::routing::get(async || "a page"));
    let addr = start(bare(&db).await, api, web).await;

    let secret = "nsec1x";
    let token = OPS;
    let bearer = format!("authorization: Bearer {token}");
    let id = format!("{MISSING}?token={token}&q={secret}");
    let cases = [
        (
            "GET",
            format!("/login?token={token}&q={secret}"),
            "GET",
            "/login",
            200,
        ),
        (
            "GET",
            format!("/v1/probe/events/{id}"),
            "GET",
            "/v1/probe/events/{id}",
            404,
        ),
        (
            "GET",
            format!("/v1/probe/asked?q={secret}"),
            "GET",
            "/v1/probe/asked",
            400,
        ),
        (
            "GET",
            format!("/{secret}/{token}?token={token}"),
            "GET",
            "none",
            404,
        ),
        (
            "GET",
            format!("/v1/relays/wss/{secret}%2F{token}"),
            "GET",
            "none",
            404,
        ),
        (
            "DELETE",
            format!("/login?token={token}"),
            "DELETE",
            "/login",
            405,
        ),
        (
            secret,
            format!("/login?token={token}"),
            "other",
            "/login",
            405,
        ),
    ];
    for (method, target, word, route, status) in cases {
        let answer = send(
            addr,
            method,
            &target,
            &[&bearer, &format!("referer: {secret}")],
            "",
        )
        .await;
        assert_eq!(answer.status, status, "{method} {target}");
        let id = answer.header("x-request-id").unwrap();
        let text = String::from_utf8(log.lock().unwrap().clone()).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .filter(|l| l.contains(id) && l.contains("answered"))
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 1, "{method} {target}: {lines:?}");
        let fields = &lines[0]["fields"];
        assert_eq!(fields["route"], route, "{method} {target}");
        assert_eq!(fields["method"], word);
        assert_eq!(fields["status"], json!(status));
        assert!(fields["ms"].is_u64());
        assert_eq!(fields["token"], "ops");
        assert_eq!(lines[0]["level"], "INFO");
    }
    let text = String::from_utf8(log.lock().unwrap().clone()).unwrap();
    // serve writes the address of the client at the level debug only
    let with_address: BTreeSet<&str> = text
        .lines()
        .filter(|l| l.contains("bigbrotr_serve") && l.contains("127.0.0.1"))
        .map(|l| {
            if l.contains("\"level\":\"DEBUG\"") {
                "debug"
            } else {
                l
            }
        })
        .collect();
    assert_eq!(with_address, BTreeSet::from(["debug"]));
    for hidden in [secret, token, MISSING, "%2F"] {
        assert!(!text.contains(hidden), "{hidden} in a log line");
    }
}

// Property (`http::post_equals_get`): a filter as parameters and as a JSON body gives one page, equal in every key but
// `links`: the path of the request, and none for a body. Source of truth: docs/spec/api.md#query-encoding (a tag value
// with a comma stays one value) and #documents ("Links"), and the three rows of the fixture.
#[tokio::test]
async fn post_equals_get() {
    let db = TempDb::new().await;
    events(&db).await;
    let addr = start(app(&db).await, http::api(), Pages::default()).await;
    let ids = |page: &Value| -> Vec<Value> {
        let items = page["items"].as_array().unwrap().iter();
        items.map(|item| item["event"]["id"].clone()).collect()
    };
    let id = |i: u8| json!(format!("{i:064x}"));
    // the token of `answer`
    let token = format!("authorization: Bearer {OPS}");
    let post = async |target: &str, body: &str| {
        in_time(async || send(addr, "POST", target, &[&token], body).await).await
    };

    // with an end of its own: the one that a list gets without it moves with each minute, between two answers too
    let list = "/v1/events?%23t=a,b&until=4102444800";
    let get = async |more: &str| without_cost(answer(addr, &format!("{list}{more}")).await.ok());
    // the page that a body gets where its parameters get `page`, with its link
    let as_a_body = |page: &Value, link: String| {
        assert_eq!(page["links"], json!({ "self": link }));
        let mut page = page.clone();
        page["links"] = json!({ "self": null });
        page
    };
    let first = get("&limit=2").await;
    assert_eq!(ids(&first), [id(3), id(2)]);
    let body = r##"{"#t":["a,b"],"until":4102444800,"limit":2}"##;
    assert_eq!(
        without_cost(post("/v1/events/query", body).await.ok()),
        as_a_body(&first, format!("{list}&limit=2"))
    );

    let next = first["next"].as_str().unwrap();
    let rest = get(&format!("&cursor={next}")).await;
    assert_eq!((ids(&rest), &rest["next"]), (vec![id(1)], &Value::Null));
    let target = format!("/v1/events/query?cursor={next}");
    let body = r##"{"#t":["a,b"],"until":4102444800}"##;
    assert_eq!(
        without_cost(post(&target, body).await.ok()),
        as_a_body(&rest, format!("{list}&cursor={next}"))
    );

    let split = answer(addr, "/v1/events?%23t=a&%23t=b").await.ok();
    assert_eq!(ids(&split), Vec::<Value>::new());
    for (target, body) in [
        ("/v1/events/query?limit=1", "{}"),
        ("/v1/events/query?cursor=a&cursor=b", "{}"),
        ("/v1/events/query?cursor=", "{}"),
        ("/v1/events/query", "[]"),
        ("/v1/events/query", "{\"kinds\":[1]} {}"),
        ("/v1/events/query", ""),
    ] {
        let answer = post(target, body).await;
        assert_eq!(answer.status, 400, "{target} {body}: {}", answer.text());
        assert_eq!(answer.json()["type"], "/docs/problems#invalid-filter");
    }
}

// Property: a head or a body over its limit, a method a route does not take, and bytes that are no request get their
// answer or the end of their connection, and serve goes on. Source of truth: the row "HTTP request line and headers"
// and "POST body" of docs/spec/security.md#input-limits; RFC 9110, 15.5.6 (`allow`).
#[tokio::test]
async fn hostile_requests() {
    let db = TempDb::unmigrated().await;
    let addr = start(
        bare(&db).await,
        Routes::default().public(__path_echo, echo),
        Pages::default(),
    )
    .await;
    let blank = |answer: &Answer, status: u16| {
        let doc = answer.json();
        assert_eq!(
            (answer.status, &doc["type"]),
            (status, &json!("about:blank")),
            "{doc}"
        );
        assert_eq!(
            answer.header("content-type"),
            Some("application/problem+json")
        );
        assert_eq!(doc["request_id"].as_str(), answer.header("x-request-id"));
    };

    let longest = format!("/v1/{}", "a".repeat(8 * 1024 - 4));
    assert_eq!(get(addr, &longest).await.status, 404);
    blank(&get(addr, &format!("{longest}a")).await, 414);
    let header = |n: usize| format!("x-long: {}", "a".repeat(n));
    assert_eq!(
        send(addr, "GET", "/v1/x", &[&header(16_000)], "")
            .await
            .status,
        404
    );
    blank(
        &send(addr, "GET", "/v1/x", &[&header(16 * 1024)], "").await,
        431,
    );
    blank(
        &send(addr, "GET", "/v1/x", &[&header(63 * 1024)], "").await,
        431,
    );

    // no request exists yet: the answer of the HTTP library
    let lines: Vec<&str> = std::iter::repeat_n("x-line: 1", 101).collect();
    for (answer, status) in [
        (send(addr, "GET", "/v1/x", &lines, "").await, 431),
        (send(addr, "G@T", "/v1/x", &[], "").await, 400),
    ] {
        assert_eq!((answer.status, answer.body.len()), (status, 0));
        assert_eq!(answer.header("x-request-id"), None);
    }

    let answer = send(addr, "DELETE", "/v1/probe/asked", &[], "").await;
    blank(&answer, 405);
    let allow: BTreeSet<&str> = answer
        .header("allow")
        .unwrap()
        .split(',')
        .map(str::trim)
        .collect();
    assert_eq!(allow, BTreeSet::from(["GET", "HEAD", "POST"]));

    // the largest body, and one byte more: by its length, and in chunks, which name no length
    let json = |n: usize| format!("{{\"#t\":[\"{}\"]}}", "x".repeat(n - 11));
    let post = async |body: &str| {
        send(addr, "POST", "/v1/probe/asked", &[], body)
            .await
            .status
    };
    assert_eq!(post(&json(64 * 1024)).await, 200);
    assert_eq!(post(&json(64 * 1024 + 1)).await, 413);
    let chunked = format!("10001\r\n{}\r\n0\r\n\r\n", json(64 * 1024 + 1));
    let chunks = ["transfer-encoding: chunked"];
    let head = "POST /v1/probe/asked HTTP/1.1\r\nhost: serve\r\nconnection: close\r\n";
    let raw = async |bytes: String| {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        // serve can answer and close before it has read everything
        let _ = stream.write_all(bytes.as_bytes()).await;
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer).await;
        answer
    };
    let answer = raw(format!("{head}{}\r\n\r\n{chunked}", chunks[0])).await;
    assert_eq!(Answer::parse(&answer).status, 413);

    // a head that never ends is held up to 64 KiB, and then its connection ends with no answer or with 431
    let endless = raw(format!("GET /v1/x HTTP/1.1\r\n{}", header(1024 * 1024))).await;
    assert!(
        endless.is_empty(),
        "{:?}",
        String::from_utf8_lossy(&endless)
    );
    for junk in [
        "\0\0\0\0\r\n\r\n",
        "GET\r\n\r\n",
        "OPTIONS * HTTP/1.1\r\nhost: s\r\nconnection: close\r\n\r\n",
    ] {
        raw(junk.to_owned()).await;
    }
    // the ports of the metrics are another listener
    for path in [
        "/metrics",
        "/healthz",
        "/readyz",
        "/v1/probe/asked/",
        "//",
        "/%00",
        "/../etc/passwd",
    ] {
        assert_eq!(get(addr, path).await.status, 404, "{path}");
    }
    assert_eq!(get(addr, "/v1/probe/asked?limit=0").await.status, 200);
}

// Property: an error that the router itself makes leaves serve as a problem document, never with the text of the
// library, which repeats bytes of the request: a path that no route has and a part of a path that the route cannot
// read are `404 not-found` with `what` `route`, a fault of a route is `500 internal`, another status `about:blank`.
// Source of truth: "Every error is `application/problem+json`", the row `not-found` and "An error of HTTP itself"
// (docs/spec/api.md#errors).
#[tokio::test]
async fn errors_of_the_router() {
    #[utoipa::path(get, path = "/v1/probe/name/{name}")]
    async fn name(Path(name): Path<String>) -> Document<Value> {
        Document(json!({ "name": name }))
    }
    #[utoipa::path(get, path = "/v1/probe/number/{n}")]
    async fn number(Path(n): Path<u32>) -> Document<Value> {
        Document(json!({ "n": n }))
    }
    // a route whose path has no parameter for its handler
    #[utoipa::path(get, path = "/v1/probe/fault")]
    async fn fault(Path(n): Path<u32>) -> Document<Value> {
        Document(json!({ "n": n }))
    }
    #[utoipa::path(get, path = "/v1/probe/conflict")]
    async fn conflict() -> impl axum::response::IntoResponse {
        StatusCode::CONFLICT
    }
    let log = log();
    let db = TempDb::unmigrated().await;
    let api = Routes::default()
        .public(__path_name, name)
        .public(__path_number, number)
        .public(__path_fault, fault)
        .public(__path_conflict, conflict);
    let addr = start(bare(&db).await, api, Pages::default()).await;

    assert_eq!(
        get(addr, "/v1/probe/name/%C3%A9").await.ok()["name"],
        json!("é")
    );
    assert_eq!(get(addr, "/v1/probe/number/7").await.ok()["n"], json!(7));
    for (target, status, kind) in [
        ("/v1/probe/name/%FF", 404, "/docs/problems#not-found"),
        ("/v1/probe/number/%FF", 404, "/docs/problems#not-found"),
        ("/v1/probe/number/abc", 404, "/docs/problems#not-found"),
        (
            "/v1/probe/number/4294967296",
            404,
            "/docs/problems#not-found",
        ),
        ("/v1/probe/nothing", 404, "/docs/problems#not-found"),
        (
            "/v1/relays/wss/EXAMPLE.com",
            404,
            "/docs/problems#not-found",
        ),
        ("/v1/probe/fault", 500, "/docs/problems#internal"),
        ("/v1/probe/conflict", 409, "about:blank"),
    ] {
        let answer = get(addr, target).await;
        let doc = answer.json();
        assert_eq!(
            (answer.status, &doc["type"], &doc["status"]),
            (status, &json!(kind), &json!(status)),
            "{target}: {doc}"
        );
        let what = (status == 404).then(|| json!("route"));
        assert_eq!(doc.get("what"), what.as_ref(), "{target}: {doc}");
        assert_eq!(
            answer.header("content-type"),
            Some("application/problem+json"),
            "{target}"
        );
        assert_eq!(doc["request_id"].as_str(), answer.header("x-request-id"));
        assert_eq!(answer.header("cache-control"), Some("no-store"));
        for text in ["Invalid URL", "abc", "u32", "path arguments"] {
            assert!(!answer.text().contains(text), "{target}: {doc}");
        }
        // `internal` sends the reader to the logs: the line of this request has the words of the library.
        let id = answer.header("x-request-id").unwrap();
        let text = String::from_utf8(log.lock().unwrap().clone()).unwrap();
        let mut lines = text.lines().filter(|l| l.contains(id));
        let cause = lines.any(|l| l.contains("\"ERROR\"") && l.contains("path arguments"));
        assert_eq!(cause, status == 500, "{target}");
    }
}

// Property: a client that waits holds a connection for a bounded time: 10 s for a head, also when its bytes keep
// coming, 60 s with no request, 60 s when it does not read its answer, 10 s for a body; and an answer that takes long
// is not cut. Source of truth: "header read 10 s, idle keep-alive 60 s" (docs/spec/security.md#hostile-reader), read
// on the paused clock of tokio, which moves to the next deadline when nothing else can go on.
#[tokio::test]
async fn slow_clients_end() {
    #[utoipa::path(get, path = "/v1/probe/large")]
    async fn large() -> Document<Value> {
        Document(json!({"text": "x".repeat(64 * 1024 * 1024)}))
    }
    #[utoipa::path(get, path = "/v1/probe/long")]
    async fn long() -> Document<Value> {
        tokio::time::sleep(Duration::from_secs(300)).await;
        Document(json!({"text": "done"}))
    }
    let db = TempDb::unmigrated().await;
    let api = Routes::default()
        .public(__path_large, large)
        .public(__path_long, long)
        .public(__path_echo, echo);
    let addr = start(bare(&db).await, api, Pages::default()).await;
    tokio::time::pause();
    let started = tokio::time::Instant::now();
    let took = move |from: Duration| (started.elapsed() - from).as_secs();
    let at = move || started.elapsed();
    let get = "HTTP/1.1\r\nhost: serve\r\n\r\n";

    // half a head, and one byte of it every second
    let from = at();
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"GET /v1/x HTTP/1.1\r\nx: ")
        .await
        .unwrap();
    let mut drip = tokio::time::interval(Duration::from_secs(1));
    let mut byte = [0];
    let ended = loop {
        tokio::select! {
            read = stream.read(&mut byte) => break read,
            _ = drip.tick() => { let _ = stream.write_all(b"a").await; }
        }
    };
    assert!(matches!(ended, Ok(0) | Err(_)), "an answer to half a head");
    assert_eq!(took(from), 10);

    // no request after an answer: the head of the next one has its own 10 s
    let mut stream = TcpStream::connect(addr).await.unwrap();
    for wait in [0, 59, 59] {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        stream
            .write_all(format!("GET /v1/x {get}").as_bytes())
            .await
            .unwrap();
        let mut head = [0; 12];
        stream.read_exact(&mut head).await.unwrap();
        assert_eq!(&head, b"HTTP/1.1 404");
        let mut rest = Vec::new();
        while !rest.ends_with(b"}") {
            rest.push(stream.read_u8().await.unwrap());
        }
    }
    let from = at();
    assert_eq!(stream.read(&mut byte).await.unwrap(), 0);
    assert_eq!(took(from), 60);

    // serve works for 300 s: the client only waits, and gets its answer
    let from = at();
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(format!("GET /v1/probe/long {get}").as_bytes())
        .await
        .unwrap();
    let mut head = [0; 12];
    stream.read_exact(&mut head).await.unwrap();
    assert_eq!((&head, took(from)), (b"HTTP/1.1 200", 300));

    // a body that stops
    let from = at();
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let half = "POST /v1/probe/asked HTTP/1.1\r\nhost: s\r\nconnection: close\r\ncontent-length: 9\r\n\r\n{";
    stream.write_all(half.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.unwrap();
    assert_eq!((Answer::parse(&answer).status, took(from)), (408, 10));

    // an answer that nobody reads: serve lets go of it, so what the kernel still holds is not the whole of it
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(format!("GET /v1/probe/large {get}").as_bytes())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(61)).await;
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer).await;
    assert!(answer.starts_with(b"HTTP/1.1 200"));
    assert!(answer.len() < 64 * 1024 * 1024, "{}", answer.len());
}

// Property: a client that has not sent its whole request holds the door against nobody: with every place taken, all but one
// by the half of a body, a new client gets its answer in the place of the one that waits the longest, which gets none. The
// request on which serve works, older than all of them, gets its answer whole. Source of truth: "at most 1,024 open
// connections", and 10 s for a body, whose end is a `408` (docs/spec/security.md#hostile-reader).
#[tokio::test(flavor = "multi_thread")]
async fn half_a_request_holds_no_door() {
    let (entered, asked) = tokio::sync::oneshot::channel::<()>();
    let (release, held) = tokio::sync::oneshot::channel::<()>();
    let once = Arc::new(Mutex::new(Some((entered, held))));
    let held = move || {
        let (entered, held) = once.lock().unwrap().take().unwrap();
        async move {
            entered.send(()).unwrap();
            held.await.unwrap();
            "whole"
        }
    };
    let web = Pages::default()
        .public("/held", axum::routing::get(held))
        .public("/page", axum::routing::get(async || "a page"));
    let db = TempDb::unmigrated().await;
    let api = Routes::default().public(__path_echo, echo);
    let addr = start(bare(&db).await, api, web).await;
    let at_work = tokio::spawn(async move { get(addr, "/held").await });
    asked.await.unwrap();
    let half = "POST /v1/probe/asked HTTP/1.1\r\nhost: s\r\ncontent-length: 9\r\n\r\n{";
    let mut waiting = Vec::new();
    for _ in 1..1024 {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(half.as_bytes()).await.unwrap();
        waiting.push(stream);
    }

    assert_eq!(get(addr, "/page").await.text(), "a page");
    let mut answer = Vec::new();
    // its end can be a reset
    let _ = waiting[0].read_to_end(&mut answer).await;
    assert_eq!(String::from_utf8(answer).unwrap(), "");
    release.send(()).unwrap();
    assert_eq!(at_work.await.unwrap().text(), "whole");
}

// Property: a stop ends no answer in the middle and takes no new connection. Source of truth: a client that asked
// before the stop, and docs/spec/code.md#roles (a role ends clean on its signal).
#[tokio::test]
async fn stop_after_the_answers() {
    let (entered, asked) = tokio::sync::oneshot::channel::<()>();
    let (release, held) = tokio::sync::oneshot::channel::<()>();
    let once = Arc::new(Mutex::new(Some((entered, held))));
    let web = Pages::default().public(
        "/held",
        axum::routing::get(move || {
            let (entered, held) = once.lock().unwrap().take().unwrap();
            async move {
                entered.send(()).unwrap();
                held.await.unwrap();
                "whole"
            }
        }),
    );
    let db = TempDb::unmigrated().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = http::router(bare(&db).await, Some(Routes::default()), web);
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn(http::serve(listener, router, async {
        stopped.await.unwrap()
    }));

    let mut idle = TcpStream::connect(addr).await.unwrap();
    let answer = tokio::spawn(async move { get(addr, "/held").await });
    asked.await.unwrap();
    stop.send(()).unwrap();
    assert_eq!(
        idle.read(&mut [0]).await.unwrap(),
        0,
        "a connection with no request ends at once"
    );
    assert!(TcpStream::connect(addr).await.is_err());
    assert!(!serving.is_finished());
    release.send(()).unwrap();
    assert_eq!(answer.await.unwrap().text(), "whole");
    serving.await.unwrap().unwrap();
}

// Property: `/openapi.json` is an OpenAPI 3.1 document that names each route that was added, with its method, and no
// route of the web interface. Source of truth: docs/spec/api.md#openapi and the annotations of the two probes.
#[tokio::test]
async fn openapi_names_the_routes() {
    let db = TempDb::unmigrated().await;
    let api = Routes::default()
        .public(__path_event, event)
        .public(__path_list, list);
    let web = Pages::default().public("/page", axum::routing::get(async || "a page"));
    let addr = start(bare(&db).await, api, web).await;
    let answer = get(addr, "/openapi.json").await;
    assert_eq!(answer.header("content-type"), Some("application/json"));
    let doc = answer.json();
    assert_eq!(doc["openapi"], "3.1.0");
    assert_eq!(doc["info"]["title"], "BigBrotr");
    let paths: Vec<(&String, Vec<&String>)> = doc["paths"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(path, item)| (path, item.as_object().unwrap().keys().collect()))
        .collect();
    assert_eq!(
        paths,
        [
            (
                &"/v1/probe/events".to_owned(),
                vec![&"get".to_owned(), &"post".to_owned()]
            ),
            (&"/v1/probe/events/{id}".to_owned(), vec![&"get".to_owned()]),
        ]
    );
}

// Property (`http::csv_file_name_is_safe`): the name of a file has the installation, the question, its filter and its cut,
// each in the characters `a-z0-9-`, so neither the name that an operator wrote nor a value of the filter ends the header
// or starts another one; with no name, or one with no such character, it has the 8 characters after `npub1`. A secret
// path of a relay is not in it. A `#` here is a hash of the filter. Source of truth: docs/spec/api.md#res-stats ("As a
// file, and against another period") and the cut of the JSON twin.
#[tokio::test]
async fn csv_file_name_is_safe() {
    let db = crate::recorded::world().await;
    let reader = db.reader().await;
    let npub = "npub180cvv07tjdrrgpa0j7j7tmnyl2yr6yr7l8j4s3evf6u64th6gkwsyjh6w6";
    let key = "f1e2d3c4b5a6f7e8d9c0b1a2f3e4d5c6b7a8f9e0d1c2b3a4f5e6d7c8b9a0f1e2";
    let long = "x".repeat(40);
    for (name, npub, slug) in [
        (
            Some("Obs \"1\"/x\r\nset-cookie: a"),
            Some(npub),
            "obs-1-x-set-cookie-a",
        ),
        (Some("Obs \"1\"/x\n"), None, "obs-1-x"),
        (Some(&*long), None, &long[..32]),
        (Some("\u{65e5}\u{672c}"), Some(npub), "80cvv07t"),
        (None, Some(npub), "80cvv07t"),
        (None, None, "unnamed"),
    ] {
        let source = Source {
            name: name.map(str::to_owned),
            npub: npub.map(str::to_owned),
        };
        let store = db.store_as(&reader).await;
        let core = query_of(&db, store, KindPolicy::all(Level::Full), source).await;
        let addr = start(private(&db, core).await, http::api(), Pages::default()).await;
        for (path, says) in [
            ("/v1/stats/replication?month=2026-11", "replication-2026-11"),
            (
                "/v1/stats/events?since=2026-10&until=2026-11&kinds=1,7",
                "events-2026-10-2026-11-kinds-1-7",
            ),
            // no start: the name says that of the recent period
            ("/v1/stats/delay", "delay-since-@"),
            ("/v1/relays?q=a%22%0D%0Ax:%20y", "relays-q-a-x-y-#"),
            (
                &format!("/v1/relays?relay=wss://paid.example.com/{key}"),
                "relays-relay-wss-paid-example-com-hidden-#",
            ),
        ] {
            let doc = answer(addr, path).await.ok();
            let as_of = match doc["cut"]["as_of"].as_str() {
                Some(day) => day.to_owned(),
                None => created_day(doc["as_of_ms"].as_u64().unwrap() / 1000),
            };
            let since = doc["range"]["since"].as_str().unwrap_or_default();
            let says = says.replace('@', since);
            let with = if path.contains('?') { '&' } else { '?' };
            let file = answer(addr, &format!("{path}{with}format=csv")).await;
            assert_eq!(file.status, 200, "{path}: {}", file.text());
            let name = file.header("content-disposition").unwrap();
            let start = format!("attachment; filename=\"bigbrotr-{slug}-{says}");
            let rest = name.strip_prefix(start.trim_end_matches('#'));
            let mut rest = rest.unwrap_or_else(|| panic!("{path}: {name}"));
            if says.ends_with('#') {
                let hash;
                (hash, rest) = rest.split_at(8);
                assert!(
                    hash.bytes().all(|b| b"0123456789abcdef".contains(&b)),
                    "{name}"
                );
            }
            assert_eq!(rest, format!("-as-of-{as_of}.csv\""), "{path}: {name}");
            assert_eq!(file.header("content-type"), Some("text/csv; charset=utf-8"));
            assert_eq!(file.header("set-cookie"), None);
        }
    }
}

// Property (`http::csv_file_names_differ`): two filters of one question never have one name with no sign of it: a range
// that is open at one end is no month, each parameter has its value, and a filter that is cut, or a text that these
// characters cannot tell from another one, ends with a hash; the order of the parameters changes nothing. Two secret
// paths of one host have one name, which says `hidden`: the hash is not of the path. Source of truth:
// docs/spec/api.md#res-stats ("As a file, and against another period"), and the parameters of `/openapi.json`.
#[tokio::test]
async fn csv_file_names_differ() {
    let db = crate::recorded::world().await;
    let addr = start(app(&db).await, http::api(), Pages::default()).await;
    let named = async |path: &str| {
        let file = answer(addr, &format!("{path}&format=csv")).await;
        assert_eq!(file.status, 200, "{path}: {}", file.text());
        let name = file.header("content-disposition").unwrap();
        let name = name.strip_prefix("attachment; filename=\"bigbrotr-unnamed-");
        let (name, _) = name.unwrap().split_once("-as-of-").unwrap();
        name.to_owned()
    };
    for (path, name) in [
        ("/v1/stats/events?month=2026-11", "events-2026-11"),
        ("/v1/stats/events?since=2026-11", "events-since-2026-11"),
        // the 30 days that end with that month, as with their start written out
        (
            "/v1/stats/events?until=2026-11",
            "events-2026-11-01-2026-11",
        ),
        (
            "/v1/stats/events?since=2026-11-01&until=2026-11",
            "events-2026-11-01-2026-11",
        ),
        ("/v1/stats/events?since=all", "events-since-all"),
        (
            "/v1/stats/events?until=2026-11&kinds=1&since=2026-10",
            "events-2026-10-2026-11-kinds-1",
        ),
        (
            "/v1/stats/selective-absence?month=2026-11&relay_share=0.25",
            "selective-absence-2026-11-relay-share-0-25",
        ),
        (
            "/v1/stats/selective-absence?month=2026-11&relay_share=.1",
            "selective-absence-2026-11-relay-share-0-1",
        ),
        (
            "/v1/stats/selective-absence?month=2026-11&relay_share=1",
            "selective-absence-2026-11-relay-share-1",
        ),
        (
            "/v1/stats/overlap?month=2026-11&group_containment=1e-2",
            "overlap-2026-11-group-containment-0-01",
        ),
        ("/v1/relays?q=nostr", "relays-q-nostr"),
    ] {
        assert_eq!(named(path).await, name, "{path}");
    }
    for (path, alike, start) in [
        ("/v1/relays?q=a.b", "/v1/relays?q=a-b", "relays-q-a-b-"),
        (
            "/v1/relays?q=%E6%97%A5",
            "/v1/relays?q=%E6%9D%B1",
            "relays-q-",
        ),
        (
            "/v1/relays?q=a&sort=relay",
            "/v1/relays?q=a-sort-relay",
            "relays-q-a-sort-relay",
        ),
        (
            "/v1/relays?relay=wss://a.b.example",
            "/v1/relays?relay=wss://a-b.example",
            "relays-relay-wss-a-b-example-",
        ),
        (
            "/v1/stats/zaps?target_type=p",
            "/v1/stats/zaps?target_type=P",
            "zaps-since-2026-01-target-type-p",
        ),
        (
            &format!("/v1/stats/zaps?target={}b", "a".repeat(63)),
            &format!("/v1/stats/zaps?target={}c", "a".repeat(63)),
            "zaps-since-2026-01-target-aaaaaaaa",
        ),
    ] {
        let [one, other] = [named(path).await, named(alike).await];
        assert!(
            one.starts_with(start) && other.starts_with(start),
            "{one}, {other}"
        );
        assert_ne!(one, other);
    }
    let pair = "/v1/stats/overlap?month=2026-11&relay_a=wss://r1.example&relay_b=wss://r2.example";
    let start = "overlap-2026-11-relay-a-wss-r1-example-relay-b-wss-r2-example-";
    let pair = named(pair).await;
    assert_eq!(pair.strip_prefix(start).map(str::len), Some(8), "{pair}");
    assert_eq!(
        named("/v1/relays?q=a.b&state=active").await,
        named("/v1/relays?state=active&q=a.b").await
    );
    let secret = |digit: &str| format!("/v1/relays?relay=wss://paid.example/{}", digit.repeat(64));
    let hidden = named(&secret("a")).await;
    assert!(
        hidden.starts_with("relays-relay-wss-paid-example-hidden-"),
        "{hidden}"
    );
    assert_eq!(named(&secret("b")).await, hidden);
    // the same URL in the field of a part of a host
    let host = |digit: &str| secret(digit).replace("?relay=", "?q=");
    let in_host = named(&host("a")).await;
    assert!(
        in_host.starts_with("relays-q-wss-paid-example-hidden-"),
        "{in_host}"
    );
    assert_eq!(named(&host("b")).await, in_host);
    let path = named("/v1/relays?relay=wss://paid.example/hidden").await;
    assert_ne!(path, hidden);
    // a new parameter that takes any text needs a pair above, and its place in `ANY_TEXT`
    let document = crate::openapi::document();
    let mut texts = BTreeSet::new();
    for route in document["paths"].as_object().unwrap().values() {
        let given = route["get"]["parameters"].as_array().into_iter().flatten();
        let given: Vec<&Value> = given.collect();
        if !given.iter().any(|p| p["name"] == "format") {
            continue;
        }
        texts.extend(given.into_iter().filter_map(|p| {
            let items = &p["schema"]["items"];
            let schema = if items.is_object() {
                items
            } else {
                &p["schema"]
            };
            let is_any = schema["type"] == "string"
                && schema.get("enum").is_none()
                && schema.get("pattern").is_none();
            is_any.then(|| p["name"].as_str().unwrap().to_owned())
        }));
    }
    // these have one form each: a country is two letters, an end of a range a day or a month; `cursor` is no filter
    let closed = ["country", "cursor", "since", "until"];
    texts.retain(|name| !closed.contains(&&**name));
    let known = ["q", "relay", "relay_a", "relay_b", "software", "target"];
    assert_eq!(texts.iter().collect::<Vec<_>>(), known);
    let kinds = |last: u16| {
        let kinds: Vec<String> = (1000..1030).chain([last]).map(|k| k.to_string()).collect();
        format!("/v1/stats/events?month=2026-11&kinds={}", kinds.join(","))
    };
    let [one, other] = [named(&kinds(1)).await, named(&kinds(7)).await];
    assert_ne!(one, other);
    for name in [one, other] {
        assert!(
            name.starts_with("events-2026-11-kinds-1000-1001-"),
            "{name}"
        );
        assert!(name.len() <= "events-".len() + 64, "{name}");
    }
}

// Property: a browser keeps an answer to a token and asks again with its tag, for a statistic also when a later day has
// closed since; a proxy keeps an anonymous answer for a minute, and it says nothing of a quota; nobody keeps an
// operator resource, a problem, the login or a page with a session; and no answer to a token is for a shared cache.
// Source of truth: docs/spec/api.md#conventions ("Headers") and docs/spec/web.md#speed (the table of the headers).
#[tokio::test]
async fn cache_rules() {
    static CLOSED: AtomicU64 = AtomicU64::new(9);
    #[utoipa::path(get, path = "/v1/probe/cut")]
    async fn cut(_: Caller) -> Document<Value> {
        let day = CLOSED.fetch_add(1, Ordering::Relaxed);
        let rebuilding = (day > 9).then(|| json!({"from": "2026-12-01"}));
        Document(json!({
            "cut": {"as_of": "2026-12-09"},
            "complete_to": format!("2026-12-{day:02}"),
            "rebuilding": rebuilding,
            "n": 7,
        }))
    }
    #[utoipa::path(get, path = "/v1/status")]
    async fn status(_: Caller) -> Document<Value> {
        Document(json!({"as_of_ms": 1}))
    }
    let db = TempDb::unmigrated().await;
    let api = Routes::default()
        .public(__path_cut, cut)
        .public(__path_echo, echo)
        .ops(__path_status, status);
    let web = bigbrotr_serve::web::pages().public("/page", axum::routing::get(async || "a page"));
    let addr = start(bare(&db).await, api, web).await;
    let cache = |answer: &Answer| answer.header("cache-control").unwrap().to_owned();
    let bearer = |secret: &str| format!("authorization: Bearer {secret}");
    let set = get(addr, &format!("/login?token={OPS}")).await;
    let set = set.header("set-cookie").unwrap().to_owned();
    let cookie = format!("cookie: {}", set.split(';').next().unwrap());

    for who in [&bearer(OPS), &bearer(READ), &cookie] {
        for target in ["/v1/probe/cut", "/v1/probe/asked?kinds=1"] {
            let first = send(addr, "GET", target, &[who], "").await;
            assert_eq!(
                (first.status, cache(&first).as_str()),
                (200, "private, no-cache")
            );
            let tag = format!("if-none-match: {}", first.header("etag").unwrap());
            let again = send(addr, "GET", target, &[who, &tag], "").await;
            assert_eq!((again.status, again.body.len()), (304, 0), "{target}");
            assert_eq!(cache(&again), "private, no-cache");
            assert_eq!(again.header("etag"), first.header("etag"));
        }
        for target in [
            "/v1/status",
            "/v1/none",
            "/v1/probe/asked?kinds=x",
            "/login",
            "/page",
        ] {
            let answer = send(addr, "GET", target, &[who], "").await;
            assert_eq!(cache(&answer), "no-store", "{target}");
        }
    }
    for target in [
        "/v1/probe/cut",
        "/v1/probe/asked?kinds=1",
        "/openapi.json",
        "/page",
    ] {
        let answer = get(addr, target).await;
        assert_eq!(
            (answer.status, cache(&answer).as_str()),
            (200, "public, max-age=60")
        );
        assert_eq!(answer.header("ratelimit"), None);
        assert_eq!(answer.header("ratelimit-policy"), None);
    }
    for target in ["/v1/status", "/v1/none", "/none", "/login"] {
        assert_eq!(cache(&get(addr, target).await), "no-store", "{target}");
    }
}

/// The body as the client reads it.
fn unpacked(answer: &Answer) -> Vec<u8> {
    let body = answer.body.as_slice();
    match answer.header("content-encoding") {
        Some("zstd") => zstd::decode_all(body).unwrap(),
        Some("gzip") => {
            let mut plain = Vec::new();
            GzDecoder::new(body).read_to_end(&mut plain).unwrap();
            plain
        }
        _ => body.to_vec(),
    }
}

// Property: a body of 1 KiB or more, also that of an error, comes as `zstd` to a client that names it, else as `gzip` to
// one that names that, and is the plain body after decoding; a smaller one, one for a client that names neither or gives
// them the weight 0, and one of a font come as they are. A file of the build comes the same way, in no more bytes than the
// encoders make of it at their usual levels. `HEAD` has the headers of the `GET` in each encoding and no body, and a `304`
// has no encoding. Source of truth: RFC 9110, 9.3.2 and 12.5.3, the decoders of both codings, and the bodies written here.
#[tokio::test]
async fn compression() {
    #[utoipa::path(get, path = "/v1/probe/bytes/{n}")]
    async fn bytes(Path(n): Path<usize>) -> Document<Value> {
        Document(json!({ "text": "nostr ".repeat(n / 6) }))
    }
    let db = TempDb::unmigrated().await;
    let api = Routes::default().public(__path_bytes, bytes);
    let addr = start(bare(&db).await, api, bigbrotr_serve::web::pages()).await;
    let large = "/v1/probe/bytes/102400";
    let plain = get(addr, large).await;
    assert_eq!(plain.header("content-encoding"), None);
    assert!(plain.body.len() > 100 * 1024 - 6);
    for (takes, coding) in [
        ("zstd", Some("zstd")),
        ("gzip, deflate, br, zstd", Some("zstd")),
        ("gzip;q=1.0, ZSTD;q=0.5", Some("zstd")),
        ("gzip", Some("gzip")),
        ("deflate, GZIP;q=0.5, br", Some("gzip")),
        ("zstd; q=0.000, gzip", Some("gzip")),
        ("*", None),
        ("zstd;q=0", None),
        ("gzip;q=0, zstd;q=0", None),
        ("br, deflate", None),
        ("identity", None),
    ] {
        let takes = format!("accept-encoding: {takes}");
        let answer = send(addr, "GET", large, &[&takes], "").await;
        let encoding = answer.header("content-encoding");
        assert_eq!(encoding, coding, "{takes}");
        let length = answer.body.len().to_string();
        assert_eq!(
            answer.header("content-length"),
            Some(length.as_str()),
            "{takes}"
        );
        if coding.is_some() {
            assert!(answer.body.len() < 10 * 1024, "{length}");
        }
        assert!(unpacked(&answer) == plain.body, "{takes}: another body");
        assert_eq!(answer.header("etag"), plain.header("etag"));

        let head = send(addr, "HEAD", large, &[&takes], "").await;
        assert_eq!((head.status, head.body.len()), (200, 0), "{takes}");
        for name in ["content-length", "content-encoding", "etag", "content-type"] {
            assert_eq!(head.header(name), answer.header(name), "{takes} {name}");
        }
        let tag = format!("if-none-match: {}", plain.header("etag").unwrap());
        let same = send(addr, "GET", large, &[&takes, &tag], "").await;
        assert_eq!((same.status, same.body.len()), (304, 0), "{takes}");
        assert_eq!(same.header("content-encoding"), None, "{takes}");
    }
    let takes = ["accept-encoding: zstd"];
    let small = send(addr, "GET", "/v1/probe/bytes/900", &takes, "").await;
    assert_eq!(small.header("content-encoding"), None);
    assert!(small.ok()["text"].as_str().unwrap().starts_with("nostr"));
    // The limit itself: `{"text":"…"}` around 1,014 bytes of text is 1,025 bytes.
    let edge = send(addr, "GET", "/v1/probe/bytes/1014", &takes, "").await;
    assert_eq!(edge.header("content-encoding"), Some("zstd"));

    let page = get(addr, "/login").await;
    let packed = send(addr, "GET", "/login", &takes, "").await;
    assert_eq!(packed.header("content-encoding"), Some("zstd"));
    assert_eq!(unpacked(&packed), page.body);
    let takes_gzip = ["accept-encoding: gzip"];
    let error = send(addr, "GET", "/no-such-page", &takes_gzip, "").await;
    let seen = (error.status, error.header("content-encoding"));
    assert_eq!(seen, (404, Some("gzip")));
    assert!(unpacked(&error).trim_ascii_end().ends_with(b"</html>"));

    let style = page
        .text()
        .split('"')
        .find(|t| t.ends_with(".css"))
        .unwrap();
    let sheet = get(addr, style).await;
    assert_eq!(sheet.header("content-encoding"), None);
    let zstd = zstd::encode_all(sheet.body.as_slice(), 3).unwrap();
    let mut gzip = Vec::new();
    GzEncoder::new(sheet.body.as_slice(), Compression::default())
        .read_to_end(&mut gzip)
        .unwrap();
    for (coding, usual) in [("zstd", zstd), ("gzip", gzip)] {
        let takes = format!("accept-encoding: {coding}");
        for method in ["GET", "HEAD"] {
            let packed = send(addr, method, style, &[&takes], "").await;
            assert_eq!(packed.header("content-encoding"), Some(coding));
            assert_eq!(packed.header("content-type"), sheet.header("content-type"));
            assert_eq!(
                packed.header("cache-control"),
                sheet.header("cache-control")
            );
            let length: usize = packed.header("content-length").unwrap().parse().unwrap();
            assert!(length <= usual.len(), "{coding}: {length}");
            if method == "GET" {
                assert!(unpacked(&packed) == sheet.body, "{coding}: another sheet");
            }
        }
    }
    let font = sheet.text().split("url(").find_map(|t| {
        let name = t.split(')').next()?.trim_matches('"');
        name.ends_with(".woff2").then(|| name.to_owned())
    });
    let folder = style.rsplit_once('/').unwrap().0;
    let font = send(
        addr,
        "GET",
        &format!("{folder}/{}", font.unwrap()),
        &takes,
        "",
    )
    .await;
    assert_eq!((font.status, font.header("content-encoding")), (200, None));
}
