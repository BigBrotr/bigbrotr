//! What a refusal says (docs/spec/api.md#errors).

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::Arc;

use bigbrotr_query::Budget;
use bigbrotr_serve::access::Access;
use bigbrotr_serve::http::{self, App, Limits, Pages, Routes, Trust};
use bigbrotr_serve::tokens;
use bigbrotr_store::Store;
use bigbrotr_store::locator::Locator;
use bigbrotr_store::testkit::{self, TempDb};
use serde_json::{Value, json};
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};

use crate::access::{__path_relays, checked, relays};
use crate::common::{
    ANSWER, Answer, COOKIE_KEY, HOUR, OPS, READ, access, get, installation, query, query_over,
    send, start, visitor,
};
use crate::openapi::{document, misfits};
use crate::public::index_says;
use crate::record::{database, run};
use crate::recorded::AUTHOR;
use crate::story::story;

/// A serve over `db` whose token `ops` has 1 M rows a minute.
async fn serve(db: &TempDb, limits: Limits) -> SocketAddr {
    let tokens = tokens::parse(&format!("ops {OPS} 1M ops\n")).unwrap();
    let access = Access::new(tokens, COOKIE_KEY);
    let reader = db.reader().await;
    let (operator, anonymous) = (query(db, &reader).await, query(db, &reader).await);
    let about = installation(&db.postgres_url()).await;
    let app = App::public(access, operator, anonymous, about).limited(limits);
    let app = Arc::new(app.trusting(Trust::default()));
    let pages = bigbrotr_serve::web::pages();
    start(app, Routes::default().public(__path_relays, relays), pages).await
}

// Property: a `429` names the quota that is used, with the wait in its body and in `Retry-After`, the state of that
// quota in the RateLimit headers, and nobody keeps it: the quota of a token over its rows; that of a site over its
// rows, with its requests at once open and with its tries at the login used; that of all addresses together. Source of
// truth: the row `rate-limited` of docs/spec/api.md#errors, and docs/spec/api.md#conventions ("Headers").
#[tokio::test]
async fn quota_is_named() {
    let db = database().await;
    checked(&db, 1_100_000).await;
    let check = |answer: &Answer, quota: &str, policy: &str, what: &str| {
        let doc = answer.json();
        assert_eq!(
            (answer.status, &doc["quota"]),
            (429, &json!(quota)),
            "{what}: {doc}"
        );
        assert_eq!(doc["type"], "/guide#rate-limited");
        let wait = doc["retry_after_s"].as_u64().unwrap();
        assert!((1..=3_600).contains(&wait), "{what}: {wait}");
        assert_eq!(
            answer.header("retry-after"),
            Some(wait.to_string().as_str())
        );
        assert_eq!(answer.header("cache-control"), Some("no-store"), "{what}");
        assert_eq!(answer.header("ratelimit-policy"), Some(policy), "{what}");
        assert!(doc["detail"].as_str().unwrap().contains(what), "{doc}");
    };
    let rows = |q: u64| format!("\"rows\";q={q};w=3600");
    let few = Limits {
        site_rows: 1,
        ..HOUR
    };
    let addr = serve(&db, few).await;
    get(addr, "/v1/probe/relays").await.ok();
    check(
        &get(addr, "/v1/probe/relays").await,
        "site",
        &rows(1),
        "its rows",
    );

    let addr = serve(
        &db,
        Limits {
            site_open: 0,
            ..HOUR
        },
    )
    .await;
    let open = get(addr, "/v1/probe/relays").await;
    check(&open, "site", &rows(200_000_000), "at once");

    let addr = serve(&db, few).await;
    get(addr, "/v1/probe/relays").await.ok();
    // The page of the login is no document, and has the same headers.
    for _ in 0..10 {
        assert_eq!(get(addr, "/login?token=bbt_0").await.status, 401);
    }
    let last = get(addr, &format!("/login?token={OPS}")).await;
    assert_eq!((last.status, last.header("set-cookie")), (429, None));
    assert_eq!(
        last.header("ratelimit-policy"),
        Some("\"logins\";q=10;w=3600")
    );
    assert!(
        last.text().contains("Too many questions"),
        "{}",
        last.text()
    );

    // Beside the full quota of its site the token reads on, to the end of its own.
    let bearer = format!("authorization: Bearer {OPS}");
    let token = async || send(addr, "GET", "/v1/probe/relays", &[&bearer], "").await;
    assert_eq!(token().await.status, 200);
    check(&token().await, "token", &rows(1_000_000), "the token");
}

/// Every type that `/openapi.json` names for an operation, by its name.
fn named(value: &Value, types: &mut BTreeSet<String>) {
    match value {
        Value::String(text) => types.extend(text.strip_prefix("/guide#").map(str::to_owned)),
        Value::Array(list) => list.iter().for_each(|value| named(value, types)),
        Value::Object(fields) => fields.values().for_each(|value| named(value, types)),
        _ => {}
    }
}

/// What each refusal has, and what only one with the type `name` has, in its headers and in its document.
fn whole(name: &str, answer: &Answer, doc: &Value) {
    assert_eq!(doc["format"], "bigbrotr.problem/1", "{name}");
    assert_eq!(doc["status"], answer.status, "{name}");
    let id = answer.header("x-request-id");
    assert_eq!(id.map(str::len), Some(26), "{name}");
    assert_eq!(doc["request_id"].as_str(), id, "{name}");
    for (header, value) in [
        ("content-type", "application/problem+json"),
        ("cache-control", "no-store"),
        ("x-content-type-options", "nosniff"),
        ("vary", "authorization, cookie, accept-encoding, origin"),
    ] {
        assert_eq!(answer.header(header), Some(value), "{name}");
    }
    let wait = doc["retry_after_s"].as_u64().map(|s| s.to_string());
    assert_eq!(answer.header("retry-after"), wait.as_deref(), "{name}");
    let can_pass = [
        "busy",
        "index-incomplete",
        "list-unknown",
        "rank-unavailable",
        "rate-limited",
        "search-building",
        "store-unavailable",
    ];
    assert_eq!(wait.is_some(), can_pass.contains(&name), "{name}: {doc}");
    let login = answer.header("www-authenticate");
    assert_eq!(login.is_some(), name == "token-required", "{name}");
    for (field, of) in [
        ("errors", "invalid-filter"),
        ("needs", "token-scope"),
        ("quota", "rate-limited"),
        ("state", "rank-unavailable"),
        ("what", "not-found"),
    ] {
        assert_eq!(doc.get(field).is_some(), name == of, "{name}: {doc}");
    }
}

/// ClickHouse at a port of its own. The end of the task cuts every connection and closes the port, as a stop of the engine.
async fn clickhouse_that_stops(db: &TempDb) -> (SocketAddr, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (addr, engine) = (
        listener.local_addr().unwrap(),
        db.clickhouse_addr().to_owned(),
    );
    let task = tokio::spawn(async move {
        let mut links = JoinSet::new();
        while let Ok((mut client, _)) = listener.accept().await {
            let engine = engine.clone();
            links.spawn(async move {
                let mut server = TcpStream::connect(engine).await.unwrap();
                let _ = copy_bidirectional(&mut client, &mut server).await;
            });
        }
    });
    (addr, task)
}

// Property: each type of a refusal that `/openapi.json` names comes from a route that it names it for, whole: its status,
// its headers, the id of its request and the fields of its type. An unknown name comes back cut at 256 characters, and no
// refusal holds a statement, the text of an engine, the name of a database or a token. Source of truth: the document itself,
// whose types are all met here but for `internal` (`http::errors_of_the_router`), and the states that this test makes.
#[tokio::test]
async fn each_type_of_a_refusal_comes() {
    const MISSING: &str = "eeeeeeeeeeeeeeee00000000000000000000000000000000000000000000000e";
    const EVENTS: &str = "/v1/events";
    const EVENT: &str = "/v1/event/{id}";
    const PUBKEY: &str = "/v1/pubkey/{key}";
    const STATUS: &str = "/v1/status";
    let db = story("mara", "a text").await;
    let (reader, visitor) = (db.reader().await, visitor(&db).await);
    let serve_over = async |limits: Limits, store: Store| {
        let operator = Box::pin(query(&db, &reader)).await.ranking(true);
        let anonymous = Box::pin(query_over(&db, store)).await.ranking(true);
        let about = Box::pin(installation(&db.postgres_url())).await;
        let app = App::public(access(), operator, anonymous, about).limited(limits);
        start(Arc::new(app), http::api(), Pages::default()).await
    };
    let serve = async |limits| serve_over(limits, db.store_as(&visitor).await).await;
    let document = document();
    let mut met = BTreeSet::new();
    let mut is = |want: &str, method: &str, path: &str, answer: &Answer| -> Value {
        let doc = answer.json();
        assert_eq!(doc["type"], format!("/guide#{want}"), "{path}: {doc}");
        let misfits = misfits(&document, method, path, answer);
        assert_eq!(misfits, Vec::<String>::new(), "{want}");
        whole(want, answer, &doc);
        for inner in ["SELECT ", "DB::Exception", db.name(), OPS, READ] {
            assert!(!answer.text().contains(inner), "{want}: {doc}");
        }
        met.insert(want.to_owned());
        doc
    };
    let with = async |addr, secret: &str, target: &str| {
        let bearer = format!("authorization: Bearer {secret}");
        send(addr, "GET", target, &[&bearer], "").await
    };
    let addr = serve(HOUR).await;
    let kind = "/v1/events?kind=1";

    let unknown = get(addr, &format!("{EVENTS}?{}=1", "%C3%A9".repeat(300))).await;
    let doc = is("invalid-filter", "GET", EVENTS, &unknown);
    assert_eq!(doc["errors"][0]["field"], "é".repeat(256));
    assert!(!unknown.text().contains(&"é".repeat(257)));
    let large = format!("{{\"#t\":[\"{}\"]}}", "x".repeat(64 * 1024));
    let large = send(addr, "POST", EVENTS, &[], &large).await;
    is("body-too-large", "POST", EVENTS, &large);
    is("token-required", "GET", STATUS, &get(addr, STATUS).await);
    let doc = is(
        "token-scope",
        "GET",
        STATUS,
        &with(addr, READ, STATUS).await,
    );
    assert_eq!(doc["needs"], "ops");
    for (reference, what) in [
        (MISSING.to_owned(), "event"),
        (format!("30023:{AUTHOR}:nothing"), "coordinate"),
    ] {
        let missing = get(addr, &format!("/v1/event/{reference}")).await;
        assert_eq!(is("not-found", "GET", EVENT, &missing)["what"], what);
    }
    let seen = get(addr, &format!("/v1/pubkey/{AUTHOR}?seen_from={AUTHOR}")).await;
    is("rank-unavailable", "GET", PUBKEY, &seen);
    // nothing is counted yet, and a file has no place for a `null`
    let values = get(addr, "/v1/tag/t?list=values&format=csv").await;
    is("list-unknown", "GET", "/v1/tag/{name}", &values);

    for (want, limits, secret) in [
        (
            "rate-limited",
            Limits {
                site_open: 0,
                ..HOUR
            },
            None,
        ),
        (
            "busy",
            Limits {
                anonymous_slots: 0,
                waiting: 0,
                ..HOUR
            },
            None,
        ),
        (
            "query-too-broad",
            Limits {
                operator_budget: Budget {
                    max_rows_to_read: 1,
                    ..ANSWER
                },
                ..HOUR
            },
            Some(READ),
        ),
    ] {
        let addr = serve(limits).await;
        let answer = match secret {
            Some(secret) => with(addr, secret, kind).await,
            None => get(addr, kind).await,
        };
        is(want, "GET", EVENTS, &answer);
    }

    // the text search is off, then maintain begins its index
    let words = "/v1/events?search=ferry";
    is("search-unavailable", "GET", EVENTS, &get(addr, words).await);
    index_says(&db, "building", 41, None).await;
    let doc = is("search-building", "GET", EVENTS, &get(addr, words).await);
    assert_eq!(doc["progress"], 41);

    // maintain removed what came up to a day of 2024
    let removed = "INSERT INTO derived (tbl, done_insert_day, rolled, state, updated) VALUES ('by_arrival', 0, 20000, 'ok', now()) \
                   ON CONFLICT (tbl) DO UPDATE SET rolled = excluded.rolled, state = excluded.state";
    db.postgres().batch_execute(removed).await.unwrap();
    let old = "/v1/events?order=arrival&arrived_since=2020-01-01";
    is("arrival-not-kept", "GET", EVENTS, &get(addr, old).await);

    testkit::is_whole(db.postgres(), Locator::Ids, false).await;
    let missing = get(addr, &format!("/v1/event/{MISSING}")).await;
    is("index-incomplete", "GET", EVENT, &missing);

    // the installation is a day old, and no collect has written of itself; then one without the sizes of the store
    for (want, sql) in [
        (
            "no-status",
            "DELETE FROM governor; UPDATE schema_migrations SET applied = now() - interval '1 day'",
        ),
        (
            "status-row",
            "INSERT INTO governor (id, at, history, history_since, live, bulk, guard, rejected, disk_free, stages) \
             VALUES (1, now(), 'goes', now(), 'reading', 'may_start', 'none', 0, 900000000000, '{}')",
        ),
    ] {
        db.postgres().batch_execute(sql).await.unwrap();
        is(want, "GET", STATUS, &with(addr, OPS, STATUS).await);
    }

    let (at, clickhouse) = clickhouse_that_stops(&db).await;
    let silent = serve_over(HOUR, db.store_through(&visitor, at).await).await;
    get(silent, kind).await.ok();
    clickhouse.abort();
    assert!(clickhouse.await.unwrap_err().is_cancelled());
    let doc = is("store-unavailable", "GET", EVENTS, &get(silent, kind).await);
    assert_eq!(doc["engine"], "clickhouse");

    // one reader may not read a table, which then is gone for the other too
    run(
        &db,
        &format!("REVOKE SELECT ON {}.lists FROM {visitor}", db.name()),
    )
    .await;
    is("store-privilege", "GET", EVENTS, &get(addr, kind).await);
    run(&db, "DROP TABLE lists SYNC").await;
    is(
        "store-refused",
        "GET",
        EVENTS,
        &with(addr, READ, kind).await,
    );

    let mut all = BTreeSet::new();
    named(&document["paths"], &mut all);
    assert!(all.remove("internal"));
    assert_eq!(met, all);
}
