//! `bigbrotr status` through the binary on the engines of compose.yaml (docs/spec/cli.md#status,
//! docs/spec/flow.md#status): the document against its committed schema, PostgreSQL alone, and the problems when the
//! rows cannot answer.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::net::TcpListener;
use std::process::{Command, Output};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::url::canonical;
use bigbrotr_store::pg::rows::governor::{self as row, Bulk, Governor, Guard, Live};
use bigbrotr_store::pg::rows::relay_status::{self, Socket, Tick};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

mod common;

fn example() -> String {
    format!("{}/../../config/example.toml", env!("CARGO_MANIFEST_DIR"))
}

/// A run of the binary with `-c example.toml`, the seed list fixture and only the variables of `env`.
fn bigbrotr(args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bigbrotr"));
    cmd.arg("-c")
        .arg(example())
        .args(args)
        .env_remove("BIGBROTR_CLICKHOUSE_URL")
        .env_remove("BIGBROTR_POSTGRES_URL")
        .env_remove("BIGBROTR_CONFIG")
        .env("BIGBROTR_SEEDS", common::seeds(3_000_000));
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn ms(t: SystemTime) -> i64 {
    i64::try_from(t.duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap()
}

/// The part of collect at `at_ms`, in the shape of `status::stages::Collect`.
fn part(at_ms: i64) -> Value {
    json!({
        "at_ms": at_ms, "since_ms": at_ms - 600_000,
        "relays": { "live": 18, "beyond_live_budget": 0, "connecting": 1, "backoff": 1, "paused": 0,
                    "refusing": 0, "history": 19, "history_done": 0 },
        "ingest": { "events_per_s": 6.4, "copies_per_s": 43.1, "dedupe_hit_ratio": 0.997,
                    "repeated_bodies_ratio": 0.0125 },
        "lag": { "admit_s": 0.03, "derived_s": 0.9, "live_p95_s": 1.8 },
        "memory": { "used_bytes": 402_653_184u64, "limit_bytes": 1_638_924_288u64 },
        "history": { "since": "all", "open_from": "2026-11", "open_to": "2027-01" },
        "stages": {
            "sockets": { "live": 18, "live_bytes_per_s": 1.0e5, "read_pause_s": 0.0, "out_of_live": 0,
                         "history_requests": 19, "history_bytes_per_s": 1.0e6, "history_bytes_60s": 60_000_000u64 },
            "hosts": { "paused": 0, "refusing_24h": 0, "hosts": 17, "holding": 0 },
            "permits": { "live_bytes": 1_000_000u64, "history_bytes": 10_000_000u64 },
            "admission": { "queue_bytes": 1000u64, "oldest_ms": 3, "copies_per_s": 43.1, "new_ratio": 0.15,
                           "verify_busy_ratio": 0.01 },
            "dedupe": { "fallback": 0, "oldest_ms": 0 },
            "writer": { "hot_months": 1, "oldest_ms": 900, "cold_bytes": 0u64 },
            "wanted": { "oldest_ms": 0u64, "fetch_per_s": 0.0 },
            "derived": { "tables": [], "oldest_ms": 0 }
        }
    })
}

/// Writes the governor row at `at`, with the part of collect at `at_ms`, and the row of one relay.
async fn rows(db: &TempDb, at: SystemTime, at_ms: i64) {
    let g = Governor {
        at,
        credit: 1 << 29,
        cap: 1 << 30,
        epoch_ms: 2000,
        live: Live::Reading,
        bulk: Bulk::MayStart,
        guard: Guard::None,
        p: Some(7.0),
        m: Some(0.03),
        l: Some(0.04),
        delayed: 0,
        rejected: 0,
        disk_free: 212_118_002_176,
        wanted: 1204,
        reason: "calm: credit up".to_owned(),
        stages: json!({ "transfer": {}, "store": { "record_bytes": 312_004_118u64, "volume_bytes": 500_000_000_000u64 },
                        "collect": part(at_ms) }),
    };
    row::upsert(db.postgres(), &g).await.unwrap();
    let url = canonical("wss://relay.example.org").unwrap();
    let id = db.store().relay_id(&url, "operator").await.unwrap().0;
    let tick = Tick {
        socket: Socket::Connected,
        live_rate: Some(412.0),
        ..Tick::new(i32::try_from(id).unwrap())
    };
    relay_status::upsert_changed(db.postgres(), at, &[tick])
        .await
        .unwrap();
}

fn stdout(out: &Output) -> String {
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout.clone()).unwrap()
}

/// The errors of `value` under `schema`: the JSON Schema 2020-12 keywords that a generated schema uses, read here
/// independent of schemars. A keyword outside that set is an error, so no schema passes by a keyword not read.
fn validate(root: &Value, schema: &Value, value: &Value, at: &str, errors: &mut Vec<String>) {
    let Some(schema) = schema.as_object() else {
        if schema == &Value::Bool(false) {
            errors.push(format!("{at}: the schema is false"));
        }
        return;
    };
    for (word, arg) in schema {
        match word.as_str() {
            "$schema" | "$defs" | "title" | "description" | "default" => {}
            "$ref" => {
                let pointer = arg.as_str().unwrap().strip_prefix('#').unwrap();
                validate(root, root.pointer(pointer).unwrap(), value, at, errors);
            }
            "type" => {
                let allowed: Vec<&str> = match arg {
                    Value::String(t) => vec![t.as_str()],
                    list => list
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|t| t.as_str().unwrap())
                        .collect(),
                };
                if !allowed.iter().any(|t| is_type(value, t)) {
                    errors.push(format!("{at}: {value} is not {allowed:?}"));
                }
            }
            "enum" => {
                if !arg.as_array().unwrap().contains(value) {
                    errors.push(format!("{at}: {value} is not in {arg}"));
                }
            }
            "const" => {
                if arg != value {
                    errors.push(format!("{at}: {value} is not {arg}"));
                }
            }
            "properties" => {
                if let Some(object) = value.as_object() {
                    for (key, sub) in arg.as_object().unwrap() {
                        if let Some(v) = object.get(key) {
                            validate(root, sub, v, &format!("{at}.{key}"), errors);
                        }
                    }
                }
            }
            "additionalProperties" => {
                if let Some(object) = value.as_object() {
                    let known = schema.get("properties").and_then(Value::as_object);
                    for (key, v) in object {
                        if known.is_none_or(|k| !k.contains_key(key)) {
                            validate(root, arg, v, &format!("{at}.{key}"), errors);
                        }
                    }
                }
            }
            "required" => {
                if let Some(object) = value.as_object() {
                    for key in arg.as_array().unwrap() {
                        if !object.contains_key(key.as_str().unwrap()) {
                            errors.push(format!("{at}: no key {key}"));
                        }
                    }
                }
            }
            "items" => {
                if let Some(items) = value.as_array() {
                    for (i, v) in items.iter().enumerate() {
                        validate(root, arg, v, &format!("{at}[{i}]"), errors);
                    }
                }
            }
            "anyOf" | "oneOf" => {
                let passing = arg
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|sub| {
                        let mut e = Vec::new();
                        validate(root, sub, value, at, &mut e);
                        e.is_empty()
                    })
                    .count();
                if (word == "anyOf" && passing == 0) || (word == "oneOf" && passing != 1) {
                    errors.push(format!("{at}: {passing} branches of {word} fit {value}"));
                }
            }
            "minimum" => {
                if let (Some(v), Some(bound)) = (value.as_f64(), arg.as_f64())
                    && v < bound
                {
                    errors.push(format!("{at}: {value} is below {arg}"));
                }
            }
            "format" => {
                if let Some(n) = value.as_number() {
                    let fits = match arg.as_str().unwrap() {
                        "uint8" => n.as_u64().is_some_and(|v| u8::try_from(v).is_ok()),
                        "uint32" => n.as_u64().is_some_and(|v| u32::try_from(v).is_ok()),
                        "uint64" | "uint" => n.as_u64().is_some(),
                        "int64" | "int" => n.as_i64().is_some(),
                        "double" | "float" => true,
                        other => panic!("{at}: the format {other} is not read by this check"),
                    };
                    if !fits {
                        errors.push(format!("{at}: {value} is not {arg}"));
                    }
                }
            }
            other => errors.push(format!(
                "{at}: the keyword {other} is not read by this check"
            )),
        }
    }
}

fn is_type(value: &Value, t: &str) -> bool {
    match t {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "string" => value.is_string(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        other => panic!("not a JSON type: {other}"),
    }
}

// Property: `status --json` on written `governor` and `relay_status` rows is valid under the committed
// `bigbrotr.status/1` schema and holds the ingest shares, the relay counts and the governor values of the row; the
// bottleneck is a name of the rule. Source of truth: crates/core/schemas/status-1.json (committed, settled) and the
// values written here.
#[tokio::test]
async fn document_matches_schema() {
    let db = TempDb::new().await;
    let now = SystemTime::now();
    rows(&db, now, ms(now)).await;
    let pg = db.postgres_url();
    let out = bigbrotr(&["status", "--json"], &[("BIGBROTR_POSTGRES_URL", &pg)]);
    let doc: Value = serde_json::from_str(&stdout(&out)).unwrap();
    let schema: Value = serde_json::from_str(
        &std::fs::read_to_string(format!(
            "{}/../core/schemas/status-1.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap(),
    )
    .unwrap();
    let mut errors = Vec::new();
    validate(&schema, &schema, &doc, "$", &mut errors);
    assert!(errors.is_empty(), "{errors:#?}\n{doc:#}");
    let collect = &doc["roles"]["collect"];
    assert_eq!(collect["ingest"], part(0)["ingest"]);
    assert_eq!(collect["relays"], part(0)["relays"]);
    assert_eq!(collect["governor"]["wanted"], 1204);
    assert_eq!(collect["governor"]["credit_ratio"], 0.5);
    assert_eq!(collect["bottleneck"], "sockets");
    assert_eq!(doc["disk"]["used_bytes"], 312_004_118u64);
    assert_eq!(doc["memory"]["collect"]["used_bytes"], 402_653_184u64);
    for variant in [&["--stages"][..], &["--why", "credit"], &["--why", "disk"]] {
        let args: Vec<&str> = ["status", "--json"]
            .iter()
            .chain(variant)
            .copied()
            .collect();
        let other: Value =
            serde_json::from_str(&stdout(&bigbrotr(&args, &[("BIGBROTR_POSTGRES_URL", &pg)])))
                .unwrap();
        assert_eq!(other["format"], "bigbrotr.status/1", "{variant:?}");
    }
}

// Property: `status` reads PostgreSQL alone: with the ClickHouse address at a closed port, or not set, every variant
// exits 0 and prints the last state of a collect that stopped (stale), and `status relay` its row. It runs in a
// read-only session (`default_transaction_read_only`), so it writes nothing, and the rows are as written after it.
// Source of truth: docs/spec/cli.md#status ("it works when ClickHouse is down") and docs/spec/flow.md#status ("shows
// the last state when collect is stopped").
#[tokio::test]
async fn works_without_clickhouse() {
    let db = TempDb::new().await;
    let now = SystemTime::now();
    let stopped = ms(now) - 600_000;
    rows(&db, now - Duration::from_secs(300), stopped).await;
    let before = db
        .postgres()
        .query_one("SELECT stages::text, at FROM governor", &[])
        .await
        .unwrap();
    let read_only = format!(
        "{}&options=-c%20default_transaction_read_only%3Don",
        db.postgres_url()
    );
    let closed = format!("http://bigbrotr:bigbrotr@127.0.0.1:{}", closed_port());
    for env in [
        vec![("BIGBROTR_POSTGRES_URL", read_only.as_str())],
        vec![
            ("BIGBROTR_POSTGRES_URL", read_only.as_str()),
            ("BIGBROTR_CLICKHOUSE_URL", closed.as_str()),
        ],
    ] {
        let text = stdout(&bigbrotr(&["status"], &env));
        assert!(text.contains("collect\tstale\t18 relays live"), "{text}");
        assert!(
            text.contains("history\tsince all · 0 of 19 relays done"),
            "{text}"
        );
        let json: Value =
            serde_json::from_str(&stdout(&bigbrotr(&["status", "--json"], &env))).unwrap();
        assert_eq!(json["roles"]["collect"]["state"], "stale");
        assert_eq!(json["roles"]["collect"]["since_ms"], stopped - 600_000);
        for variant in [&["--stages"][..], &["--why", "credit"], &["--why", "disk"]] {
            let args: Vec<&str> = ["status"].iter().chain(variant).copied().collect();
            assert!(!stdout(&bigbrotr(&args, &env)).is_empty(), "{variant:?}");
        }
        let relay = stdout(&bigbrotr(
            &["status", "relay", "wss://RELAY.example.org/"],
            &env,
        ));
        assert!(
            relay.starts_with("wss://relay.example.org · relay "),
            "{relay}"
        );
        let doc: Value = serde_json::from_str(&stdout(&bigbrotr(
            &["status", "relay", "wss://relay.example.org", "--json"],
            &env,
        )))
        .unwrap();
        assert_eq!(
            (
                doc["format"].as_str(),
                doc["ok"].as_bool(),
                doc["socket"].as_str()
            ),
            (
                Some("bigbrotr.status.relay/1"),
                Some(true),
                Some("connected")
            )
        );
    }
    let after = db
        .postgres()
        .query_one("SELECT stages::text, at FROM governor", &[])
        .await
        .unwrap();
    assert_eq!(
        (before.get::<_, String>(0), before.get::<_, SystemTime>(1)),
        (after.get::<_, String>(0), after.get::<_, SystemTime>(1))
    );
}

// Property: when the rows cannot answer, `status` prints a problem and no state: no governor row yet (exit 1), a part
// of collect that no collect writes (exit 1, its cause named), a relay with no row (exit 4), a URL that the URL rules
// refuse (exit 2), PostgreSQL that takes no connection (exit 1), no PostgreSQL address (exit 2). Source of truth:
// docs/spec/cli.md#exit-codes.
#[tokio::test]
async fn problems_when_rows_cannot_answer() {
    let db = TempDb::new().await;
    let pg = db.postgres_url();
    let env = [("BIGBROTR_POSTGRES_URL", pg.as_str())];
    let problem = |args: &[&str], env: &[(&str, &str)]| {
        let mut all = args.to_vec();
        all.push("--json");
        let out = bigbrotr(&all, env);
        let doc: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{args:?}: {e}: {}", String::from_utf8_lossy(&out.stderr)));
        (
            out.status.code(),
            doc["type"].as_str().unwrap_or("").to_owned(),
            doc,
        )
    };
    let (code, kind, _) = problem(&["status"], &env);
    assert_eq!((code, kind.as_str()), (Some(1), "/docs/problems#no-status"));

    let mut bad = part(0);
    bad["relays"]["history_done"] = json!(20);
    let g = Governor {
        at: SystemTime::now(),
        credit: 0,
        cap: 1,
        epoch_ms: 2000,
        live: Live::Reading,
        bulk: Bulk::MayStart,
        guard: Guard::None,
        p: None,
        m: None,
        l: None,
        delayed: 0,
        rejected: 0,
        disk_free: 0,
        wanted: 0,
        reason: "start".to_owned(),
        stages: json!({ "collect": bad }),
    };
    row::upsert(db.postgres(), &g).await.unwrap();
    let (code, kind, doc) = problem(&["status"], &env);
    assert_eq!(
        (code, kind.as_str()),
        (Some(1), "/docs/problems#status-row")
    );
    assert!(
        doc["detail"].as_str().unwrap().contains("history_done 20"),
        "{doc}"
    );

    let (code, kind, _) = problem(&["status", "relay", "wss://no.such.example.org"], &env);
    assert_eq!((code, kind.as_str()), (Some(4), "/docs/problems#not-found"));
    let (code, kind, _) = problem(&["status", "relay", "https://x\u{202e}.org"], &env);
    assert_eq!(
        (code, kind.as_str()),
        (Some(2), "/docs/problems#invalid-url")
    );

    db.allow_connections(false).await;
    let (code, kind, _) = problem(&["status"], &env);
    assert_eq!(
        (code, kind.as_str()),
        (Some(1), "/docs/problems#store-unavailable")
    );
    db.allow_connections(true).await;
    let (code, kind, _) = problem(&["status"], &[]);
    assert_eq!(
        (code, kind.as_str()),
        (Some(2), "/docs/problems#engine-url")
    );
}
