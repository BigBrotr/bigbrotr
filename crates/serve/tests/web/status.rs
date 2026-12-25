//! `/status` over a socket (docs/spec/web.md#status). Its first screen is tested beside the words of `bigbrotr status`,
//! in the binary.

use bigbrotr_serve::http;
use bigbrotr_serve::web;
use bigbrotr_store::pg::rows::governor;
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use crate::common::{
    OPS, READ, asked, get, private, query, query_over, send, start, tick, with_proxy,
};
use crate::markup::tags;

pub(crate) const ROLES: &str = r#"
    INSERT INTO role_status VALUES
    ('census', now(), 'running', now() - interval '1 hour', '{}'),
    ('maintain', now(), 'idle', now() - interval '1 hour', '{}')"#;

/// What collect writes beside the row of the governor at `at_ms`.
pub(crate) fn collect(at_ms: i64) -> Value {
    json!({
        "at_ms": at_ms, "since_ms": at_ms - 600_000,
        "relays": { "live": 18, "beyond_live_budget": 0, "connecting": 1, "spent": 0, "backoff": 1, "paused": 0,
                    "refusing": 0, "history": 19, "history_done": 0 },
        "ingest": { "events_per_s": 6.4, "received_per_s": 43.1, "dedupe_hit_share": 0.997,
                    "repeated_bodies_share": 0.0125 },
        "lag": { "admit_s": 0.03, "derived_s": 0.9, "live_p95_s": 1.8 },
        "memory": { "used_bytes": 402_653_184u64, "limit_bytes": 1_638_924_288u64 },
        "history": { "since": "all", "open_from": "2026-11", "open_to": "2027-01" },
        "stages": {
            "sockets": { "live": 18, "live_bytes_per_s": 1.0e5, "read_pause_s": 0.0, "out_of_live": 0,
                         "history_requests": 19, "history_bytes_per_s": 1.0e6, "history_bytes_60s": 60_000_000u64 },
            "hosts": { "paused": 0, "refusing_24h": 0, "hosts": 17, "holding": 0 },
            "permits": { "live_bytes": 1_000_000u64, "history_bytes": 10_000_000u64 },
            "admission": { "queue_bytes": 1000u64, "oldest_ms": 3, "received_per_s": 43.1, "new_share": 0.15,
                           "verify_busy_share": 0.01 },
            "dedupe": { "waiting": 0, "oldest_ms": 0 },
            "writer": { "hot_months": 1, "oldest_ms": 900, "cold_bytes": 0u64, "cold_holds": false },
            "wanted": { "oldest_ms": 0u64, "fetch_per_s": 0.0 },
            "derived": { "tables": [], "oldest_ms": 0 }
        }
    })
}

// Property (`web::status_clickhouse_down`): once ClickHouse refuses every connection the page still answers `200` with
// the roles of the rows of PostgreSQL, and the figures of ClickHouse as the governor read them last, with the time of
// its row. Source of truth: the rows written here.
#[tokio::test]
async fn status_clickhouse_down() {
    let db = TempDb::new().await;
    let mut row = tick();
    let at_ms = bigbrotr_core::unix_ms(row.at);
    row.stages["collect"] = collect(at_ms);
    governor::upsert(db.postgres(), &row).await.unwrap();
    db.postgres().batch_execute(ROLES).await.unwrap();
    let (proxy, mut clickhouse) = with_proxy(&db).await;
    let store = db.store_through(&db.reader().await, proxy).await;
    let app = private(&db, query_over(&db, store).await).await;
    let addr = start(app, http::api(), web::pages()).await;
    clickhouse.shutdown().await;

    let gone = asked(addr, "/v1/events/count?kinds=1", OPS).await;
    assert_eq!(gone.status, 503, "{}", gone.text());
    let page = asked(addr, "/status", OPS).await;
    assert_eq!(page.status, 200, "{}", page.text());
    let doc = asked(addr, "/v1/status", OPS).await.ok();
    let tags = tags(page.text());
    let sizes = |bytes: u64| {
        let exact = bigbrotr_core::doc::thousands(bytes);
        tags.iter().any(|t| t.get("title") == Some(&exact))
    };
    for bytes in [212_118_002_176, 312_004_118] {
        assert!(sizes(bytes), "{bytes}: {}", page.text());
    }
    let text: String = tags.iter().map(|t| t.text.as_str()).collect();
    for role in doc["roles"].as_object().unwrap().keys() {
        assert!(text.contains(role.as_str()), "{role}: {text}");
    }
    assert_eq!(doc["roles"].as_object().unwrap().len(), 3, "{doc}");
    // the document holds the age of a row in whole seconds
    let shown = |ms| {
        let at = web::fmt::instant(ms, web::fmt::To::Second);
        page.text().contains(at.as_str())
    };
    assert!(shown(at_ms) || shown(at_ms + 1_000), "{}", page.text());
}

// Property: the page is of the operator alone, the script asks for nothing but the page itself, and the one parameter
// has one value. Source of truth: docs/spec/web.md#access, #technology and #status.
#[tokio::test]
async fn status_is_for_the_operator() {
    let db = TempDb::new().await;
    governor::upsert(db.postgres(), &tick()).await.unwrap();
    let addr = start(
        private(&db, query(&db, "bigbrotr").await).await,
        http::api(),
        web::pages(),
    )
    .await;
    assert_eq!(get(addr, "/status").await.status, 401);
    let bearer = format!("authorization: Bearer {READ}");
    let read = send(addr, "GET", "/status", &[&bearer], "").await;
    assert_eq!(read.status, 403);

    let page = asked(addr, "/status", OPS).await;
    assert_eq!(page.header("cache-control"), Some("no-store"));
    let script = tags(page.text())
        .iter()
        .find_map(|t| t.get("src").map(str::to_owned))
        .unwrap();
    let script = get(addr, &script).await;
    let script = script.text();
    assert_eq!(script.matches("fetch(").count(), 1, "{script}");
    assert!(script.contains("fetch(location.href,"), "{script}");
    for other in [
        "XMLHttpRequest",
        "sendBeacon",
        "import",
        "WebSocket",
        "http",
    ] {
        assert!(!script.contains(other), "{other}");
    }

    let paused = asked(addr, "/status?refresh=off", OPS).await;
    assert!(!paused.text().contains("<script"), "{}", paused.text());
    for target in ["/status?refresh=on", "/status?pause=1"] {
        assert_eq!(asked(addr, target, OPS).await.status, 400, "{target}");
    }
}
