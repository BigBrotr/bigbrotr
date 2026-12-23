//! What a refusal says (docs/spec/api.md#errors).

use std::sync::Arc;

use bigbrotr_serve::access::Access;
use bigbrotr_serve::http::{App, Caller, Document, Limits, Problem, Routes, Trust};
use bigbrotr_serve::tokens;
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use crate::common::{Answer, COOKIE_KEY, OPS, get, query, send, start};
use crate::record::{database, run};

/// A read of one row.
#[utoipa::path(get, path = "/v1/probe/row")]
async fn row(caller: Caller) -> Result<Document<Value>, Problem> {
    let id = "0".repeat(64);
    caller.query().resolve(&id, caller.budget()).await?;
    Ok(Document(json!({})))
}

/// A serve over `db` whose token `ops` has 1 M rows a minute.
async fn serve(db: &TempDb, limits: Limits) -> std::net::SocketAddr {
    let tokens = tokens::parse(&format!("ops {OPS} 1M ops\n")).unwrap();
    let access = Access::new(tokens, COOKIE_KEY);
    let reader = db.reader().await;
    let (operator, anonymous) = (query(db, &reader).await, query(db, &reader).await);
    let app = App::public(access, operator, anonymous).limited(limits);
    let app = Arc::new(app.trusting(Trust::default()));
    let pages = bigbrotr_serve::web::pages();
    start(app, Routes::default().public(__path_row, row), pages).await
}

// Property: a `429` names the quota that is used, with the wait in its body and in `Retry-After`, the state of that
// quota in the RateLimit headers, and nobody keeps it: the quota of a token over its rows; that of an address over its
// rows, with its requests at once open and with its tries at the login used; that of all addresses together. Source of
// truth: the row `rate-limited` of docs/spec/api.md#errors, and docs/spec/api.md#conventions ("Headers").
#[tokio::test]
async fn quota_is_named() {
    let db = database().await;
    // The read of a missing id reads the first granule of the index.
    run(
        &db,
        "INSERT INTO id_index (id8, kind, created_at, pk4, id4) SELECT reinterpretAsFixedString(number), 1, 1, \
         toFixedString('', 4), toFixedString('', 4) FROM numbers(1000)",
    )
    .await;
    let check = |answer: &Answer, quota: &str, policy: &str, what: &str| {
        let doc = answer.json();
        assert_eq!(
            (answer.status, &doc["quota"]),
            (429, &json!(quota)),
            "{what}: {doc}"
        );
        assert_eq!(doc["type"], "/docs/problems#rate-limited");
        let wait = doc["retry_after_s"].as_u64().unwrap();
        assert!((1..=60).contains(&wait), "{what}: {wait}");
        assert_eq!(
            answer.header("retry-after"),
            Some(wait.to_string().as_str())
        );
        assert_eq!(answer.header("cache-control"), Some("no-store"), "{what}");
        assert_eq!(answer.header("ratelimit-policy"), Some(policy), "{what}");
        assert!(doc["detail"].as_str().unwrap().contains(what), "{doc}");
    };
    let rows = |q: u64| format!("\"rows\";q={q};w=60");
    let few = Limits {
        address_rows: 1,
        ..Limits::START
    };
    let addr = serve(&db, few).await;
    get(addr, "/v1/probe/row").await.ok();
    check(
        &get(addr, "/v1/probe/row").await,
        "address",
        &rows(1),
        "its rows",
    );

    let addr = serve(
        &db,
        Limits {
            address_open: 0,
            ..Limits::START
        },
    )
    .await;
    let open = get(addr, "/v1/probe/row").await;
    check(&open, "address", &rows(200_000_000), "at once");

    let addr = serve(
        &db,
        Limits {
            anonymous_rows: 1,
            ..Limits::START
        },
    )
    .await;
    get(addr, "/v1/probe/row").await.ok();
    check(
        &get(addr, "/v1/probe/row").await,
        "global",
        &rows(1),
        "all readers",
    );

    // The page of the login is no document, and has the same headers.
    for _ in 0..10 {
        assert_eq!(get(addr, "/login?token=bbt_0").await.status, 401);
    }
    let last = get(addr, &format!("/login?token={OPS}")).await;
    assert_eq!((last.status, last.header("set-cookie")), (429, None));
    assert_eq!(
        last.header("ratelimit-policy"),
        Some("\"logins\";q=10;w=60")
    );
    assert!(last.text().contains("too often"), "{}", last.text());

    // Beside a full quota of all the addresses the token reads on, to the end of its own.
    run(
        &db,
        "INSERT INTO id_index (id8, kind, created_at, pk4, id4) SELECT toFixedString('', 8), 1, number, \
         toFixedString('', 4), toFixedString('', 4) FROM numbers(1100000)",
    )
    .await;
    let bearer = format!("authorization: Bearer {OPS}");
    let token = async || send(addr, "GET", "/v1/probe/row", &[&bearer], "").await;
    assert_eq!(token().await.status, 200);
    check(&token().await, "token", &rows(1_000_000), "the token");
}
