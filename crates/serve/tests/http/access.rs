//! Who gets what (docs/spec/api.md#access): the two modes, the two scopes, the session cookie, and what a caller with
//! no `ops` token never learns.

use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, RawQuery};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get as page;
use bigbrotr_core::doc::{PresenceWord, RelaysDoc};
use bigbrotr_core::nip19::Input;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{EventId, PubKey};
use bigbrotr_query::stats::{self, OverlapAsk, Paging, Range, RelayAsk};
use bigbrotr_query::{
    Budget, By, CheckFilter, CoverageFilter, Cursor, EventRelayFilter, Filter, LOOK, Newest, Query,
    ReadError, RelayFilter, Scope, SessionFilter, Sort,
};
use bigbrotr_serve::access::Access;
use bigbrotr_serve::http::{
    self, App, Asked, Caller, Document, Limits, Pages, Problem, Routes, Trust, params,
};
use bigbrotr_serve::{tokens, web};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::common::{
    Answer, COOKIE_KEY, HOUR, OPS, READ, access, asked, get, installation, limited, query, send,
    send_from, start, visitor,
};
use crate::record::whole::Whole as _;
use crate::record::{ALL, INS, database, done, rebuild, run};
use crate::world::{self, Chk, NOW, R, Ses};

/// The header of a token.
fn bearer(secret: &str) -> String {
    format!("authorization: Bearer {secret}")
}

/// The type of the problem, and what it needs.
fn problem(answer: &Answer) -> (String, Value) {
    let doc = answer.json();
    let kind = doc["type"].as_str().unwrap();
    let kind = kind.trim_start_matches("/docs/problems#").to_owned();
    (kind, doc["needs"].clone())
}

#[utoipa::path(get, path = "/v1/probe")]
async fn probe(caller: Caller) -> Document<Value> {
    Document(json!({"ops": caller.is_ops()}))
}

#[utoipa::path(method(get, post), path = "/v1/status")]
async fn status(_: Caller) -> Document<Value> {
    Document(json!({"status": 1}))
}

#[utoipa::path(get, path = "/v1/config")]
async fn config(_: Caller) -> Document<Value> {
    Document(json!({"config": 1}))
}

/// The API, and the pages of the product with one more for each class: the database of these tests has no table for a page
/// to read.
fn surfaces() -> (Routes, Pages) {
    let api = Routes::default()
        .public(__path_probe, probe)
        .ops(__path_status, status)
        .ops(__path_config, config);
    let pages = web::pages()
        .public("/probe", page(async |_: Caller| "a list"))
        .ops("/probe/ops", page(async |_: Caller| "the operator"));
    (api, pages)
}

/// The paths of the operator resources and of an operator page.
const OPERATOR: [&str; 3] = ["/v1/status", "/v1/config", "/probe/ops"];

async fn private(db: &TempDb) -> Arc<App> {
    crate::common::private(db, query(db, "bigbrotr").await).await
}

/// Every file that a page loads, as the login page and its style sheet name them.
async fn files(addr: SocketAddr) -> Vec<String> {
    let login = get(addr, "/login").await;
    let quoted = |text: &str, before: &str, end: &[char]| -> Vec<String> {
        text.split(before)
            .skip(1)
            .map(|rest| rest.split(end).next().unwrap().to_owned())
            .filter(|path| path.starts_with("/static/"))
            .collect()
    };
    let mut files = quoted(login.text(), "=\"", &['"']);
    let style = files.iter().find(|f| f.ends_with(".css")).unwrap().clone();
    let folder = style.rsplit_once('/').unwrap().0.to_owned();
    for font in get(addr, &style).await.text().split("url(").skip(1) {
        let name = font.split(')').next().unwrap().trim_matches('"');
        if !name.starts_with("data:") {
            files.push(format!("{folder}/{name}"));
        }
    }
    files
}

// Property: in `private` mode each path, an unknown and a malformed one too, answers `401 token-required` to a request
// without a token, whatever address it comes from and whatever address it says it comes from; only the login, the file
// for crawlers and the files that a page loads need none, and with the token each route answers. Source of truth:
// docs/spec/api.md#access and docs/spec/security.md#public-mode ("the address of a client is no reason"): the listener
// takes both families as `7070:7070` does, so a client is a loopback address, an address mapped into IPv6 as through the
// gateway of Docker, and an address of the host that is no loopback.
#[tokio::test]
async fn private_requires_token() {
    let db = TempDb::unmigrated().await;
    let (api, pages) = surfaces();
    let listener = TcpListener::bind("[::]:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = http::router(private(&db).await, Some(api), pages);
    tokio::spawn(http::serve(listener, router, std::future::pending()));

    // The address that this host has towards another one; `connect` of UDP sends nothing.
    let outside = |to: &str, any: &str| -> Option<IpAddr> {
        let socket = UdpSocket::bind((any, 0)).ok()?;
        socket.connect((to, 9)).ok()?;
        Some(socket.local_addr().ok()?.ip()).filter(|ip| !ip.is_loopback())
    };
    let mut clients: Vec<IpAddr> = vec!["127.0.0.1".parse().unwrap(), "::1".parse().unwrap()];
    clients.push(outside("192.0.2.1", "0.0.0.0").unwrap());
    // A host without a public IPv6 network has none to come from.
    clients.extend(outside("2001:db8::1", "::"));

    let local = SocketAddr::new(clients[0], port);
    let files = files(local).await;
    assert!(files.iter().any(|f| f.ends_with(".woff2")), "{files:?}");
    assert!(files.iter().any(|f| f.ends_with(".svg")), "{files:?}");
    for client in clients {
        let addr = SocketAddr::new(client, port);
        for target in OPERATOR.into_iter().chain([
            "/",
            "/status",
            "/events",
            "/probe",
            "/v1/probe",
            "/openapi.json",
            "/v1",
            "/v1/none",
            "/none",
            "/v1/relays/wss/relay.example.com",
            "/v1/relays/wss/%",
            "/relays/ws/relay.example.com/-/checks",
            "/login/",
            "/%6Cogin",
            "/static/none/style.css",
            "/static/../v1/probe",
        ]) {
            let says = ["x-forwarded-for: 127.0.0.1", "forwarded: for=127.0.0.1"];
            let answer = send(addr, "GET", target, &says, "").await;
            assert_eq!(answer.status, 401, "{client} {target}");
            assert_eq!(answer.header("www-authenticate"), Some("Bearer"));
            assert_eq!(answer.header("cache-control"), Some("no-store"));
            if target.starts_with("/v1") || target == "/openapi.json" {
                assert_eq!(problem(&answer).0, "token-required", "{target}");
            } else {
                assert!(answer.text().contains("/login"), "{target}");
            }
        }
        for method in ["POST", "HEAD", "OPTIONS", "DELETE"] {
            let answer = send(addr, method, "/v1/probe", &[], "").await;
            assert_eq!(answer.status, 401, "{client} {method}");
        }
        let logout = send(addr, "POST", "/logout", &[], "").await;
        assert_eq!(logout.status, 401, "{client}");
        assert_eq!(get(addr, "/login").await.status, 200, "{client}");
        for file in &files {
            assert_eq!(get(addr, file).await.status, 200, "{client} {file}");
        }
        assert_eq!(get(addr, "/robots.txt").await.status, 200, "{client}");
        for target in OPERATOR
            .into_iter()
            .chain(["/probe", "/v1/probe", "/openapi.json"])
        {
            assert_eq!(asked(addr, target, OPS).await.status, 200, "{target}");
        }
        assert_eq!(asked(addr, "/v1/none", OPS).await.status, 404);
    }
}

// Property: in `public` mode a request without a token gets the public routes and, for an operator resource and its
// page, `401 token-required`, on every method and for one that the route does not take. A wrong token is refused also
// where none is needed. Source of truth: the table of modes of docs/spec/api.md#access.
#[tokio::test]
async fn public_hides_operator_resources() {
    let db = TempDb::unmigrated().await;
    let (api, pages) = surfaces();
    let addr = start(crate::common::bare(&db).await, api, pages).await;
    assert_eq!(get(addr, "/v1/probe").await.ok(), json!({"ops": false}));
    assert_eq!(get(addr, "/probe").await.text(), "a list");
    assert_eq!(get(addr, "/status").await.status, 401);
    assert_eq!(get(addr, "/v1/none").await.status, 404);
    for target in OPERATOR {
        for method in ["GET", "HEAD", "POST", "DELETE"] {
            let answer = send(addr, method, target, &[], "").await;
            assert_eq!(answer.status, 401, "{method} {target}");
            if method == "GET" && target.starts_with("/v1") {
                assert_eq!(problem(&answer).0, "token-required", "{target}");
            }
        }
        assert_eq!(asked(addr, target, OPS).await.status, 200, "{target}");
    }
    assert_eq!(asked(addr, "/v1/probe", "bbt_0b6").await.status, 401);
}

// Property: in both modes a `read` token opens the public routes, and gets `403 token-scope` with `needs` for an
// operator resource and its page; the `ops` token gets them. Source of truth: the scopes of docs/spec/api.md#access.
#[tokio::test]
async fn read_token_is_not_ops() {
    let db = TempDb::unmigrated().await;
    for app in [private(&db).await, crate::common::bare(&db).await] {
        let (api, pages) = surfaces();
        let addr = start(app, api, pages).await;
        assert_eq!(asked(addr, "/v1/probe", READ).await.ok()["ops"], false);
        assert_eq!(asked(addr, "/v1/probe", OPS).await.ok()["ops"], true);
        assert_eq!(asked(addr, "/probe", READ).await.status, 200);
        assert_eq!(asked(addr, "/status", READ).await.status, 403);
        for target in OPERATOR {
            let answer = asked(addr, target, READ).await;
            assert_eq!(answer.status, 403, "{target}");
            if target.starts_with("/v1") {
                assert_eq!(problem(&answer), ("token-scope".into(), json!("ops")));
            }
            assert_eq!(asked(addr, target, OPS).await.status, 200, "{target}");
        }
    }
}

/// The `name=value` of the session cookie that `answer` sets.
fn cookie(answer: &Answer) -> String {
    let set = answer.header("set-cookie").unwrap();
    format!("cookie: {}", set.split(';').next().unwrap())
}

// Property: the cookie that `/login` gives for a token, by its link and by its form, is that token on every route, also
// in a new process with the same secret files; it opens nothing once the line of its token is gone or has another
// secret, and nothing under another cookie key. A wrong token gives no cookie, and no answer holds a token. `/logout`
// takes the cookie away. Source of truth: docs/spec/security.md#public-mode, docs/spec/web.md#access.
#[tokio::test]
async fn cookie_survives_restart() {
    let db = TempDb::unmigrated().await;
    let line = |name: &str, secret: &str| format!("{name} {secret} unlimited ops\n");
    let both = line("ops", OPS) + &line("other", "bbt_07");
    let serve = async |file: &str, key: [u8; 32]| {
        let access = Access::new(tokens::parse(file).unwrap(), key);
        let operator = query(&db, "bigbrotr").await;
        let app = Arc::new(App::private(
            access,
            operator,
            installation(&db.postgres_url()).await,
        ));
        let (api, pages) = surfaces();
        (start(Arc::clone(&app), api, pages).await, app)
    };
    let (addr, app) = serve(&both, COOKIE_KEY).await;
    let with = async |addr, cookie: &str| {
        let api = send(addr, "GET", "/v1/status", &[cookie], "").await;
        let page = send(addr, "GET", "/probe/ops", &[cookie], "").await;
        assert_eq!(api.status, page.status);
        api.status
    };

    let link = get(addr, &format!("/login?token={OPS}")).await;
    let form = "content-type: application/x-www-form-urlencoded";
    let filled = send(addr, "POST", "/login", &[form], &format!("token=+{OPS}")).await;
    for answer in [&link, &filled] {
        assert_eq!((answer.status, answer.header("location")), (303, Some("/")));
        assert!(!format!("{answer:?}").contains(OPS));
        assert_eq!(with(addr, &cookie(answer)).await, 200);
    }
    let session = cookie(&link);
    for refused in [
        get(addr, "/login?token=bbt_0b6").await,
        send(addr, "POST", "/login", &[form], "token=bbt_0b6").await,
    ] {
        assert_eq!(refused.status, 401);
        assert_eq!(refused.header("set-cookie"), None);
        assert!(refused.text().contains("<form"), "the form again");
        assert!(!refused.text().contains("bbt_0b6"));
    }

    let (again, _) = serve(&both, COOKIE_KEY).await;
    assert_eq!(with(again, &session).await, 200, "after a restart");
    let (other_key, _) = serve(&both, [8; 32]).await;
    assert_eq!(with(other_key, &session).await, 401, "another cookie key");

    for (file, status) in [
        (line("other", "bbt_07"), 401),
        (line("ops", "bbt_0c") + &line("other", OPS), 401),
        (both, 200),
    ] {
        app.access.replace(tokens::parse(&file).unwrap());
        assert_eq!(with(addr, &session).await, status, "{file}");
    }
    let out = send(addr, "POST", "/logout", &[&session], "").await;
    assert_eq!((out.status, out.header("location")), (303, Some("/")));
    let gone = out.header("set-cookie").unwrap();
    assert!(gone.contains("=; ") && gone.contains("Max-Age=0"), "{gone}");
}

// Property: an error page that a handler writes itself, for a form that says what was wrong with it, reaches the reader
// as it is, with its status and the headers of a page. Source of truth: the page written here, and
// docs/spec/security.md#output.
#[tokio::test]
async fn a_handler_keeps_its_page() {
    async fn own() -> Response {
        web::answer(StatusCode::BAD_REQUEST, web::Html::default())
    }
    let db = TempDb::unmigrated().await;
    let pages = Pages::default().public("/own", page(own));
    let addr = start(crate::common::bare(&db).await, Routes::default(), pages).await;
    let own = get(addr, "/own").await;
    assert_eq!((own.status, own.text()), (400, ""));
    assert!(own.header("content-security-policy").is_some());
}

/// The secret parts of the relay paths of the record. The order of the paths is not the order of the registry numbers.
const KEYS: [&str; 3] = [
    "f1e2d3c4b5a6f7e8d9c0b1a2f3e4d5c6b7a8f9e0d1c2b3a4f5e6d7c8b9a0f1e2",
    "a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0c1d2e3f4a5b6c7d8e9f0a1b2",
    "c1d2e3f4a5b6c7d8e9f0a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0c1d2",
];
/// The secret part of a path that no relay of the registry has.
const UNKNOWN: &str = "e1f2a3b4c5d6e7f8a9b0c1d2e3f4a5b6c7d8e9f0a1b2c3d4e5f6a7b8c9d0e1f2";
const NOTE: u8 = 0x31;
const LIST: u8 = 0x32;
const AUTHOR: [u8; 32] = [0xaa; 32];
/// The first second of 2026-11-28, the insert day of the bodies.
const AT: u64 = 1_795_824_000;

fn paid(key: &str) -> String {
    format!("wss://paid.example.com/{key}")
}

/// A record in which relays with a secret path stand wherever a document names a relay: 2 and 3 are two relays of one
/// host, 4 is another address of 1, and 6 is an open address of 2. All of them have the note, and the two relays are in
/// the list of the author, in the coverage and in the overlap.
async fn paid_relays() -> TempDb {
    let db = database().await;
    let relays = [
        R::active(1, "wss://a.example.com", 1, "up"),
        R::active(2, &paid(KEYS[0]), 2, "up"),
        R::active(3, &paid(KEYS[1]), 2, "up"),
        R::active(4, &format!("wss://a.example.com/{}", KEYS[2]), 1, "up").alias_of(1),
        R::active(5, "wss://z.example.com", 5, "up"),
        R::active(6, "wss://paid.example.com/open", 2, "up").alias_of(2),
    ];
    world::registry(&db, &relays).await;
    let hour = world::HOUR;
    for (relay, host) in [(1, 1), (2, 2), (3, 2), (5, 5)] {
        let id = u64::from(relay);
        let at = NOW - hour * i64::from(relay);
        world::checks(
            &db,
            &[Chk::census("open", relay, host, at, "ok").ms(20 + relay)],
        )
        .await;
        world::sessions(&db, &[Ses::closed(id, relay, "req", at, at + 10_000, id)]).await;
    }
    let author = hex::encode(AUTHOR);
    let id = |n: u8| hex::encode([n; 32]);
    let tags = format!(
        "[['r', '{}'], ['r', '{}', 'read']]",
        paid(KEYS[0]),
        paid(KEYS[1])
    );
    let (keys, note, list) = (&author[..16], id(NOTE), id(LIST));
    let one = paid(KEYS[0]);
    let two = paid(KEYS[1]);
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES \
             (1, unhex('{author}'), {AT}, unhex('{note}'), unhex(repeat('00', 64)), [], 'x', 1, 'full', {INS}), \
             (10002, unhex('{author}'), {AT}, unhex('{list}'), unhex(repeat('00', 64)), {tags}, '', 0, 'full', {INS})"
        ),
        format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT {AT}, unhex('{note}'), arrayJoin([4, 2, 3, 5]) AS r, 'req', 0, \
                    fromUnixTimestamp64Milli(toInt64({AT} * 1000 + intDiv(r, 2))), {INS}, 1"
        ),
        format!(
            "INSERT INTO write_relay_span (pubkey, url, marker, t_from, list, t_to, tags_known) \
             SELECT unhex('{author}'), r.1, r.2, {AT}, unhex('{list}'), 18446744073709551615, 1 \
             FROM (SELECT arrayJoin([('', ''), ('{one}', ''), ('{two}', 'read')]) AS r)"
        ),
        format!(
            "INSERT INTO author_relay VALUES (unhex('{keys}'), 1, {INS}, 0, 1), (unhex('{keys}'), 2, {INS}, 0, 5), \
             (unhex('{keys}'), 3, {INS}, 0, 5)"
        ),
        format!(
            "INSERT INTO current VALUES (10002, unhex('{author}'), '', ({AT}, bitNot(toFixedString(unhex('{list}'), 32))), 1)"
        ),
        "INSERT INTO relay_declared VALUES (2, 9, 9, 1, 1), (3, 5, 5, 1, 1)".to_owned(),
        "INSERT INTO author_kind SELECT pubkey, kind, count(), min(created_at), max(created_at), min(ins) \
         FROM events GROUP BY pubkey, kind"
            .to_owned(),
        format!(
            "INSERT INTO coverage_span SELECT arrayJoin([1, 2, 3, 5]), 'anon', 'req', [({AT}, {AT} + 86400, [])], [], \
             [], {INS}"
        ),
        format!(
            "INSERT INTO relay_day (relay, day, ins, n, readded) SELECT arrayJoin([1, 2, 3, 5]) AS r, {INS}, {INS}, r, 0"
        ),
        format!(
            "INSERT INTO relay_kind_month (relay, month, kind, ins, n) \
             SELECT arrayJoin([1, 2, 3, 5]) AS r, 202611, 1, {INS}, r"
        ),
        // Every two of 1, 2, 3 and 5 share all the events of the smaller one: one content group.
        format!(
            "INSERT INTO overlap (r1, month, r2, n, as_of) \
             SELECT r1, 202611, r2, 20000, {INS} FROM (SELECT arrayJoin([1, 2, 3, 5]) AS r1) AS a, \
             (SELECT arrayJoin([1, 2, 3, 5]) AS r2) AS b"
        ),
    ] {
        run(&db, &sql).await;
    }
    rebuild(&db, &ALL).await;
    for table in [
        "active_authors",
        "author_counts",
        "author_dist",
        "author_kind",
        "author_relay",
        "coverage_month",
        "coverage_span",
        "current",
        "deletion",
        "kind_day",
        "list_span",
        "overlap",
        "relay_day",
        "relay_declared",
        "relay_kind_month",
        "relay_span",
        "replication",
        "replication_month",
        "seen_day",
        "seen_only_here",
        "write_relay_span",
    ] {
        done(&db, table, INS, "ok").await;
    }
    db
}

/// Serves `api` over `db` in `public` mode: `reader` for a token, `reader_public` for a request without one.
async fn public(db: &TempDb, api: Routes) -> SocketAddr {
    let visitor = visitor(db).await;
    // with the memory of serve, so that no class of callers gets the answer of another
    let (operator, anonymous) = (
        query(db, &db.reader().await).await.keeping(LOOK),
        query(db, &visitor).await.keeping(LOOK),
    );
    let installation = installation(&db.postgres_url()).await;
    let app = Arc::new(App::public(access(), operator, anonymous, installation));
    start(app, api, Pages::default()).await
}

/// The rows of this caller, without the limit of time that a stall of the shared server passes.
fn budget(caller: &Caller) -> Budget {
    Budget {
        max_time: Duration::from_secs(3_600),
        ..caller.budget()
    }
}

/// The reads of one relay, those of a list of relays, and those of the record.
const OF_RELAY: [&str; 7] = [
    "relay",
    "checks",
    "sessions",
    "resolve",
    "stats-relay",
    "coverage-relay",
    "overlap-relay",
];
const LISTS: [&str; 8] = [
    "relays",
    "relays-by-events",
    "relays-by-check",
    "event-relays",
    "coverage",
    "overlap",
    "events-with-relays",
    "events",
];
const RECORDS: [&str; 3] = ["note", "list", "author"];

/// The document of one read of the core for this caller, two items to a page at most: `/v1/probe/<what>?url=…&cursor=…`.
#[utoipa::path(get, path = "/v1/probe/{what}")]
async fn read(
    caller: Caller,
    Path(what): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<Document<Value>, Problem> {
    let pairs = params::pairs(raw.as_deref().unwrap_or_default())?;
    let of = |name: &str| {
        pairs
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    };
    let url = world::url(of("url").unwrap_or("wss://a.example.com"));
    let doc = document(caller.query(), budget(&caller), &what, url, of("cursor")).await?;
    Ok(Document(doc))
}

/// The number of relays whose host holds a text.
#[utoipa::path(get, path = "/v1/find/{q}")]
async fn find(caller: Caller, Path(q): Path<String>) -> Result<Document<Value>, Problem> {
    let filter = RelayFilter {
        scope: Some(Scope::Known),
        q: Some(q),
        ..RelayFilter::default()
    };
    let found = caller.query().relays(&filter, 500, None, budget(&caller));
    Ok(Document(json!({"relays": found.await?.items.len()})))
}

async fn document(
    q: &Query,
    b: Budget,
    what: &str,
    url: RelayUrl,
    after: Option<&str>,
) -> Result<Value, ReadError> {
    let relays = |sort| RelayFilter {
        scope: Some(Scope::Known),
        q: Some("example".to_owned()),
        sort,
        ..RelayFilter::default()
    };
    let page = Paging { limit: 2, after };
    let all = EventRelayFilter::Words(vec![
        PresenceWord::Served,
        PresenceWord::Announced,
        PresenceWord::Absent,
        PresenceWord::Unknown,
    ]);
    let note = EventId([NOTE; 32]);
    let (checks, sessions) = (CheckFilter::default(), SessionFilter::default());
    let of_relay = CoverageFilter {
        relay: Some(url.clone()),
        ..CoverageFilter::default()
    };
    let pairs = OverlapAsk {
        relay: Some(url.clone()),
        ..OverlapAsk::default()
    };
    let stats_ask = RelayAsk {
        url: url.clone(),
        range: Range::month(202_611),
        as_of: None,
    };
    let doc = match what {
        "relay" => serde_json::to_value(q.relay(&url, b).await?),
        "checks" => serde_json::to_value(q.checks(&url, &checks, 2, after, b).await?),
        "sessions" => serde_json::to_value(q.sessions(&url, &sessions, 2, after, b).await?),
        "resolve" => {
            let target = q.resolve(url.as_str(), b).await?;
            Ok(json!({"target": format!("{target:?}")}))
        }
        "stats-relay" => serde_json::to_value(stats::relay(q, &stats_ask, b).await?),
        "coverage-relay" => {
            serde_json::to_value(q.coverage(By::Relay, &of_relay, 2, after, b).await?)
        }
        "overlap-relay" => serde_json::to_value(stats::overlap(q, &pairs, page, b).await?),
        "events-relay" => {
            let filter = json!({"relay": url.as_str(), "kinds": [1], "limit": 1}).to_string();
            let filter = Filter::parse(filter.as_bytes(), 0)?;
            serde_json::to_value(q.events(&filter, Newest::OfAnyDate, None, b).await?)
        }
        "relays" => serde_json::to_value(q.relays(&relays(Some(Sort::Relay)), 2, after, b).await?),
        "relays-by-events" => serde_json::to_value(
            q.relays(&relays(Some(Sort::Events30d)), 2, after, b)
                .await?,
        ),
        "relays-by-check" => serde_json::to_value(
            q.relays(&relays(Some(Sort::LastCheckMs)), 2, after, b)
                .await?,
        ),
        "event-relays" => serde_json::to_value(q.relays_of(&note, None, &all, 2, after, b).await?),
        "coverage" => {
            let filter = CoverageFilter::default();
            serde_json::to_value(q.coverage(By::Relay, &filter, 2, after, b).await?)
        }
        "overlap" => {
            serde_json::to_value(stats::overlap(q, &OverlapAsk::default(), page, b).await?)
        }
        "events-with-relays" => {
            let filter = Filter::parse(br#"{"kinds": [1], "limit": 2, "with": ["relays"]}"#, 0)?;
            serde_json::to_value(q.events(&filter, Newest::OfAnyDate, None, b).await?)
        }
        "events" => {
            let filter = Filter::parse(br#"{"limit": 1}"#, 0)?;
            let after = after.map(Cursor::parse).transpose()?;
            serde_json::to_value(
                q.events(&filter, Newest::OfAnyDate, after.as_ref(), b)
                    .await?,
            )
        }
        "note" => serde_json::to_value(q.event(&Input::Hex(note), None, b).await?),
        "list" => {
            let list = Input::Hex(EventId([LIST; 32]));
            serde_json::to_value(q.event(&list, None, b).await?)
        }
        "author" => serde_json::to_value(q.author(&PubKey(AUTHOR), b).await?),
        other => panic!("{other}"),
    };
    Ok(doc.unwrap())
}

/// The bytes of a cursor: base64url with no padding (docs/spec/api.md#pagination).
fn decoded(cursor: &str) -> String {
    let digit = |b: u8| match b {
        b'A'..=b'Z' => b - b'A',
        b'a'..=b'z' => b - b'a' + 26,
        b'0'..=b'9' => b - b'0' + 52,
        b'-' => 62,
        b'_' => 63,
        other => panic!("{other} in {cursor}"),
    };
    let bits: Vec<u8> = cursor
        .bytes()
        .flat_map(|b| (0..6).rev().map(move |i| digit(b) >> i & 1))
        .collect();
    let bytes = bits
        .as_chunks::<8>()
        .0
        .iter()
        .map(|b| b.iter().fold(0, |n, bit| n << 1 | bit));
    String::from_utf8(bytes.collect()).unwrap()
}

/// Every page of a read: the documents, and the cursors between them as the bytes that they hold.
async fn pages_of(addr: SocketAddr, what: &str, url: &str, token: Option<&str>) -> Vec<Value> {
    let mut pages = Vec::new();
    let mut target = format!("/v1/probe/{what}?url={url}");
    loop {
        let header = token.map(bearer);
        let headers: Vec<&str> = header.iter().map(String::as_str).collect();
        let answer = send(addr, "GET", &target, &headers, "").await;
        assert_eq!(answer.status, 200, "{what} {url}: {}", answer.text());
        let doc = answer.json();
        let next = doc.get("next").or_else(|| doc.pointer("/page/next"));
        let next = next.and_then(Value::as_str).map(str::to_owned);
        pages.push(doc);
        let Some(next) = next else { return pages };
        pages.push(json!(decoded(&next)));
        assert!(pages.len() < 40, "{what}: no end");
        target = format!("/v1/probe/{what}?url={url}&cursor={next}");
    }
}

/// `doc` without the values of the moment and the cursors.
fn settled(doc: Value) -> Value {
    match doc {
        // the cursor that this page was asked with
        Value::String(path) if path.starts_with("/v1/") => {
            json!(path.split("cursor=").next().unwrap())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(settled).collect()),
        Value::Object(fields) => {
            let moment = ["as_of_ms", "at_ms", "behind_ms", "cost", "next", "plan"];
            let kept = fields
                .into_iter()
                .filter(|(name, _)| !moment.contains(&name.as_str()));
            Value::Object(kept.map(|(name, v)| (name, settled(v))).collect())
        }
        other => other,
    }
}

/// `doc` of a request without a token as one with a token has it: the kinds that it says it leaves out are `left_out`,
/// and with a token none.
fn without_left_out(mut doc: Value, left_out: &Value) -> Value {
    match &mut doc {
        Value::Object(fields) => {
            if let Some(kinds) = fields.get_mut("restricted_kinds") {
                assert_eq!(kinds, left_out);
                *kinds = json!([]);
            }
            for value in fields.values_mut() {
                *value = without_left_out(value.take(), left_out);
            }
        }
        Value::Array(items) => {
            for item in items {
                *item = without_left_out(item.take(), left_out);
            }
        }
        _ => {}
    }
    doc
}

/// `doc` as a caller gets it who may not see a secret path: `/…` in place of the path, no links to its relay, no path of
/// a document that is about it, and a set of relays in the order of what it shows.
fn hidden(doc: Value) -> Value {
    let names = |v: &Value| KEYS.iter().any(|key| v.to_string().contains(key));
    match doc {
        Value::String(text) => {
            // In the command of a `cite` line the shell takes `…` in quotes only.
            let hide = |text: String, key: &&str| text.replace(*key, "…");
            let text = KEYS.iter().fold(text, hide);
            Value::String(text.replace("'wss://paid.example.com/…'", "wss://paid.example.com/…"))
        }
        Value::Array(items) => {
            let mut items: Vec<Value> = items.into_iter().map(hidden).collect();
            if items.iter().all(Value::is_string) {
                items.sort_by_key(Value::to_string);
            }
            Value::Array(items)
        }
        Value::Object(fields) => {
            let is_list = fields
                .get("format")
                .is_some_and(|f| f != "bigbrotr.relay/1");
            let of = |(name, mut v): (String, Value)| {
                let gone = name == "links" && names(&v);
                if gone && is_list {
                    v["self"] = Value::Null;
                    return (name, v);
                }
                (name, if gone { Value::Null } else { hidden(v) })
            };
            Value::Object(fields.into_iter().map(of).collect())
        }
        other => other,
    }
}

// Property: a request without a token and one with a `read` token never get a part of a secret relay path: no document
// and no cursor holds one, but for the bytes of an event as its author signed it. Each document is the one of the `ops`
// token with `/…` in place of the path and no links to that relay, page by page in the same order. By its full URL, and
// by a part of the path in `q`, such a relay is not found, as one that the registry does not hold. Source of truth:
// docs/spec/api.md#access; the URLs written here; and the document of the `ops` token, changed by `hidden`.
#[tokio::test]
async fn public_hides_secret_paths() {
    let db = paid_relays().await;
    db.make_views().await;
    let api = Routes::default()
        .public(__path_read, read)
        .public(__path_find, find);
    let addr = public(&db, api).await;
    let open = ["wss://a.example.com", "wss://paid.example.com/open"];
    let of_relay = OF_RELAY
        .iter()
        .flat_map(|what| open.map(|url| (*what, url)));
    let others = LISTS.iter().chain(&RECORDS).map(|what| (*what, open[0]));
    let mut named = Vec::new();
    for (what, url) in of_relay.chain(others) {
        let (all, read, anonymous) = tokio::join!(
            pages_of(addr, what, url, Some(OPS)),
            pages_of(addr, what, url, Some(READ)),
            pages_of(addr, what, url, None),
        );
        let holds = |pages: &[Value]| {
            let text = json!(pages).to_string();
            KEYS.iter().any(|key| text.contains(&key[..12]))
        };
        if holds(&all) {
            named.push(what);
        }
        // one filter names the kind 1
        let left_out = match what {
            "events-with-relays" => json!([]),
            _ => json!([4, 78, 1059, 30078]),
        };
        let anonymous = anonymous.into_iter();
        let anonymous: Vec<Value> = anonymous
            .map(|doc| without_left_out(doc, &left_out))
            .collect();
        for (caller, shown) in [("read", read), ("anonymous", anonymous)] {
            if what == "list" || what == "events" {
                // The list of the author is an event: its bytes are what the signature covers, for every caller.
                assert!(holds(&shown), "{what} {caller}");
                let settle = |pages: &[Value]| settled(json!(pages));
                assert_eq!(settle(&shown), settle(&all), "{what} {caller}");
                continue;
            }
            assert!(!holds(&shown), "{what} {url} {caller}: {shown:#?}");
            let shows = |pages: &[Value]| hidden(settled(json!(pages)));
            assert_eq!(shows(&shown), shows(&all), "{what} {url} {caller}");
        }
    }
    // The fixture is worth its name: for the `ops` token the paths are in each of these.
    named.dedup();
    assert_eq!(
        named,
        [
            "relay",
            "stats-relay",
            "coverage-relay",
            "overlap-relay",
            "relays",
            "relays-by-events",
            "relays-by-check",
            "event-relays",
            "coverage",
            "overlap",
            "events-with-relays",
            "events",
            "list",
            "author"
        ]
    );

    for what in OF_RELAY.iter().chain(&["events-relay"]) {
        let ask = async |key: &str, token: Option<&str>| {
            let target = format!("/v1/probe/{what}?url={}", paid(key));
            let header = token.map(bearer);
            let headers: Vec<&str> = header.iter().map(String::as_str).collect();
            let answer = send(addr, "GET", &target, &headers, "").await;
            // The words of the question can stand in its answer.
            let text = answer.text().replace(key, "<the asked path>");
            let mut doc: Value = serde_json::from_str(&text).unwrap();
            if let Some(fields) = doc.as_object_mut() {
                fields.remove("request_id");
            }
            (answer.status, doc)
        };
        assert_eq!(ask(KEYS[0], Some(OPS)).await.0, 200, "{what}");
        for token in [None, Some(READ)] {
            let known = ask(KEYS[0], token).await;
            assert_eq!(known, ask(UNKNOWN, token).await, "{what} {token:?}");
            assert_eq!(
                known.0,
                if *what == "resolve" { 200 } else { 404 },
                "{what}"
            );
        }
    }
    for (q, ops, others) in [
        (&KEYS[0][..12], 0, 0),
        ("paid.example", 3, 3),
        ("example", 6, 6),
    ] {
        for (token, found) in [(Some(OPS), ops), (Some(READ), others), (None, others)] {
            let header = token.map(bearer);
            let headers: Vec<&str> = header.iter().map(String::as_str).collect();
            let answer = send(addr, "GET", &format!("/v1/find/{q}"), &headers, "").await;
            assert_eq!(answer.ok()["relays"], json!(found), "{q} {token:?}");
        }
    }
}

// Property: an event whose deletion was asked, whose author asked to vanish, that is expired or replaced is served to a
// request without a token as to one with a token of each scope, field by field with its marks, by its id and in a list.
// Source of truth: docs/spec/api.md#access ("the marks inform, they never hide"), and the events and requests written
// here.
#[tokio::test]
async fn public_serves_the_record() {
    let db = database().await;
    let [author, gone] = ["bb", "cc"].map(|b| b.repeat(32));
    let event = |n: u8, kind: u16, author: &str, at: u64, tags: &str| {
        format!(
            "({kind}, unhex('{author}'), {at}, unhex(repeat('{n:02x}', 32)), unhex(repeat('00', 64)), {tags}, 'x', 1, \
             'full', {INS})"
        )
    };
    let rows = [
        event(1, 1, &author, AT, "[]"),
        event(2, 1, &author, AT + 1, "[]"),
        event(3, 1, &author, AT + 2, "[['expiration', '1600000000']]"),
        event(4, 1, &gone, AT + 3, "[]"),
        event(5, 0, &author, AT + 4, "[]"),
        event(6, 0, &author, AT + 5, "[]"),
    ];
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES {}",
            rows.join(", ")
        ),
        format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca) \
             VALUES ('e', unhex(repeat('02', 32)), unhex('{author}'), '', {AT}), \
             ('v', unhex('{gone}'), unhex('{gone}'), '', {})",
            AT + 9
        ),
        "INSERT INTO current SELECT kind, pubkey, '', max((created_at, bitNot(id))), 2 FROM events WHERE kind = 0 \
         GROUP BY kind, pubkey"
            .to_owned(),
    ] {
        run(&db, &sql).await;
    }
    rebuild(&db, &ALL).await;
    for table in ["current", "deletion"] {
        done(&db, table, INS, "ok").await;
    }
    let api = Routes::default()
        .public(__path_list, list)
        .public(__path_by_id, by_id);
    let addr = public(&db, api).await;
    let marks = [
        (1, [false, false, false, false]),
        (2, [true, false, false, false]),
        (3, [false, true, false, false]),
        (4, [false, false, true, false]),
        (5, [false, false, false, true]),
        (6, [false, false, false, false]),
    ];
    let of_token = async |target: &str, token: Option<&str>| {
        let header = token.map(bearer);
        let headers: Vec<&str> = header.iter().map(String::as_str).collect();
        settled(send(addr, "GET", target, &headers, "").await.ok())
    };
    let has = |item: &Value| {
        [
            "deletion_requested",
            "expired",
            "vanish_requested",
            "replaced",
        ]
        .map(|mark| item["marks"][mark].as_bool().unwrap())
    };
    let anonymous = of_token("/v1/probe/list", None).await;
    let items = anonymous["items"].as_array().unwrap();
    assert_eq!(items.len(), marks.len());
    for (item, (n, marks)) in items.iter().rev().zip(marks) {
        assert_eq!(item["event"]["id"], format!("{n:02x}").repeat(32));
        assert_eq!(has(item), marks, "{n}: {item}");
        let target = format!("/v1/probe/by-id/{}", format!("{n:02x}").repeat(32));
        let alone = of_token(&target, None).await;
        assert_eq!(has(&alone), marks, "{n}: {alone}");
        for token in [READ, OPS] {
            assert_eq!(of_token(&target, Some(token)).await, alone, "{n} {token}");
        }
    }
    for token in [READ, OPS] {
        let list = of_token("/v1/probe/list", Some(token)).await;
        assert_eq!(list["items"], anonymous["items"], "{token}");
    }
}

#[utoipa::path(get, path = "/v1/probe/list")]
async fn list(caller: Caller) -> Result<Document<Value>, Problem> {
    let filter = Filter::parse(br#"{"kinds": [0, 1]}"#, 0)?;
    let page = caller
        .query()
        .events(&filter, Newest::OfAnyDate, None, budget(&caller));
    Ok(Document(serde_json::to_value(page.await?).unwrap()))
}

#[utoipa::path(get, path = "/v1/probe/by-id/{id}")]
async fn by_id(caller: Caller, Path(id): Path<String>) -> Result<Document<Value>, Problem> {
    let id = Input::Hex(EventId(hex::decode(id).unwrap().try_into().unwrap()));
    let doc = caller.query().event(&id, None, budget(&caller)).await?;
    Ok(Document(serde_json::to_value(doc).unwrap()))
}

/// The network that stands for `edge` in a test, on the loopback addresses, which every process of this computer can
/// come from. The gateway is `127.9.0.1`.
const EDGE: &str = "127.9.0.0/28";

/// A serve in `public` mode with one try a minute at the login for each address, and with the proxies of `edge` and
/// `127.8.0.1`. The second try of a key is refused, so two requests show whether they have one key.
async fn one_try(db: &TempDb) -> SocketAddr {
    let limits = Limits { logins: 1, ..HOUR };
    let trust = Trust {
        edge: Some(EDGE.parse().unwrap()),
        proxies: vec!["127.8.0.1".parse().unwrap()],
    };
    let app = limited(db, limits, trust).await;
    start(app, Routes::default(), web::pages()).await
}

/// Whether the login from `peer` with the header `x-forwarded-for: <said>` still has a try.
async fn has_a_try(addr: SocketAddr, peer: &str, said: &str) -> bool {
    let said = format!("x-forwarded-for: {said}");
    let said: &[&str] = if said.ends_with(' ') { &[] } else { &[&said] };
    let target = format!("/login?token={OPS}");
    let answer = send_from(peer.parse().unwrap(), addr, "GET", &target, said, "").await;
    assert!([303, 429].contains(&answer.status), "{answer:?}");
    answer.status == 303
}

// Property: a request from the gateway address of `edge` keeps that address as its key, whatever its header says.
// Source of truth: docs/spec/security.md#public-mode ("Tests").
#[tokio::test]
async fn xff_ignored_from_edge_gateway() {
    let db = TempDb::unmigrated().await;
    let addr = one_try(&db).await;
    assert!(has_a_try(addr, "127.9.0.1", "198.51.100.1").await);
    assert!(!has_a_try(addr, "127.9.0.1", "198.51.100.2").await);
    assert!(!has_a_try(addr, "127.9.0.1", "").await);
    // the key is the gateway and not the address of its header
    assert!(has_a_try(addr, "127.9.0.2", "198.51.100.1").await);
}

// Property: a request from the gateway address of `edge` gets what a stranger gets and nothing more: the same routes,
// and a key of its own. Source of truth: docs/spec/security.md#public-mode ("no more than a remote one").
#[tokio::test]
async fn gateway_address_is_not_trusted() {
    let db = TempDb::unmigrated().await;
    let (api, pages) = surfaces();
    let about = installation(&db.postgres_url()).await;
    let app = App::private(access(), query(&db, "bigbrotr").await, about).trusting(Trust {
        edge: Some(EDGE.parse().unwrap()),
        proxies: Vec::new(),
    });
    let addr = start(Arc::new(app), api, pages).await;
    let says = ["x-forwarded-for: 127.0.0.1", "x-forwarded-proto: https"];
    for peer in ["127.9.0.1", "127.9.0.2", "127.0.0.7"] {
        let peer = peer.parse().unwrap();
        for target in ["/v1/probe", "/v1/status", "/events", "/none"] {
            let answer = send_from(peer, addr, "GET", target, &says, "").await;
            assert_eq!(answer.status, 401, "{peer} {target}");
        }
        let link = format!("/login?token={OPS}");
        let session = send_from(peer, addr, "GET", &link, &says, "").await;
        let cookie = session.header("set-cookie").unwrap();
        let is_proxy = peer.to_string() == "127.9.0.2";
        assert_eq!(cookie.contains("; Secure"), is_proxy, "{peer}: {cookie}");
    }
}

// Property: a peer outside `edge` and `trusted_proxies` keeps its own address as its key, whatever its header says.
// Source of truth: docs/spec/security.md#public-mode ("Tests").
#[tokio::test]
async fn xff_ignored_from_untrusted_peer() {
    let db = TempDb::unmigrated().await;
    let addr = one_try(&db).await;
    for peer in ["127.0.0.7", "127.9.0.16"] {
        assert!(has_a_try(addr, peer, "198.51.100.1").await, "{peer}");
        assert!(!has_a_try(addr, peer, "198.51.100.2").await, "{peer}");
    }
    assert!(has_a_try(addr, "127.0.0.8", "198.51.100.1").await);
}

// Property: behind a trusted proxy the key is the rightmost address that is no trusted peer; what a client wrote left
// of it changes nothing, and two addresses of one IPv6 /64 are one key. Source of truth:
// docs/spec/security.md#public-mode ("Tests").
#[tokio::test]
async fn xff_used_from_trusted_proxy() {
    let db = TempDb::unmigrated().await;
    let addr = one_try(&db).await;
    let (edge, file) = ("127.9.0.2", "127.8.0.1");
    assert!(has_a_try(addr, edge, "198.51.100.1").await);
    assert!(has_a_try(addr, edge, "198.51.100.2").await);
    assert!(!has_a_try(addr, edge, "203.0.113.5, 198.51.100.1").await);
    assert!(!has_a_try(addr, file, "203.0.113.6, 198.51.100.1").await);
    assert!(!has_a_try(addr, file, "198.51.100.1, 127.9.0.3").await);
    assert!(has_a_try(addr, file, "2001:db8:1:2::3").await);
    assert!(!has_a_try(addr, file, "2001:db8:1:2:ffff::4").await);
    assert!(has_a_try(addr, file, "2001:db8:1:3::3").await);
}

/// One relay, and `rows` look-ups of the country of one address that has one. The relay list aggregates every look-up,
/// of any age, in one statement whose filter drops none of these, so each page reads them all again.
pub(crate) async fn checked(db: &TempDb, rows: u64) {
    world::registry(db, &[R::active(1, "wss://a.example.com", 1, "up")]).await;
    // with no place in `ip_info` the engine reads no look-up
    run(
        db,
        "INSERT INTO ip_info (ip, edition, country, cdn) VALUES (toIPv6('198.51.100.1'), '2026-11', 'US', '')",
    )
    .await;
    run(
        db,
        &format!(
            "INSERT INTO checks (type, host, relay, at, method, status, ip, ip_edition) \
             SELECT 'geo', 1, 0, now64(3) - toIntervalSecond(number % 3600), 1, 'ok', toIPv6('198.51.100.1'), '2026-11' \
             FROM numbers({rows})"
        ),
    )
    .await;
}

/// A page of the relay list, with no limit of rows of the core.
#[utoipa::path(get, path = "/v1/probe/relays")]
pub(crate) async fn relays(caller: Caller) -> Result<Document<RelaysDoc>, Problem> {
    let budget = Budget {
        max_rows_to_read: u64::MAX,
        ..budget(&caller)
    };
    let (query, all) = (caller.query(), RelayFilter::default());
    Ok(Document(query.relays(&all, 10, None, budget).await?))
}

/// The number after `name=` in a RateLimit header.
fn number(header: Option<&str>, name: &str) -> u64 {
    let header = header.unwrap();
    let mut parts = header.split(';').filter_map(|p| p.split_once('='));
    let (_, n) = parts.find(|(n, _)| *n == name).unwrap();
    n.parse().unwrap()
}

// Property: the engine holds the budget of an anonymous reader, also when the core lets a read through: a page over
// more than 20 M rows, with no limit of the core, is `422 query-too-broad` for a request without a token, and an answer
// for a token. Source of truth: docs/spec/api.md#budget (20 M rows, "the limit holds even when the estimate is wrong"),
// and `system.query_log`: ClickHouse itself refused the statement with TOO_MANY_ROWS.
#[tokio::test]
async fn public_budget_enforced_by_engine() {
    let db = database().await;
    checked(&db, 20_100_000).await;
    let addr = public(&db, Routes::default().public(__path_relays, relays)).await;
    let answer = get(addr, "/v1/probe/relays").await;
    assert_eq!(answer.status, 422, "{}", answer.text());
    assert_eq!(problem(&answer).0, "query-too-broad");
    let sql = "SELECT count() FROM system.query_log WHERE current_database = ? AND endsWith(user, '_reader_public') \
               AND exception_code = 158 HAVING count() > 0";
    let refused: Vec<u64> = db.query_log(sql, 1).await;
    assert!(refused.first().is_some_and(|n| *n > 0), "{refused:?}");
    let page = asked(addr, "/v1/probe/relays", OPS).await.ok();
    assert_eq!(page["items"][0]["relay"], "wss://a.example.com", "{page}");
}

// Property: the quota of a token counts the rows that ClickHouse read for its answers: after each answer the headers
// give the quota less those rows, and the first request after the quota is used gets `429` with the wait; another token
// is not touched. And each statement ends with its client. Source of truth: `system.query_log` (`read_rows` of the finished statements of this database), the
// quota of the tokens file written here, and the header form of docs/spec/api.md#access.
#[tokio::test]
async fn quota_counts_rows() {
    let db = database().await;
    checked(&db, 400_000).await;
    let reader = db.reader().await;
    let file = format!("ops {OPS} unlimited ops\nagent {READ} 1M read\n");
    let access = Access::new(tokens::parse(&file).unwrap(), COOKIE_KEY);
    let about = installation(&db.postgres_url()).await;
    let app = App::private(access, query(&db, &reader).await, about).limited(HOUR);
    let app = Arc::new(app);
    let api = Routes::default().public(__path_relays, relays);
    let addr = start(app, api, Pages::default()).await;
    let start_us: String = db
        .clickhouse()
        .query("SELECT toString(now64(6))")
        .fetch_one()
        .await
        .unwrap();
    let mut answers = 0;
    let refused = loop {
        let answer = asked(addr, "/v1/probe/relays", READ).await;
        assert_eq!(
            answer.header("ratelimit-policy"),
            Some("\"rows\";q=1000000;w=3600")
        );
        let left = number(answer.header("ratelimit"), "r");
        if answer.status == 429 {
            assert_eq!(left, 0);
            break answer;
        }
        answers += 1;
        answer.ok();
        assert!(answers < 10, "no end of the quota");
        // The log gets a statement some time after its answer, so it is read until it has the rows that serve counted.
        let counted = 1_000_000 - left;
        let sql = format!(
            "SELECT sum(read_rows), min(Settings['cancel_http_readonly_queries_on_client_close']) \
             FROM system.query_log WHERE current_database = ? AND user = '{reader}' AND type = 'QueryFinish' \
             AND query_start_time_microseconds >= '{start_us}' HAVING sum(read_rows) >= {counted}"
        );
        let read: Vec<(u64, String)> = db.query_log(&sql, 1).await;
        let (read, ends_with_client) = &read[0];
        assert_eq!(counted, (*read).min(1_000_000), "after {answers} answers");
        assert_eq!(
            ends_with_client, "1",
            "a statement that runs on without its client"
        );
    };
    assert_eq!(answers, 3, "3 x 400,000 rows and a few pass 1 M");
    assert_eq!(problem(&refused).0, "rate-limited");
    let wait: u64 = refused.header("retry-after").unwrap().parse().unwrap();
    assert_eq!(wait, number(refused.header("ratelimit"), "t"));
    assert!((1..=3_600).contains(&wait), "{wait}");
    let other = asked(addr, "/v1/probe/relays", OPS).await;
    assert_eq!((other.status, other.header("ratelimit")), (200, None));
}

/// Requests that hold their slot until the test lets them go.
static HELD: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(0);

// Property: the two classes wait apart. With the anonymous slot taken and its queue full, the request of one more address
// gets `503 busy` with `Retry-After`, and the operator is not shut out: a request with the token answers, a browser logs
// in, and the page that it opens then answers; the one that waited answers once the slot is free, and a client that goes
// away gives its place back. A client that sends its body slowly holds no slot. Source of truth: docs/spec/api.md#budget
// ("separate queues in `serve`").
#[tokio::test]
async fn queues_apart() {
    #[utoipa::path(method(get, post), path = "/v1/probe/hold")]
    async fn hold(caller: Caller) -> Document<Value> {
        if !caller.is_ops() {
            HELD.acquire().await.unwrap().forget();
        }
        Document(json!({"ops": caller.is_ops()}))
    }
    let db = TempDb::unmigrated().await;
    let limits = Limits {
        anonymous_slots: 1,
        waiting: 1,
        ..HOUR
    };
    let app = limited(&db, limits, Trust::default()).await;
    let addr = start(
        app,
        Routes::default().public(__path_hold, hold),
        web::pages().ops("/probe/ops", page(async |_: Caller| "the operator")),
    )
    .await;

    // The head of a request whose body does not come.
    let mut slow = TcpStream::connect(addr).await.unwrap();
    let head = "POST /v1/probe/hold HTTP/1.1\r\nhost: serve\r\ncontent-length: 5\r\n\r\n";
    slow.write_all(head.as_bytes()).await.unwrap();

    // each from an address of its own: of one address a single request stands in the queue
    let mut hosts = 1..;
    let mut anonymous = || {
        let from = std::net::Ipv4Addr::from(0x7f00_0100 + hosts.next().unwrap()).into();
        tokio::spawn(send_from(from, addr, "GET", "/v1/probe/hold", &[], ""))
    };
    // Both places are taken once a third request is refused; which one it is does not matter.
    let mut asked_for: Vec<_> = (0..3).map(|_| anonymous()).collect();
    let refused = loop {
        let done = asked_for
            .iter()
            .position(tokio::task::JoinHandle::is_finished);
        if let Some(at) = done {
            break asked_for.swap_remove(at).await.unwrap();
        }
        tokio::task::yield_now().await;
    };
    assert_eq!(refused.status, 503, "{}", refused.text());
    assert_eq!(problem(&refused).0, "busy");
    assert_eq!(refused.header("retry-after"), Some("5"));
    assert_eq!(asked(addr, "/v1/probe/hold", OPS).await.ok()["ops"], true);
    let login = get(addr, &format!("/login?token={OPS}")).await;
    let opened = send(addr, "GET", "/probe/ops", &[&cookie(&login)], "").await;
    assert_eq!((opened.status, opened.text()), (200, "the operator"));

    // One client goes away: its place is free, so the next request waits and is not refused.
    asked_for.pop().unwrap().abort();
    let next = loop {
        let next = anonymous();
        for _ in 0..200 {
            tokio::task::yield_now().await;
        }
        if !next.is_finished() {
            break next;
        }
    };
    HELD.add_permits(2);
    for held in [asked_for.pop().unwrap(), next] {
        assert_eq!(held.await.unwrap().ok()["ops"], false);
    }
}

// Property: all addresses together have one cap: requests from 64 networks of one IPv6 /48 get `429` with the quota
// `global` once their rows together pass it, each of them still under its own quota, and a token is not touched. Source
// of truth: docs/spec/api.md#budget (2 G rows for all, 200 M for one; here the 1,000th part of each).
#[tokio::test]
async fn global_cap() {
    let db = database().await;
    checked(&db, 50_000).await;
    let reader = db.reader().await;
    let limits = Limits {
        address_rows: 200_000,
        anonymous_rows: 2_000_000,
        ..HOUR
    };
    let trust = Trust {
        edge: Some(EDGE.parse().unwrap()),
        proxies: Vec::new(),
    };
    let (operator, anonymous) = (query(&db, &reader).await, query(&db, &reader).await);
    let about = installation(&db.postgres_url()).await;
    let app = App::public(access(), operator, anonymous, about);
    let app = Arc::new(app.limited(limits).trusting(trust));
    let addr = start(
        app,
        Routes::default().public(__path_relays, relays),
        Pages::default(),
    )
    .await;
    let from = async |network: u16| {
        let said = format!("x-forwarded-for: 2001:db8:7:{network:x}::1");
        send_from(
            "127.9.0.2".parse().unwrap(),
            addr,
            "GET",
            "/v1/probe/relays",
            &[&said],
            "",
        )
        .await
    };
    let mut answered = 0;
    for network in 0..64 {
        let answer = from(network).await;
        if answer.status == 200 {
            assert_eq!(answer.header("ratelimit"), None, "a cache can hand it on");
            answered += 1;
            continue;
        }
        assert_eq!(answer.status, 429);
        assert_eq!(answer.json()["quota"], "global", "{}", answer.text());
    }
    // 2 M rows of at least 50,000 each: 40 answers at most, and fewer by the few rows of the other reads.
    assert!((30..=40).contains(&answered), "{answered}");
    assert_eq!(asked(addr, "/v1/probe/relays", OPS).await.status, 200);
}

/// A client that asks for `target` and reads nothing.
async fn silent(addr: SocketAddr, target: &str) -> TcpStream {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let head = format!("GET {target} HTTP/1.1\r\nhost: serve\r\n\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    stream
}

/// The reads of `begun` that began.
static BEGUN: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(0);

// Property: a client that goes away in the middle of each of its reads, before any of them has an answer, uses its quota
// all the same. Source of truth: docs/spec/api.md#access (a statement with no answer counts by its time), here with a
// quota of one row.
#[tokio::test]
async fn unanswered_reads_count() {
    #[utoipa::path(get, path = "/v1/probe/begun")]
    async fn begun(caller: Caller) -> Result<Document<RelaysDoc>, Problem> {
        BEGUN.add_permits(1);
        relays(caller).await
    }
    let db = database().await;
    checked(&db, 1_000_000).await;
    let limits = Limits {
        address_rows: 1,
        // serve sees some time later that a client is gone.
        address_open: 64,
        ..HOUR
    };
    let reader = db.reader().await;
    let (operator, anonymous) = (query(&db, &reader).await, query(&db, &reader).await);
    let about = installation(&db.postgres_url()).await;
    let app = App::public(access(), operator, anonymous, about).limited(limits);
    let api = Routes::default()
        .public(__path_probe, probe)
        .public(__path_begun, begun);
    let addr = start(Arc::new(app), api, Pages::default()).await;
    let mut left = 0;
    let refused = loop {
        let answer = get(addr, "/v1/probe").await;
        if answer.status != 200 {
            break answer;
        }
        assert!(
            left < 50,
            "50 reads that nobody waited for, and none counted"
        );
        let client = silent(addr, "/v1/probe/begun").await;
        BEGUN.acquire().await.unwrap().forget();
        drop(client);
        left += 1;
    };
    assert_eq!(refused.status, 429, "{}", refused.text());
    assert_eq!(refused.json()["quota"], "address");
    assert!(refused.text().contains("its rows"), "{}", refused.text());
}

// Property: a request is one of those at once of its address until its client has the whole answer: with one request
// allowed, a client that does not read its answer holds the place, and gives it back when it goes. Source of truth:
// docs/spec/api.md#access (at most 4 requests at once).
#[tokio::test]
async fn an_unread_answer_is_open() {
    #[utoipa::path(get, path = "/v1/probe/large")]
    async fn large(_: Caller) -> Document<Value> {
        // The size of a full page of events, which the buffers of the two sockets could hold.
        Document(json!({"x": "x".repeat(1 << 20)}))
    }
    let db = TempDb::unmigrated().await;
    let limits = Limits {
        address_open: 1,
        ..HOUR
    };
    let app = limited(&db, limits, Trust::default()).await;
    let api = Routes::default()
        .public(__path_probe, probe)
        .public(__path_large, large);
    let addr = start(app, api, Pages::default()).await;
    let mut client = silent(addr, "/v1/probe/large").await;
    // The answer has begun, so its reads have ended.
    client.read_exact(&mut [0; 12]).await.unwrap();
    let refused = get(addr, "/v1/probe").await;
    assert_eq!(refused.status, 429, "{}", refused.text());
    assert!(refused.text().contains("at once"), "{}", refused.text());
    // the rows that are left would say how many the last read took, with those of the events that are hidden
    assert_eq!(refused.header("ratelimit"), None);
    drop(client);
    while get(addr, "/v1/probe").await.status != 200 {}
}

// Property: the two large answers that read no table are among the requests at once of an address too: with all of them
// open, `/openapi.json` and `/docs` are refused, also to a client that reads its answer, and a token gets them. Without
// it one address stops serve with some hundred requests whose answers it does not read. Source of truth:
// docs/spec/api.md#access (at most 4 requests at once), here with none, and the 64 KiB of an unread answer there.
#[tokio::test]
async fn the_reference_is_one_of_the_requests_at_once() {
    let db = TempDb::unmigrated().await;
    let limits = Limits {
        address_open: 0,
        ..HOUR
    };
    let app = limited(&db, limits, Trust::default()).await;
    let pages = web::with_api(web::pages());
    let paths: Vec<String> = pages.marks().iter().map(|(path, _)| path.clone()).collect();
    let addr = start(app, http::api(), pages).await;
    // Every other page of an anonymous reader is refused too, or it is small.
    for target in paths.iter().filter(|path| !path.contains('{')) {
        let page = get(addr, target).await;
        let is_small = page.body.len() <= 64 * 1024;
        assert!(
            page.status == 429 || is_small,
            "{target}: {}",
            page.body.len()
        );
    }
    for target in ["/openapi.json", "/docs"] {
        let refused = get(addr, target).await;
        assert_eq!(refused.status, 429, "{target}: {}", refused.text());
        assert!(refused.text().contains("at once"), "{}", refused.text());
        assert_eq!(asked(addr, target, OPS).await.status, 200, "{target}");
    }
}

/// A listed origin and one that is not.
const FRIEND: &str = "https://app.example.org";
const STRANGER: &str = "https://evil.example.net";
const EXPOSED: &str =
    "etag, link, retry-after, ratelimit, ratelimit-policy, x-request-id, x-bigbrotr-as-of-ms";

/// The word of an answer on other origins: allowed origin, credentials, exposed headers.
type Cross<'a> = [Option<&'a str>; 3];
const CLOSED: Cross<'static> = [None; 3];
const OPEN: Cross<'static> = [Some("*"), None, Some(EXPOSED)];
const NAMED: Cross<'static> = [Some(FRIEND), Some("true"), Some(EXPOSED)];

fn cross(answer: &Answer) -> Cross<'_> {
    [
        "access-control-allow-origin",
        "access-control-allow-credentials",
        "access-control-expose-headers",
    ]
    .map(|name| answer.header(name))
}

/// The two modes with `FRIEND` in `allowed_origins`: `private`, then `public`.
async fn both_modes(db: &TempDb) -> [SocketAddr; 2] {
    #[utoipa::path(get, path = "/v1/events")]
    async fn events(caller: Caller, asked: Asked) -> Result<Document<Value>, Problem> {
        let _ = (caller, asked);
        Ok(Document(json!({})))
    }
    #[utoipa::path(post, path = "/v1/events/query")]
    async fn by_body(caller: Caller, asked: Asked) -> Result<Document<Value>, Problem> {
        let _ = (caller, asked);
        Ok(Document(json!({})))
    }
    let mut addrs = Vec::new();
    for is_public in [false, true] {
        let (api, pages) = surfaces();
        let api = api
            .public(__path_events, events)
            .public(__path_by_body, by_body);
        let operator = query(db, "bigbrotr").await;
        let about = installation(&db.postgres_url()).await;
        let app = if is_public {
            App::public(access(), operator, query(db, "bigbrotr").await, about)
        } else {
            App::private(access(), operator, about)
        };
        let app = app.allowing(vec![FRIEND.parse().unwrap()]);
        addrs.push(start(Arc::new(app), api, pages).await);
    }
    addrs.try_into().unwrap()
}

// Property: in `public` mode any page reads the answer of an anonymous reader, with no credential; an answer to a
// request that names a token, one of an operator resource, a page of the web interface and everything in `private` mode
// is for a listed origin only. Source of truth: docs/spec/api.md#access ("Other origins").
#[tokio::test]
async fn public_cors_is_anonymous_only() {
    let db = TempDb::unmigrated().await;
    let [private, public] = both_modes(&db).await;
    let login = get(public, &format!("/login?token={OPS}")).await;
    let cookie = login.header("set-cookie").unwrap();
    let session = format!("cookie: {}", cookie.split(';').next().unwrap());
    let ended = "cookie: a=b; bigbrotr_session=ops.1.00".to_owned();
    let (none, wrong) = (String::from("accept: */*"), bearer("bbt_0"));
    let query = r#"{"kinds":[1]}"#;
    for (origin, listed) in [
        (FRIEND, NAMED),
        (STRANGER, CLOSED),
        ("null", CLOSED),
        ("https://app.example.org.evil.example.net", CLOSED),
        ("http://app.example.org", CLOSED),
    ] {
        let from = format!("origin: {origin}");
        for (method, target, who, status, open) in [
            ("GET", "/v1/events?kinds=1", &none, 200, true),
            ("HEAD", "/v1/events?kinds=1", &none, 200, true),
            ("POST", "/v1/events/query", &none, 200, true),
            ("GET", "/openapi.json", &none, 200, true),
            ("GET", "/v1/events?kinds=1", &bearer(OPS), 200, false),
            ("GET", "/v1/events?kinds=1", &bearer(READ), 200, false),
            ("GET", "/v1/events?kinds=1", &session, 200, false),
            ("GET", "/v1/events?kinds=1", &ended, 200, false),
            ("GET", "/v1/events?kinds=1", &wrong, 401, false),
            ("POST", "/v1/events/query", &session, 200, false),
            ("GET", "/v1/status", &none, 401, false),
            ("GET", "/v1/status", &bearer(READ), 403, false),
            ("GET", "/v1/status", &bearer(OPS), 200, false),
        ] {
            let body = if method == "POST" { query } else { "" };
            let answer = send(public, method, target, &[&from, who], body).await;
            let what = format!("{method} {target} {who} from {origin}");
            assert_eq!(answer.status, status, "{what}: {}", answer.text());
            assert_eq!(cross(&answer), if open { OPEN } else { listed }, "{what}");

            let answer = send(private, method, target, &[&from, who], body).await;
            assert_eq!(cross(&answer), listed, "private, {what}");
        }
        for page in ["/events", "/status", "/login", "/none"] {
            for (addr, who) in [(public, &none), (public, &session), (private, &session)] {
                let answer = send(addr, "GET", page, &[&from, who], "").await;
                assert_eq!(cross(&answer), CLOSED, "{page} {who} from {origin}");
            }
        }
    }
    // A shared cache keeps one answer for every anonymous reader, so it does not hang on the header, nor on one that a
    // preflight alone has.
    assert_eq!(cross(&get(public, "/v1/events?kinds=1").await), OPEN);
    let odd = "access-control-request-headers: authorization";
    let answer = send(public, "GET", "/v1/events?kinds=1", &[odd], "").await;
    assert_eq!(cross(&answer), OPEN);
}

// Property: a preflight in `public` mode allows the request of an anonymous reader and never a token; a listed origin
// may send one, in both modes; every other preflight gets `204` with no allow header, and says nothing of which paths
// exist in `private` mode. No handler runs. Source of truth: docs/spec/api.md#access ("Other origins").
#[tokio::test]
async fn preflight_never_allows_authorization() {
    let db = TempDb::unmigrated().await;
    let [private, public] = both_modes(&db).await;
    let allowed = |answer: &Answer| {
        assert_eq!((answer.status, answer.body.len()), (204, 0));
        [
            "access-control-allow-origin",
            "access-control-allow-credentials",
            "access-control-allow-methods",
            "access-control-allow-headers",
            "access-control-max-age",
        ]
        .map(|name| answer.header(name).map(str::to_owned))
    };
    let words = |origin, credentials: Option<&str>, names| {
        let methods = Some("GET, HEAD, POST");
        [origin, credentials, methods, names, Some("600")].map(|v| v.map(str::to_owned))
    };
    let open = words(Some("*"), None, Some("content-type"));
    let named = words(
        Some(FRIEND),
        Some("true"),
        Some("authorization, content-type"),
    );
    let closed: [Option<String>; 5] = Default::default();
    let method = "access-control-request-method: POST";
    for (names, wants_token) in [
        ("content-type", false),
        ("authorization", true),
        ("content-type, Authorization", true),
        ("content-type,authorization", true),
    ] {
        let names = format!("access-control-request-headers: {names}");
        for (target, is_ops) in [
            ("/v1/events", false),
            ("/v1/events/query", false),
            ("/v1/status", true),
            ("/v1/none", false),
        ] {
            let ask = async |addr, origin: &str| {
                let origin = format!("origin: {origin}");
                let headers = [origin.as_str(), method, &names];
                allowed(&send(addr, "OPTIONS", target, &headers, "").await)
            };
            let stranger = if is_ops || wants_token {
                &closed
            } else {
                &open
            };
            assert_eq!(&ask(public, STRANGER).await, stranger, "{target} {names}");
            assert_eq!(ask(public, FRIEND).await, named, "{target} {names}");
            assert_eq!(ask(private, STRANGER).await, closed, "{target} {names}");
            assert_eq!(ask(private, FRIEND).await, named, "{target} {names}");
        }
    }
    // An `OPTIONS` that is no preflight is a request like another.
    let from = format!("origin: {STRANGER}");
    let plain = send(private, "OPTIONS", "/v1/events", &[&from], "").await;
    assert_eq!((plain.status, cross(&plain)), (401, CLOSED));
    let plain = send(public, "OPTIONS", "/v1/events", &[&from], "").await;
    assert_eq!((plain.status, cross(&plain)), (405, OPEN));
}

// Property: a problem crosses origins as the answer in its place does, so a page of another origin reads what is wrong
// and how long to wait. Source of truth: docs/spec/api.md#access ("on a `200` and on a problem alike").
#[tokio::test]
async fn problem_crosses_origins() {
    let db = TempDb::unmigrated().await;
    let from = format!("origin: {STRANGER}");
    let [_, public] = both_modes(&db).await;
    let long = format!("/v1/events?{}", "a".repeat(20_000));
    for (target, status) in [
        ("/v1/events?kinds=x", 400),
        ("/v1/none", 404),
        (long.as_str(), 414),
    ] {
        let answer = send(public, "GET", target, &[&from], "").await;
        assert_eq!((answer.status, cross(&answer)), (status, OPEN), "{status}");
        assert_eq!(answer.json()["status"], status);
    }
    let limits = Limits {
        address_open: 0,
        ..HOUR
    };
    let app = limited(&db, limits, Trust::default()).await;
    let api = Routes::default().public(__path_relays, relays);
    let addr = start(app, api, Pages::default()).await;
    let answer = send(addr, "GET", "/v1/probe/relays", &[&from], "").await;
    assert_eq!((answer.status, cross(&answer)), (429, OPEN));
    assert!(answer.header("retry-after").is_some());
}
