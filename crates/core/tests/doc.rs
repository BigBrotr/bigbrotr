//! Property: `StatusDoc` is `bigbrotr.status/1` as the specification prints it at v0.2: the examples of
//! docs/spec/cli.md#status and docs/spec/api.md#res-status, less the keys of later stages, read into the type and
//! written back unchanged; the committed schema holds the keys of v0.2 and no later one.
//! Source of truth: the examples in the text of the specification, read by the test, and the key list of v0.2 below
//! (the Design of the v0.2 document: docs/spec/api.md#res-status, docs/spec/flow.md#status).

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;

use bigbrotr_core::doc::{StatusDoc, keys};
use serde_json::Value;

/// Every key of `bigbrotr.status/1` at v0.2, objects and their keys; `[]` stands for the items of an array.
const V02: &[&str] = &[
    "format",
    "bigbrotr",
    "as_of_ms",
    "config_hash",
    "schema",
    "schema.clickhouse",
    "schema.postgres",
    "roles",
    "roles.collect",
    "roles.collect.state",
    "roles.collect.since_ms",
    "roles.collect.heartbeat_age_s",
    "roles.collect.relays",
    "roles.collect.relays.live",
    "roles.collect.relays.beyond_live_budget",
    "roles.collect.relays.connecting",
    "roles.collect.relays.backoff",
    "roles.collect.relays.paused",
    "roles.collect.relays.refusing",
    "roles.collect.relays.history",
    "roles.collect.relays.history_done",
    "roles.collect.ingest",
    "roles.collect.ingest.events_per_s",
    "roles.collect.ingest.copies_per_s",
    "roles.collect.ingest.dedupe_hit_ratio",
    "roles.collect.ingest.repeated_bodies_ratio",
    "roles.collect.governor",
    "roles.collect.governor.credit_ratio",
    "roles.collect.governor.parts_max",
    "roles.collect.governor.merge_pool_ratio",
    "roles.collect.governor.wanted",
    "lag",
    "lag.admit_s",
    "lag.epoch_s",
    "lag.chain_s",
    "lag.derived_s",
    "lag.live_p95_s",
    "disk",
    "disk.used_bytes",
    "disk.free_bytes",
    "disk.refuse_bytes",
    "disk.collection_stop_bytes",
    "disk.history_stop_bytes",
    "disk.days_to_history_stop",
    "memory",
    "memory.collect",
    "memory.collect.used_bytes",
    "memory.collect.limit_bytes",
    "alerts",
    "alerts[]",
    "alerts[].name",
    "alerts[].since_ms",
    "alerts[].value",
    "alerts[].fix",
    "alerts[].fix[]",
    "alerts[].doc",
    "warnings",
    "warnings[]",
    "warnings[].name",
    "warnings[].since_ms",
    "warnings[].value",
    "warnings[].fix",
    "warnings[].fix[]",
    "warnings[].doc",
];

/// The keys of the examples that come after v0.2, each with the text that dates it: `verdict`, `setup`, every
/// role but collect, `backup`, `notify` and `heartbeat` (api.md#res-status, "Release"; cli.md#status, "Release");
/// `config_applied` and `generated_current` (the generated files of `config env`, v0.3); the engines in `memory`
/// (every role, v0.3); `roles.collect.bottleneck` (the stage names of `status --stages`, not a v0.2 key of the
/// document).
const LATER: &[&str] = &[
    "verdict",
    "setup",
    "config_applied",
    "generated_current",
    "roles.census",
    "roles.serve",
    "roles.maintain",
    "roles.collect.bottleneck",
    "memory.clickhouse",
    "memory.postgres",
    "backup",
    "notify",
    "heartbeat",
];

fn spec(name: &str) -> String {
    let path = format!("{}/../../docs/spec/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The JSON document that follows `command` in the code block of `anchor`.
fn example(file: &str, anchor: &str, command: &str) -> Value {
    let text = spec(file);
    let section = &text[text.find(&format!("<a id=\"{anchor}\"></a>")).unwrap()..];
    let start = section.find(command).unwrap() + command.len();
    let body = &section[start..];
    let body = &body[body.find('\n').unwrap()..body.find("\n```").unwrap()];
    serde_json::from_str(body).unwrap_or_else(|e| panic!("{file}#{anchor}: {e}"))
}

/// Removes every key whose path is not in `keep` and returns the paths removed.
fn prune(value: &mut Value, path: &str, keep: &BTreeSet<&str>, removed: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            let mut gone = Vec::new();
            for (key, child) in map.iter_mut() {
                let here = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                if keep.contains(here.as_str()) {
                    prune(child, &here, keep, removed);
                } else {
                    gone.push(key.clone());
                    removed.push(here);
                }
            }
            for key in gone {
                map.remove(&key);
            }
        }
        Value::Array(items) => {
            for item in items {
                prune(item, &format!("{path}[]"), keep, removed);
            }
        }
        _ => {}
    }
}

/// The two examples, each less its keys of later stages.
fn examples_of_v02() -> Vec<(&'static str, Value)> {
    let keep: BTreeSet<&str> = V02.iter().copied().collect();
    let mut out = Vec::new();
    for (file, anchor, command) in [
        ("cli.md", "status", "$ ./bigbrotr status --json"),
        ("api.md", "res-status", "http://localhost:7070/v1/status"),
    ] {
        let mut doc = example(file, anchor, command);
        let mut removed = Vec::new();
        prune(&mut doc, "", &keep, &mut removed);
        for key in &removed {
            assert!(
                LATER.contains(&key.as_str()),
                "{file}: {key} is neither a v0.2 key nor a later one"
            );
        }
        out.push((file, doc));
    }
    out
}

#[test]
fn status_round_trip() {
    for (file, example) in examples_of_v02() {
        let doc: StatusDoc =
            serde_json::from_value(example.clone()).unwrap_or_else(|e| panic!("{file}: {e}"));
        let text = serde_json::to_string(&doc).unwrap();
        assert!(
            text.starts_with(r#"{"format":"bigbrotr.status/1","#),
            "{file}: {text}"
        );
        let back: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(back, example, "{file}: the same keys and values");
    }
    // The cli.md example has a firing alert, the api.md one a null `days_to_history_stop`: both forms are read.
    let alert = &examples_of_v02()[0].1["alerts"][0];
    assert_eq!(alert["name"], "BackupLate");
    assert!(examples_of_v02()[1].1["disk"]["days_to_history_stop"].is_null());

    // No other string reads as this document.
    let (_, mut other) = examples_of_v02().remove(0);
    other["format"] = "bigbrotr.status/2".into();
    assert!(serde_json::from_value::<StatusDoc>(other).is_err());
}

/// The JSON type of an example value, as a schema names it.
fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_f64() => "number",
        Value::Number(_) => "integer",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Every key path of an example value with its JSON type.
fn example_keys(value: &Value, path: &str, out: &mut Vec<(String, &'static str)>) {
    if !path.is_empty() {
        out.push((path.to_string(), json_type(value)));
    }
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let here = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                example_keys(child, &here, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                example_keys(item, &format!("{path}[]"), out);
            }
        }
        _ => {}
    }
}

#[test]
fn status_keys_of_v02() {
    let path = format!("{}/schemas/status-1.json", env!("CARGO_MANIFEST_DIR"));
    let schema: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let keys = keys(&schema);

    let committed: BTreeSet<&str> = keys.keys().map(String::as_str).collect();
    let v02: BTreeSet<&str> = V02.iter().copied().collect();
    assert_eq!(
        committed, v02,
        "the committed schema holds the keys of v0.2, no more"
    );
    for later in ["verdict", "setup", "backup", "notify", "heartbeat"] {
        assert!(
            !keys
                .keys()
                .any(|k| k.split(['.', '[']).next() == Some(later)),
            "{later} is a key of v0.3"
        );
    }

    // The type of each key accepts the value of the examples; an integer is also a JSON number.
    for (file, example) in examples_of_v02() {
        let mut found = Vec::new();
        example_keys(&example, "", &mut found);
        for (key, ty) in found {
            let types: Vec<&str> = keys[&key].split('|').collect();
            let fits = types.contains(&ty) || (ty == "integer" && types.contains(&"number"));
            assert!(
                fits,
                "{file}: {key} is {ty} in the example, {} in the schema",
                keys[&key]
            );
        }
    }
    // Option where an example shows null, and only there.
    assert_eq!(keys["disk.days_to_history_stop"], "integer|null");
    let nullable: Vec<&String> = keys
        .iter()
        .filter(|(_, t)| t.contains("null"))
        .map(|(k, _)| k)
        .collect();
    assert_eq!(nullable, ["disk.days_to_history_stop"]);
}
