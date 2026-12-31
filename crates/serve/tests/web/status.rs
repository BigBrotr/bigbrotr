//! `/status` over a socket (docs/spec/web.md#status). Its first screen is tested beside the words of `bigbrotr status`,
//! in the binary.

use std::time::{Duration, SystemTime};

use bigbrotr_serve::http;
use bigbrotr_serve::web;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::governor;
use bigbrotr_store::pg::rows::status_hour::Hour;
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use crate::common::{
    OPS, READ, asked, get, private, query, query_over, send, start, tick, with_proxy,
};
use crate::first_day::in_one_hour;
use crate::markup::{Tag, said, tags, within};
use crate::questions::words;

pub(crate) const ROLES: &str = r#"
    INSERT INTO role_status VALUES
    ('census', now(), 'running', now() - interval '1 hour', '{}'),
    ('maintain', now(), 'idle', now() - interval '1 hour', '{"waiting": [{"job": "statistics", "for": "live"},
      {"job": "backup", "for": "statistics"}]}')"#;

/// What collect writes beside the row of the governor at `at_ms`.
pub(crate) fn collect(at_ms: i64) -> Value {
    json!({
        "at_ms": at_ms, "since_ms": at_ms - 600_000,
        "relays": { "live": 18, "beyond_live_budget": 0, "beyond_traffic": 0, "no_live": { "auth_required": 0, "blocked": 0, "broad_filters_refused": 0 }, "connecting": 1, "first_dial": 0, "first_dial_s": null, "spent": 0, "backoff": 1, "paused": 0,
                    "refusing": 0, "history": 19, "history_done": 0, "history_begun": 7 },
        "ingest": { "events_per_s": 6.4, "received_per_s": 43.1, "dedupe_hit_share": 0.997,
                    "repeated_bodies_share": 0.0125 },
        "lag": { "admit_s": 0.03, "derived_s": 0.9, "live_p95_s": 1.8 },
        "memory": { "used_bytes": 402_653_184u64, "limit_bytes": 1_638_924_288u64 },
        "history": { "since": "all", "months": 85, "months_done": 7,
                     "waits": { "asked": 4, "host_pace": 2, "host_pace_at_key": 1, "hourly_connections": 0,
                                "relay_wait": 1, "memory": 0, "sockets": 12, "credit": 0, "own_fault": 0, "own_fault_clock": 0, "own_fault_path": 0 },
                     "ends": { "slowest": null, "all_days": 9.0 } },
        "sizes": { "live_connections": 19, "history_connections": 19, "live_pool_bytes": 16000000,
                   "cold_quota_bytes": 16000000, "cold_per_relay_bytes": 2097152 },
        "stages": {
            "sockets": { "live": 18, "live_bytes_per_s": 1.0e5, "read_pause_s": 0.0, "out_of_live": 0,
                         "history": 19, "history_requests": 19, "history_bytes_per_s": 1.0e6, "history_bytes_60s": 60_000_000u64 },
            "hosts": { "paused": 0, "refusing_24h": 0, "hosts": 17, "holding": 0 },
            "permits": { "live_bytes": 1_000_000u64, "history_bytes": 10_000_000u64 },
            "admission": { "queue_bytes": 1000u64, "oldest_ms": 3, "received_per_s": 43.1, "new_share": 0.15,
                           "verify_busy_share": 0.01 },
            "dedupe": { "waiting": 0, "oldest_ms": 0 },
            "writer": { "oldest_ms": 900, "cold_bytes": 0u64, "cold_holds": false },
            "wanted": { "oldest_ms": 0u64, "fetch_per_s": 0.0 },
            "derived": { "tables": [], "oldest_ms": 0 }
        }
    })
}

// Property (`web::status_clickhouse_down`): once ClickHouse refuses every connection the page still answers `200` with
// the roles of the rows of PostgreSQL, the figures of ClickHouse as the governor read them last, with the age of its row,
// and how the installation went. An hour with no row is a gap in its words, never a zero. Source of truth: the rows
// written here, and `/v1/status/hours` over the same socket. Each job of maintain that waits has a line that says for
// what. The end of history is the least that it takes, with the limit that sets it in the words of a person.
#[tokio::test]
async fn status_clickhouse_down() {
    in_one_hour(clickhouse_down).await;
}

async fn clickhouse_down() {
    let db = TempDb::with_views().await;
    let mut row = tick();
    let at_ms = bigbrotr_core::unix_ms(row.at);
    row.stages["collect"] = collect(at_ms);
    governor::upsert(db.postgres(), &row).await.unwrap();
    db.postgres().batch_execute(ROLES).await.unwrap();
    // four hours ago and three: the row between them and now is missing
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let rows = [(4, 1_000, Some(1_240)), (3, 6_300, None), (1, 9_000, None)];
    for (ago, events, delay_ms) in rows {
        let hour = Hour {
            at: SystemTime::now() - Duration::from_secs(ago * 3_600),
            tables: 312_004_118_000,
            disk_free: Some(903_400_000_000),
            memory: Some(1_250_000_000),
            events: Some(events),
            delay_ms,
        };
        assert!(c.put_hour(&hour).await.unwrap());
    }
    let (proxy, mut clickhouse) = with_proxy(&db).await;
    let store = db.store_through(&db.reader().await, proxy).await;
    let app = private(&db, query_over(&db, store).await).await;
    let addr = start(app, http::api(), web::with_api(web::pages())).await;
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
    // Most relays wait for a place: the days are the least that history takes, and the limit stands in words.
    for left in [
        "<dt>time left</dt><dd class=\"w\">at least <span class=\"d\">9</span>&nbsp;days ",
        "<span class=\"note\">set by the number of its places</span>",
    ] {
        assert!(page.text().contains(left), "{left}: {}", page.text());
    }
    // Of 20 relays (18 live, one that connects and one that waits) none gave its whole past, and 7 a part.
    let past = "0 of 20 relays done, 7 begun";
    assert!(words(&tags).contains(past), "{}", words(&tags));
    for waits in [
        "<dt>waits</dt><dd class=\"w\"><code>statistics</code> for live, which is late</dd>",
        "<dt>waits</dt><dd class=\"w\"><code>backup</code> for the end of <code>statistics</code></dd>",
    ] {
        assert!(page.text().contains(waits), "{waits}: {}", page.text());
    }
    // The time of the row is that of the page less the age of collect, which the document holds in whole seconds.
    let shown = |ms| {
        let at = web::fmt::instant(ms, web::fmt::To::Second);
        page.text().contains(at.as_str())
    };
    // The row of its memory has the name too.
    let of_collect = (page.text().split("<code>collect</code></dt>").skip(1))
        .filter_map(|after| after.split("</dd>").next())
        .find(|row| row.contains("last sign of life"))
        .unwrap();
    let aged = (0..120).find(|age| {
        let unit = if *age == 1 { "second" } else { "seconds" };
        of_collect.contains(&format!(
            "last sign of life <span class=\"d\">{age}</span> {unit} ago"
        ))
    });
    let at_most = |age: i64| shown(at_ms + age * 1_000) || shown(at_ms + (age + 1) * 1_000);
    assert!(aged.is_some_and(at_most), "{aged:?}: {}", page.text());

    let hours = asked(addr, "/v1/status/hours", OPS).await.ok();
    let items = hours["items"].as_array().unwrap();
    let events: Vec<&Value> = items.iter().map(|item| &item["events"]).collect();
    // the hour of now has no row, and the one before it no end; an hour more when one ends during the test
    assert_eq!(events[0], &json!(5_300), "{hours}");
    assert!(events[1..].iter().all(|n| n.is_null()), "{hours}");
    assert!([5, 6].contains(&events.len()), "{hours}");
    let numbers = |id: &str| -> Vec<String> {
        let rows = within(&tags, id).split(|t| t.name == "tr").skip(2);
        rows.map(|row| said(row).split_whitespace().collect::<Vec<_>>().join(" "))
            .collect()
    };
    let has = |id: &str, k: usize, words: &str| {
        let rows = numbers(id);
        assert!(rows[k].contains(words), "{id}, {k}: {rows:?}");
    };
    // the hours after the first one have one reason, so one row
    assert_eq!(numbers("nums-events").len(), 2);
    has("nums-events", 0, "5,300");
    has("nums-events", 1, "not recorded");
    has("nums-delay", 0, "1.24");
    has("nums-delay", 1, "no live event");
    has("nums-free", 0, "903.4");
    has("nums-free", 2, "not recorded");
    has("nums-used-memory", 3, "1.3");
    let link = |href: &str| tags.iter().any(|t| t.get("href") == Some(href));
    assert!(link("/status?last=month") && link("/v1/status/hours?last=day"));
    for last in ["month", "all"] {
        let page = asked(addr, &format!("/status?last={last}"), OPS).await;
        assert_eq!(page.status, 200, "{last}: {}", page.text());
    }
    assert_eq!(asked(addr, "/status?last=year", OPS).await.status, 400);
}

// Property: from an empty installation on, the page says of what was not measured that it is not measured yet, never a small
// number and never that no event came: in the first minute of collect, in the minutes before the first sample of the hour,
// and after it the numbers of the sample stand, with one value as a number and not as a drawing. The document has null for
// each of them, and `/v1/status` no time of a minute that is not over. Source of truth: docs/spec/flow.md#hours,
// docs/spec/web.md#status, and the rows written here.
#[tokio::test]
async fn status_from_the_first_minute() {
    in_one_hour(from_the_first_minute).await;
}

async fn from_the_first_minute() {
    let db = TempDb::with_views().await;
    db.postgres().batch_execute(ROLES).await.unwrap();
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let app = private(&db, query(&db, "bigbrotr").await).await;
    let addr = start(app, http::api(), web::with_api(web::pages())).await;
    let mut hour = Hour {
        at: SystemTime::now(),
        tables: 1_000_000,
        disk_free: Some(903_400_000_000),
        memory: None,
        events: None,
        delay_ms: None,
    };
    let read = async |age_ms: i64, live_p95_s: f64| {
        let mut row = tick();
        let mut part = collect(bigbrotr_core::unix_ms(row.at));
        part["since_ms"] = json!(bigbrotr_core::unix_ms(row.at) - age_ms);
        part["memory"]["used_bytes"] = json!(3_000_000);
        part["lag"]["live_p95_s"] = json!(live_p95_s);
        row.stages["collect"] = part;
        governor::upsert(db.postgres(), &row).await.unwrap();
        let page = tags(asked(addr, "/status", OPS).await.text());
        let hours = asked(addr, "/v1/status/hours", OPS).await.ok();
        let doc = asked(addr, "/v1/status", OPS).await.ok();
        let last = hours["items"].as_array().unwrap().last().unwrap().clone();
        (page, last, doc["lag"]["live_p95_s"].clone())
    };
    let block = |page: &[Tag], id: &str| words(within(page, id));

    assert!(c.put_hour(&hour).await.unwrap());
    for (age_ms, stage) in [
        (20_000, "receive → queryablenot measured yet"),
        (
            540_000,
            "receive → queryableno live event in the last minute",
        ),
    ] {
        let (page, last, lag) = read(age_ms, 0.0).await;
        assert!(lag.is_null());
        assert!(words(&page).contains(stage), "{stage}: {}", words(&page));
        for (id, field) in [
            ("live-delay", "delay_p95_ms"),
            ("collect-memory", "memory_bytes"),
        ] {
            let text = block(&page, id);
            assert!(text.contains("not measured yet"), "{id}: {text}");
            assert!(!text.contains("no live event"), "{id}: {text}");
            assert!(!text.contains("MB"), "{id}: {text}");
            assert!(last[field].is_null(), "{last}");
        }
        assert!(block(&page, "free-disk").contains("903.4 GB"));
    }

    // a collect that was stopped gives no sample any more, and its last minute says nothing of now
    let mut row = tick();
    let mut part = collect(bigbrotr_core::unix_ms(row.at));
    part["stopped"] = json!(true);
    part["lag"]["live_p95_s"] = json!(0.0);
    row.stages["collect"] = part;
    governor::upsert(db.postgres(), &row).await.unwrap();
    let page = tags(asked(addr, "/status", OPS).await.text());
    let text = words(&page);
    assert!(!text.contains("event in the last minute"), "{text}");
    for id in ["live-delay", "collect-memory"] {
        let text = block(&page, id);
        assert!(text.contains("not recorded"), "{id}: {text}");
        assert!(!text.contains("not measured yet"), "{id}: {text}");
    }

    // the first sample, in a minute with no live event
    hour.memory = Some(620_000_000);
    c.fill_hour(&hour).await.unwrap();
    let (page, last, _) = read(660_000, 0.0).await;
    assert_eq!(last["memory_bytes"], json!(620_000_000));
    let memory = block(&page, "collect-memory");
    assert!(memory.contains("620 MB"), "{memory}");
    let delay = block(&page, "live-delay");
    assert!(delay.contains("no live event"), "{delay}");
    let block = within(&page, "collect-memory");
    assert!(block.iter().all(|tag| tag.name != "figure"), "{memory}");

    // the second hour gives the chart its second point
    let before = Hour {
        at: hour.at - Duration::from_secs(3_600),
        memory: Some(500_000_000),
        ..hour
    };
    assert!(c.put_hour(&before).await.unwrap());
    // and in this one live was late for one of its minutes
    for delay_ms in [1_250, 48_000, 3_640] {
        let minute = Hour {
            delay_ms: Some(delay_ms),
            ..hour
        };
        c.fill_hour(&minute).await.unwrap();
    }
    let (page, last, _) = read(4_200_000, 1.8).await;
    let block = within(&page, "collect-memory");
    assert!(
        block.iter().any(|tag| tag.name == "figure"),
        "{}",
        words(block)
    );
    assert_eq!(last["delay_p95_ms"], json!(48_000));
    let delay = words(within(&page, "live-delay"));
    assert!(delay.contains("48"), "{delay}");
}

// Property: with the months of every relay done and the newest profiles and lists from before still coming, the page and
// the document say so, where the time left would stand. Source of truth: docs/spec/flow.md#history-progress, the row
// written here.
#[tokio::test]
async fn status_says_what_comes_after_the_notes() {
    let db = TempDb::with_views().await;
    let mut row = tick();
    let mut c = collect(bigbrotr_core::unix_ms(row.at));
    let h = &mut c["history"];
    h["months_done"] = h["months"].clone();
    h["ends"] = Value::Null;
    h["present"] = json!({ "before": "2026-06-28", "relays": 12, "alone": true });
    row.stages["collect"] = c;
    governor::upsert(db.postgres(), &row).await.unwrap();
    db.postgres().batch_execute(ROLES).await.unwrap();
    let app = private(&db, query(&db, "bigbrotr").await).await;
    let addr = start(app, http::api(), web::with_api(web::pages())).await;

    let doc = asked(addr, "/v1/status", OPS).await.ok();
    let history = &doc["roles"]["collect"]["history"];
    assert_eq!(history["days_left"], Value::Null);
    assert_eq!(
        history["present"],
        json!({ "before": "2026-06-28", "relays": 12, "alone": true })
    );
    let page = asked(addr, "/status", OPS).await;
    let said = "<dt>time left</dt><dd class=\"w\">the notes since 2026-06-28 are done<span class=\"note\">the newest \
                profiles and lists from before still come from <span class=\"d\">12</span>&nbsp;relays</span></dd>";
    assert!(page.text().contains(said), "{}", page.text());
}

// Property: the page is of the operator alone, the script asks for nothing but the page itself, and the one parameter
// has one value. Source of truth: docs/spec/web.md#access, #technology and #status.
#[tokio::test]
async fn status_is_for_the_operator() {
    let db = TempDb::with_views().await;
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
