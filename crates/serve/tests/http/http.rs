use std::collections::BTreeSet;
use std::io::Read as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, RawQuery};
use axum::http::StatusCode;

use bigbrotr_core::doc::Sought;
use bigbrotr_core::url::canonical;
use bigbrotr_serve::http::{
    self, Caller, Document, Pages, Problem, Relay, Routes, link,
    params::{self, Params},
};
use bigbrotr_store::chain::Wall;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::testkit::TempDb;
use flate2::Compression;
use flate2::read::{GzDecoder, GzEncoder};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::common::{Answer, OPS, READ, bare, get, log, send, start};

const MISSING: &str = "eeeeeeeeeeeeeeee00000000000000000000000000000000000000000000000e";

/// The kinds as the parameters were read, with no read of an engine.
#[utoipa::path(method(get, post), path = "/v1/probe/asked")]
async fn echo(mut p: Params) -> Result<Document<Value>, Problem> {
    let kinds = p.list("kind", params::number::<u16>);
    p.done()?;
    Ok(Document(json!({ "kinds": kinds })))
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
                "readings": link("/v1/relays", &relay, Some("readings")),
                "checks": link("/v1/relays", &relay, Some("checks")),
                "docs": link("/v1/relays", &relay, Some("docs")),
                "docs/ab01": link("/v1/relays", &relay, Some("docs/ab01")),
            },
        }))
    }
    #[utoipa::path(get, path = "/v1/relays/{relay}/-/readings")]
    async fn readings(Relay(relay): Relay) -> Document<Value> {
        Document(json!({"route": "readings", "url": relay.as_str()}))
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
        .query("SELECT url FROM relay_url ORDER BY id", &[])
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(stored.len(), 6, "{stored:?}");

    let api = Routes::default()
        .public(__path_relay, relay)
        .public(__path_readings, readings)
        .public(__path_checks, checks)
        .public(__path_docs, docs)
        .public(__path_version, version)
        .public(__path_counts, counts);
    let addr = start(bare(&db).await, api, Pages::default()).await;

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
    ] {
        let answer = get(addr, absent).await;
        assert_eq!(answer.status, 404, "{absent}: {}", answer.text());
    }
}

// Property: two answers that state the same facts at two times have one weak etag, a changed fact has another, and a
// reader that sends the tag back gets `304` with no body; the header of the time is the `as_of_ms` of the document.
// Source of truth: the weak comparison of RFC 9110, 13.1.2.
#[tokio::test]
async fn etag_304() {
    #[utoipa::path(method(get, post), path = "/v1/probe/doc")]
    async fn doc(RawQuery(query): RawQuery) -> Document<Value> {
        let pairs = params::pairs(&query.unwrap()).unwrap();
        Document(
            json!({"fact": pairs[0].1, "nested": {"as_of_ms": 1}, "as_of_ms": pairs[1].1.parse::<i64>().unwrap(),
                "coverage": {"as_of_ms": pairs[1].1.parse::<i64>().unwrap() - 9, "relays_covered": 4}}),
        )
    }
    let db = TempDb::unmigrated().await;
    let api = Routes::default().public(__path_doc, doc);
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

// Property: a head or a body over its limit, a method a route does not take, and bytes that are no request get their
// answer or the end of their connection, and serve goes on. Source of truth: the row "HTTP request line and headers"
// and "POST body" of docs/spec/security.md#input-limits; RFC 9110, 15.5.6 (`allow`).
#[tokio::test]
async fn hostile_requests() {
    let db = TempDb::unmigrated().await;
    let api = http::api().public(__path_echo, echo);
    let addr = start(bare(&db).await, api, Pages::default()).await;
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

    // the largest body, which is read and is no filter, and one byte more: by its length, and in chunks, which name no length
    let text = |n: usize| "x".repeat(n);
    let post = async |body: &str| send(addr, "POST", "/v1/events", &[], body).await.status;
    assert_eq!(post(&text(64 * 1024)).await, 400);
    assert_eq!(post(&text(64 * 1024 + 1)).await, 413);
    let chunked = format!("10001\r\n{}\r\n0\r\n\r\n", text(64 * 1024 + 1));
    let chunks = ["transfer-encoding: chunked"];
    let head = "POST /v1/events HTTP/1.1\r\nhost: serve\r\nconnection: close\r\n";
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
    assert_eq!(get(addr, "/v1/probe/asked?kind=0").await.status, 200);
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
    let api = http::api()
        .public(__path_large, large)
        .public(__path_long, long);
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
    let half =
        "POST /v1/events HTTP/1.1\r\nhost: s\r\nconnection: close\r\ncontent-length: 9\r\n\r\n{";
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
    let addr = start(bare(&db).await, http::api(), web).await;
    let at_work = tokio::spawn(async move { get(addr, "/held").await });
    asked.await.unwrap();
    let half = "POST /v1/events HTTP/1.1\r\nhost: s\r\ncontent-length: 9\r\n\r\n{";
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
    #[utoipa::path(get, path = "/v1/probe/one/{id}")]
    async fn one(Path(_): Path<String>) -> Document<Value> {
        Document(json!({}))
    }
    let api = Routes::default()
        .public(__path_one, one)
        .public(__path_echo, echo);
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
                &"/v1/probe/asked".to_owned(),
                vec![&"get".to_owned(), &"post".to_owned()]
            ),
            (&"/v1/probe/one/{id}".to_owned(), vec![&"get".to_owned()]),
        ]
    );
}

// Property: a browser keeps an answer to a token and asks again with its tag; a proxy keeps an anonymous answer for a minute, and it says nothing of a quota; nobody keeps an
// operator resource, a problem, the login or a page with a session; and no answer to a token is for a shared cache.
// Source of truth: docs/spec/api.md#conventions ("Headers") and docs/spec/web.md#speed (the table of the headers).
#[tokio::test]
async fn cache_rules() {
    #[utoipa::path(get, path = "/v1/status")]
    async fn status(_: Caller) -> Document<Value> {
        Document(json!({"as_of_ms": 1}))
    }
    let db = TempDb::unmigrated().await;
    let api = Routes::default()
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
        for target in ["/v1/probe/asked?kind=1"] {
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
            "/v1/probe/asked?kind=x",
            "/login",
            "/page",
        ] {
            let answer = send(addr, "GET", target, &[who], "").await;
            assert_eq!(cache(&answer), "no-store", "{target}");
        }
    }
    for target in ["/v1/probe/asked?kind=1", "/openapi.json", "/page"] {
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
