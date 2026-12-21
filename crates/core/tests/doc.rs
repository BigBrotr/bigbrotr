//! Property: each document type of `core::doc` is the document of docs/spec/api.md: the example of api.md, copied to
//! `tests/golden/<name>-1.json`, reads into the type and is written back with the same keys, values and key order,
//! and it is valid under the schema that schemars generates from the type; `format` is the first key; the presence
//! counts add up; a value with no source is `null`.
//! Source of truth: the examples in the text of the specification (the golden files, and the examples read from
//! api.md and cli.md here), and JSON Schema 2020-12 as `validate` below implements it, independent of schemars.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;
use std::time::Duration;

use bigbrotr_core::doc::{
    CheckItem, CheckStatus, CheckType, ChecksDoc, CountError, DOCUMENTS, EventDoc, Limited,
    LimitedRounds, Pace, PaceFields, Phases, Presence, PresenceCounts, ProblemDoc, RelayDoc,
    RelaysDoc, SessionsDoc, Sighting, SightingsDoc, StatusDoc, StoppedByCause, UnknownByReason,
    WriteRelayCounts, WriteRelays, keys,
};
use bigbrotr_core::refusal::SPREAD_PERMILLE;
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::retry;
use serde::de::{DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

fn golden_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn golden(name: &str) -> String {
    let path = golden_dir().join(format!("{name}-1.json"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// A JSON value that keeps the order of the keys of each object, so two texts compare key order too.
#[derive(Debug, PartialEq)]
enum Ordered {
    Leaf(Value),
    Array(Vec<Ordered>),
    Object(Vec<(String, Ordered)>),
}

impl<'de> Deserialize<'de> for Ordered {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Ordered, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Ordered;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("JSON")
            }
            fn visit_bool<E>(self, v: bool) -> Result<Ordered, E> {
                Ok(Ordered::Leaf(v.into()))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Ordered, E> {
                Ok(Ordered::Leaf(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Ordered, E> {
                Ok(Ordered::Leaf(v.into()))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Ordered, E> {
                Ok(Ordered::Leaf(v.into()))
            }
            fn visit_str<E>(self, v: &str) -> Result<Ordered, E> {
                Ok(Ordered::Leaf(v.into()))
            }
            fn visit_unit<E>(self) -> Result<Ordered, E> {
                Ok(Ordered::Leaf(Value::Null))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Ordered, A::Error> {
                let mut out = Vec::new();
                while let Some(v) = seq.next_element()? {
                    out.push(v);
                }
                Ok(Ordered::Array(out))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Ordered, A::Error> {
                let mut out = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    out.push(entry);
                }
                Ok(Ordered::Object(out))
            }
        }
        d.deserialize_any(V)
    }
}

/// The text read into `T` and written back.
fn through<T: DeserializeOwned + Serialize>(text: &str) -> Result<String, serde_json::Error> {
    serde_json::to_string(&serde_json::from_str::<T>(text)?)
}

/// The text of a document read into the type of `name` and written back.
fn round_trip(name: &str, text: &str) -> Result<String, serde_json::Error> {
    match name {
        "status" => through::<StatusDoc>(text),
        "event" => through::<EventDoc>(text),
        "sightings" => through::<SightingsDoc>(text),
        "relays" => through::<RelaysDoc>(text),
        "relay" => through::<RelayDoc>(text),
        "sessions" => through::<SessionsDoc>(text),
        "checks" => through::<ChecksDoc>(text),
        "problem" => through::<ProblemDoc>(text),
        other => panic!("{other}: a document of core::doc with no round trip in this test"),
    }
}

/// The errors of `value` under `schema` (JSON Schema 2020-12, the keywords that a generated schema uses). A keyword
/// outside that set is an error too, so no schema passes by a keyword this check does not read.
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
            "prefixItems" | "minItems" | "maxItems" => {
                let Some(items) = value.as_array() else {
                    continue;
                };
                match word.as_str() {
                    "prefixItems" => {
                        for (i, (sub, v)) in arg.as_array().unwrap().iter().zip(items).enumerate() {
                            validate(root, sub, v, &format!("{at}[{i}]"), errors);
                        }
                    }
                    "minItems" if items.len() < usize::try_from(arg.as_u64().unwrap()).unwrap() => {
                        errors.push(format!("{at}: fewer than {arg} items"));
                    }
                    "maxItems" if items.len() > usize::try_from(arg.as_u64().unwrap()).unwrap() => {
                        errors.push(format!("{at}: more than {arg} items"));
                    }
                    _ => {}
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
                let fits = if word == "anyOf" {
                    passing >= 1
                } else {
                    passing == 1
                };
                if !fits {
                    errors.push(format!("{at}: {passing} branches of {word} fit {value}"));
                }
            }
            "allOf" => {
                for sub in arg.as_array().unwrap() {
                    validate(root, sub, value, at, errors);
                }
            }
            "not" => {
                let mut e = Vec::new();
                validate(root, arg, value, at, &mut e);
                if e.is_empty() {
                    errors.push(format!("{at}: {value} fits the schema under not"));
                }
            }
            "minimum" | "maximum" => {
                if let (Some(v), Some(bound)) = (value.as_f64(), arg.as_f64()) {
                    let fits = if word == "minimum" {
                        v >= bound
                    } else {
                        v <= bound
                    };
                    if !fits {
                        errors.push(format!("{at}: {value} is past the {word} {arg}"));
                    }
                }
            }
            "format" => {
                if let Some(n) = value.as_number() {
                    let fits = match arg.as_str().unwrap() {
                        "uint8" => n.as_u64().is_some_and(|v| u8::try_from(v).is_ok()),
                        "uint16" => n.as_u64().is_some_and(|v| u16::try_from(v).is_ok()),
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

fn schema_errors(name: &str, value: &Value) -> Vec<String> {
    let doc = DOCUMENTS.iter().find(|d| d.name == name).unwrap();
    let schema = (doc.schema)().to_value();
    let mut errors = Vec::new();
    validate(&schema, &schema, value, name, &mut errors);
    errors
}

#[test]
fn examples_match_schemas() {
    let names: BTreeSet<&str> = DOCUMENTS.iter().map(|d| d.name).collect();
    let files: BTreeSet<String> = std::fs::read_dir(golden_dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    let wanted: BTreeSet<String> = names.iter().map(|n| format!("{n}-1.json")).collect();
    assert_eq!(files, wanted, "one golden file per document of core::doc");

    for name in &names {
        let text = golden(name);
        let back = round_trip(name, &text).unwrap_or_else(|e| panic!("{name}: {e}"));
        let golden_ordered: Ordered = serde_json::from_str(&text).unwrap();
        let back_ordered: Ordered = serde_json::from_str(&back).unwrap();
        assert_eq!(
            back_ordered, golden_ordered,
            "{name}: keys, values and order"
        );

        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(schema_errors(name, &value), Vec::<String>::new(), "{name}");
    }

    // The check finds a wrong value, a wrong type, a missing key and a value outside an enum.
    let mut bad: Value = serde_json::from_str(&golden("event")).unwrap();
    bad["event"]["kind"] = json!(70_000);
    bad["level"] = json!("partial");
    bad["presence"]["relays"] = json!("1482");
    bad.as_object_mut().unwrap().remove("ins");
    let found = schema_errors("event", &bad);
    for at in [
        "event.event.kind",
        "event.level",
        "event.presence:",
        "no key \"ins\"",
    ] {
        assert!(found.iter().any(|e| e.contains(at)), "{at}: {found:#?}");
    }
    // A key order other than api.md's is a difference.
    let swapped = text_with_swapped_keys(&golden("event"));
    assert_ne!(
        serde_json::from_str::<Ordered>(&swapped).unwrap(),
        serde_json::from_str::<Ordered>(&golden("event")).unwrap()
    );
}

/// The golden event with its keys `level` and `verified` in the other order.
fn text_with_swapped_keys(text: &str) -> String {
    let ordered: Ordered = serde_json::from_str(text).unwrap();
    let Ordered::Object(entries) = ordered else {
        panic!("not an object")
    };
    let value: Value = serde_json::from_str(text).unwrap();
    let mut names: Vec<String> = entries.into_iter().map(|(k, _)| k).collect();
    let i = names.iter().position(|k| k == "level").unwrap();
    names.swap(i, i + 1);
    let mut out = String::from("{");
    for (n, key) in names.iter().enumerate() {
        if n > 0 {
            out.push(',');
        }
        out.push_str(&format!("{}:{}", json!(key), value[key]));
    }
    out.push('}');
    out
}

#[test]
fn format_is_first_key() {
    for doc in DOCUMENTS {
        let format = format!("bigbrotr.{}/{}", doc.name, doc.major);
        let text = round_trip(doc.name, &golden(doc.name)).unwrap();
        assert!(
            text.starts_with(&format!("{{\"format\":\"{format}\",")),
            "{}: {text}",
            doc.name
        );

        let schema = (doc.schema)().to_value();
        assert_eq!(schema["required"][0], "format", "{}", doc.name);
        let pointer = schema["properties"]["format"]["$ref"].as_str().unwrap();
        let def = schema.pointer(pointer.strip_prefix('#').unwrap()).unwrap();
        assert_eq!(def["enum"], json!([format]), "{}", doc.name);

        // No other string reads as the document.
        let mut other: Value = serde_json::from_str(&golden(doc.name)).unwrap();
        other["format"] = json!(format!("bigbrotr.{}/{}", doc.name, doc.major + 1));
        assert!(
            round_trip(doc.name, &other.to_string()).is_err(),
            "{}",
            doc.name
        );
    }
    let mut names: Vec<&str> = DOCUMENTS.iter().map(|d| d.name).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), DOCUMENTS.len(), "one entry per name");
}

fn counts() -> PresenceCounts {
    PresenceCounts {
        relays: 10,
        served: 4,
        announced: 1,
        absent: 3,
        stopped: Some(1),
        unknown: 2,
        stopped_by_cause: Some(StoppedByCause {
            retention: 0,
            superseded: 0,
            deleted: 0,
            expired: 0,
            not_classifiable: 0,
            unexplained: 1,
        }),
        unknown_by_reason: UnknownByReason {
            not_asked: 1,
            refused: 1,
            not_provable: 0,
            restricted_kind: 0,
            removed: 0,
        },
    }
}

#[test]
fn presence_counts_add_up() {
    let good = Presence::try_from(counts()).unwrap();
    assert_eq!(
        good.served + good.announced + good.absent + good.unknown,
        good.relays
    );

    let mut words = counts();
    words.served += 1;
    assert_eq!(
        Presence::try_from(words),
        Err(CountError::Sum {
            parts: "the four words",
            total: "relays",
            want: 10,
            sum: 11
        })
    );
    let mut reasons = counts();
    reasons.unknown_by_reason.not_provable = 1;
    assert!(matches!(
        Presence::try_from(reasons),
        Err(CountError::Sum {
            parts: "unknown_by_reason",
            total: "unknown",
            want: 2,
            sum: 3
        })
    ));
    let mut causes = counts();
    causes.stopped = Some(2);
    assert!(matches!(
        Presence::try_from(causes),
        Err(CountError::Sum {
            parts: "stopped_by_cause",
            total: "stopped",
            ..
        })
    ));
    let mut one_null = counts();
    one_null.stopped_by_cause = None;
    assert_eq!(Presence::try_from(one_null), Err(CountError::OneNull));
    let mut both_null = counts();
    both_null.stopped = None;
    both_null.stopped_by_cause = None;
    assert!(Presence::try_from(both_null).is_ok());
    // A sum past u64 never equals the total.
    let mut huge = counts();
    huge.served = u64::MAX;
    assert!(Presence::try_from(huge).is_err());

    let write = WriteRelayCounts {
        relay_list: "5c1e".into(),
        list_created_at: 1_790_812_911,
        declared: 4,
        served: 3,
        announced: 0,
        absent: 1,
        unknown: 1,
    };
    assert!(WriteRelays::try_from(write).is_err());

    // A document whose counts do not add up is refused when it is read, as when it is built.
    let event: Value = serde_json::from_str(&golden("event")).unwrap();
    for (path, value) in [
        ("/presence/served", 25),
        ("/presence/unknown_by_reason/refused", 15),
        ("/presence/stopped_by_cause/unexplained", 2),
        ("/write_relays/absent", 2),
    ] {
        let mut bad = event.clone();
        *bad.pointer_mut(path).unwrap() = json!(value);
        let err = round_trip("event", &bad.to_string()).unwrap_err();
        assert!(err.to_string().contains("add up"), "{path}: {err}");
    }
    let sightings: Value = serde_json::from_str(&golden("sightings")).unwrap();
    let mut bad = sightings.clone();
    bad["presence"]["absent"] = json!(1203);
    assert!(round_trip("sightings", &bad.to_string()).is_err());
}

/// The values whose source comes in a later stage (the Design of issue #552), and the values that `status` did not read
/// (#1547, docs/spec/api.md#res-status): set to `null` in a golden document, each is read and written as `null`, never
/// `0` and never absent.
#[test]
fn value_without_source_is_null() {
    let cases: [(&str, &[&str]); 5] = [
        (
            "status",
            &[
                "/setup",
                "/config_hash",
                "/config_applied",
                "/generated_current",
                "/schema/clickhouse",
                "/schema/postgres",
                "/roles/collect/governor/credit_ratio",
                "/roles/collect/governor/parts_max",
                "/roles/collect/governor/merge_pool_ratio",
                "/roles/collect/governor/delayed_inserts",
                "/lag/admit_s",
                "/lag/epoch_s",
                "/lag/chain_s",
                "/lag/derived_s",
                "/lag/live_p95_s",
                "/memory/collect/used_bytes",
                "/memory/clickhouse/used_bytes",
                "/memory/postgres/used_bytes",
                "/backup",
                "/notify",
                "/heartbeat",
                "/alerts",
                "/warnings",
            ],
        ),
        (
            "event",
            &[
                "/marks/deleted",
                "/marks/expired",
                "/marks/vanished",
                "/references",
                "/presence/stopped",
                "/presence/stopped_by_cause",
            ],
        ),
        (
            "sightings",
            &["/presence/stopped", "/presence/stopped_by_cause"],
        ),
        (
            "relays",
            &[
                "/items/0/software",
                "/items/0/version",
                "/items/0/declared_nips",
                "/items/0/country",
                "/items/0/events_30d",
                "/items/0/seen_only_here",
                "/items/0/removals",
                "/items/0/reach",
            ],
        ),
        (
            "relay",
            &[
                "/collection",
                "/health_days",
                "/latest/nip11",
                "/latest/ssl",
                "/latest/dns",
                "/latest/http",
            ],
        ),
    ];
    for (name, paths) in cases {
        let mut doc: Value = serde_json::from_str(&golden(name)).unwrap();
        for path in paths {
            *doc.pointer_mut(path).unwrap() = Value::Null;
        }
        let back: Value =
            serde_json::from_str(&round_trip(name, &doc.to_string()).unwrap()).unwrap();
        for path in paths {
            let (parent, key) = path.rsplit_once('/').unwrap();
            let object = back.pointer(parent).unwrap().as_object().unwrap();
            assert_eq!(object.get(key), Some(&Value::Null), "{name}{path}");
        }
        assert_eq!(schema_errors(name, &back), Vec::<String>::new(), "{name}");
    }
    // `memory` always has its three services: one that is absent is refused, by the type and by the schema.
    let mut status: Value = serde_json::from_str(&golden("status")).unwrap();
    status["memory"]
        .as_object_mut()
        .unwrap()
        .remove("clickhouse");
    assert!(round_trip("status", &status.to_string()).is_err());
    assert!(!schema_errors("status", &status).is_empty());
    // The key of a value not read stays: the schema refuses a status document without it.
    for path in [
        "/alerts",
        "/config_hash",
        "/lag/chain_s",
        "/roles/collect/governor/parts_max",
        "/memory/collect/used_bytes",
    ] {
        let (parent, key) = path.rsplit_once('/').unwrap();
        let mut without: Value = serde_json::from_str(&golden("status")).unwrap();
        let object = if parent.is_empty() {
            without.as_object_mut()
        } else {
            without.pointer_mut(parent).and_then(Value::as_object_mut)
        };
        object.unwrap().remove(key);
        assert!(!schema_errors("status", &without).is_empty(), "{path}");
    }
    // A `null` that no stage fills is never read as a value: `latest.net` holds nothing but `null`.
    let mut relay: Value = serde_json::from_str(&golden("relay")).unwrap();
    relay["latest"]["net"] = json!({ "asn": 24940 });
    assert!(round_trip("relay", &relay.to_string()).is_err());
    assert!(!schema_errors("relay", &relay).is_empty());

    // On the CLI a problem has no `request_id`, and a type's fields only in a problem of that type.
    let cli = ProblemDoc::new(
        "not-found",
        "No such event".into(),
        404,
        "id 9d2d… is not stored".into(),
        Vec::new(),
    );
    let value = serde_json::to_value(&cli).unwrap();
    let keys: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        BTreeSet::from_iter(keys),
        BTreeSet::from(["format", "type", "title", "status", "detail", "fix"])
    );
    assert_eq!(schema_errors("problem", &value), Vec::<String>::new());
}

/// The items of the sightings page for the words `absent` and `unknown`: the `jq -c '.items[]'` lines of
/// api.md#res-sightings.
#[test]
fn sighting_items_of_every_word() {
    let text = spec("api.md");
    let section = &text[text.find("<a id=\"res-sightings\"></a>").unwrap()..];
    let section = &section[..section.find("<a id=\"res-events\"></a>").unwrap()];
    let lines: Vec<&str> = section
        .lines()
        .filter(|l| l.starts_with("{\"relay\":"))
        .collect();
    assert_eq!(lines.len(), 3, "two absent items and one unknown item");
    let schema = (DOCUMENTS
        .iter()
        .find(|d| d.name == "sightings")
        .unwrap()
        .schema)()
    .to_value();
    let mut words = BTreeSet::new();
    for line in lines {
        let item: Sighting = serde_json::from_str(line).unwrap_or_else(|e| panic!("{line}: {e}"));
        let back = serde_json::to_string(&item).unwrap();
        assert_eq!(
            serde_json::from_str::<Ordered>(&back).unwrap(),
            serde_json::from_str::<Ordered>(line).unwrap()
        );
        let value: Value = serde_json::from_str(line).unwrap();
        let mut errors = Vec::new();
        validate(
            &schema,
            &schema["$defs"]["Sighting"],
            &value,
            "item",
            &mut errors,
        );
        assert_eq!(errors, Vec::<String>::new(), "{line}");
        words.insert(value["presence"].as_str().unwrap().to_owned());
    }
    assert_eq!(words, BTreeSet::from(["absent".into(), "unknown".into()]));
}

fn spec(name: &str) -> String {
    let path = format!("{}/../../docs/spec/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The JSON document that follows `command` in the code block of `anchor`.
fn example(file: &str, anchor: &str, command: &str) -> String {
    let text = spec(file);
    let section = &text[text.find(&format!("<a id=\"{anchor}\"></a>")).unwrap()..];
    let start = section.find(command).unwrap() + command.len();
    let body = &section[start..];
    body[body.find('\n').unwrap()..body.find("\n```").unwrap()].to_owned()
}

/// `bigbrotr status --json` of cli.md#status is the same document as the api.md example: it reads and writes back
/// unchanged, a role that does not run and an engine with no reading absent.
#[test]
fn status_of_cli_md() {
    let text = example("cli.md", "status", "$ ./bigbrotr status --json");
    let back = round_trip("status", &text).unwrap();
    assert_eq!(
        serde_json::from_str::<Ordered>(&back).unwrap(),
        serde_json::from_str::<Ordered>(&text).unwrap()
    );
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(schema_errors("status", &value), Vec::<String>::new());
    assert!(value["roles"].get("serve").is_none());
    assert_eq!(value["alerts"][0]["name"], "BackupLate");
}

/// Every key of `bigbrotr.status/1` at v0.2, objects and their keys; `[]` stands for the items of an array. The
/// committed schema keeps each with its type (docs/spec/code.md#migrations); a value that `status` may not read takes
/// `null` too (the `DECISIONS.md` row of "not read", docs/spec/api.md#res-status).
const V02: &[(&str, &str)] = &[
    ("format", "string"),
    ("bigbrotr", "string"),
    ("as_of_ms", "integer"),
    ("config_hash", "null|string"),
    ("schema", "object"),
    ("schema.clickhouse", "integer|null"),
    ("schema.postgres", "integer|null"),
    ("roles", "object"),
    ("roles.collect", "object"),
    ("roles.collect.state", "string"),
    ("roles.collect.since_ms", "integer"),
    ("roles.collect.heartbeat_age_s", "integer"),
    ("roles.collect.relays", "object"),
    ("roles.collect.relays.live", "integer"),
    ("roles.collect.relays.beyond_live_budget", "integer"),
    ("roles.collect.relays.connecting", "integer"),
    ("roles.collect.relays.backoff", "integer"),
    ("roles.collect.relays.paused", "integer"),
    ("roles.collect.relays.refusing", "integer"),
    ("roles.collect.relays.history", "integer"),
    ("roles.collect.relays.history_done", "integer"),
    ("roles.collect.ingest", "object"),
    ("roles.collect.ingest.events_per_s", "number"),
    ("roles.collect.ingest.copies_per_s", "number"),
    ("roles.collect.ingest.dedupe_hit_ratio", "number"),
    ("roles.collect.ingest.repeated_bodies_ratio", "number"),
    ("roles.collect.governor", "object"),
    ("roles.collect.governor.credit_ratio", "null|number"),
    ("roles.collect.governor.parts_max", "integer|null"),
    ("roles.collect.governor.merge_pool_ratio", "null|number"),
    ("roles.collect.governor.wanted", "integer"),
    ("roles.collect.governor.delayed_inserts", "integer|null"),
    ("lag", "object"),
    ("lag.admit_s", "null|number"),
    ("lag.epoch_s", "null|number"),
    ("lag.chain_s", "null|number"),
    ("lag.derived_s", "null|number"),
    ("lag.live_p95_s", "null|number"),
    ("disk", "object"),
    ("disk.used_bytes", "integer"),
    ("disk.free_bytes", "integer"),
    ("disk.refuse_bytes", "integer"),
    ("disk.collection_stop_bytes", "integer"),
    ("disk.history_stop_bytes", "integer"),
    ("disk.days_to_history_stop", "integer|null"),
    ("memory", "object"),
    ("memory.collect", "object"),
    ("memory.collect.used_bytes", "integer|null"),
    ("memory.collect.limit_bytes", "integer"),
    ("alerts", "array|null"),
    ("alerts[]", "object"),
    ("alerts[].name", "string"),
    ("alerts[].since_ms", "integer"),
    ("alerts[].value", "string"),
    ("alerts[].fix", "array"),
    ("alerts[].fix[]", "string"),
    ("alerts[].doc", "string"),
    ("warnings", "array|null"),
    ("warnings[]", "object"),
    ("warnings[].name", "string"),
    ("warnings[].since_ms", "integer"),
    ("warnings[].value", "string"),
    ("warnings[].fix", "array"),
    ("warnings[].fix[]", "string"),
    ("warnings[].doc", "string"),
];

#[test]
fn status_keeps_the_keys_of_v02() {
    let path = format!("{}/schemas/status-1.json", env!("CARGO_MANIFEST_DIR"));
    let schema: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let keys = keys(&schema);
    for (key, ty) in V02 {
        assert_eq!(keys.get(*key).map(String::as_str), Some(*ty), "{key}");
    }
    // The keys of v0.3 joined them.
    for key in [
        "verdict.state",
        "setup[].id",
        "config_applied",
        "generated_current",
        "roles.collect.bottleneck",
        "roles.census.relays.addresses_cdn",
        "roles.serve.access",
        "roles.maintain.next[].job",
        "roles.maintain.text_index",
        "roles.maintain.rank",
        "memory.clickhouse.used_bytes",
        "backup.verify.cycle_done",
        "notify.on",
        "heartbeat.last_error",
    ] {
        assert!(keys.contains_key(key), "{key}");
    }
}

/// The first line of the section `anchor` of a spec file that starts with `prefix`.
fn spec_line(file: &str, anchor: &str, prefix: &str) -> String {
    let text = spec(file);
    let section = &text[text
        .find(&format!("<a id=\"{anchor}\"></a>"))
        .unwrap_or_else(|| panic!("{file}#{anchor}"))..];
    section
        .lines()
        .find(|l| l.starts_with(prefix))
        .unwrap_or_else(|| panic!("{file}#{anchor}: no line {prefix:?}"))
        .to_owned()
}

/// The numbers of a line of text, in order.
fn numbers(line: &str) -> Vec<u64> {
    line.split(|c: char| !c.is_ascii_digit())
        .filter(|w| !w.is_empty())
        .map(|w| w.parse().unwrap())
        .collect()
}

/// The text between `after` and the next `until` in `line`.
fn between<'a>(line: &'a str, after: &str, until: &str) -> &'a str {
    let rest = &line[line
        .find(after)
        .unwrap_or_else(|| panic!("{after:?} in {line}"))
        + after.len()..];
    &rest[..rest.find(until).unwrap_or(rest.len())]
}

/// The golden relay after `edit`, checked by its schema, read into `RelayDoc` and written back unchanged; `Err` names
/// the schema errors or why the type refused it.
fn relay_with(edit: impl FnOnce(&mut Value)) -> Result<RelayDoc, String> {
    let mut doc: Value = serde_json::from_str(&golden("relay")).unwrap();
    edit(&mut doc);
    let errors = schema_errors("relay", &doc);
    if !errors.is_empty() {
        return Err(format!("schema: {errors:?}"));
    }
    let typed: RelayDoc = serde_json::from_value(doc.clone()).map_err(|e| e.to_string())?;
    let back = serde_json::to_value(&typed).unwrap();
    assert_eq!(back, doc, "written back as read");
    Ok(typed)
}

// Property: every fact that the `limited` and `pace` lines of docs/spec/census.md#reading print, and the target that
// the alias view of docs/spec/cli.md#relay prints, is a field of `bigbrotr.relay/1` that reads and writes back
// unchanged and is valid under its schema: so the render prints those lines from the document alone (#1722).
// Source of truth: the lines of the specification, parsed here; the document is built from what the parse found.
#[test]
fn relay_lines_are_fields() {
    // limited   12 rounds in 24 h: new connections fail while … (HTTP 503 without Retry-After)
    let line = spec_line("census.md", "reading", "limited ");
    let n = numbers(&line);
    let (count, hours, status) = (n[0], n[1], u16::try_from(n[2]).unwrap());
    assert!(
        line.contains(&format!("(HTTP {status} without Retry-After)")),
        "{line}"
    );
    let doc = relay_with(|d| {
        d["limited"] = json!({ "window": format!("{hours}h"), "count": count,
            "answer": { "reason": "http", "http_status": status, "retry_after": null } });
    })
    .unwrap();
    let answer = doc.limited.answer.as_ref().unwrap();
    assert_eq!(
        (doc.limited.window.as_str(), doc.limited.count),
        ("24h", 12)
    );
    assert_eq!(
        (
            answer.reason,
            answer.http_status,
            answer.retry_after.as_deref()
        ),
        (CheckReason::Http, Some(503), None)
    );

    // pace      checked every 60 min, not 30: host relay.example.com has 40 active relays (host ceiling 60 new …)
    let line = spec_line("census.md", "reading", "pace ");
    let n = numbers(&line);
    let host = between(&line, ": host ", " has ");
    let doc = relay_with(|d| {
        d["pace"] = json!({ "interval_s": n[0] * 60, "base_interval_s": n[1] * 60, "stretched": true,
            "host": host, "host_active_relays": n[2], "host_ceiling_per_h": n[3] });
    })
    .unwrap();
    let pace = doc.pace.unwrap();
    assert_eq!(
        (pace.interval_s, pace.base_interval_s, pace.stretched),
        (3600, 1800, true)
    );
    assert_eq!(
        (
            pace.host.as_str(),
            pace.host_active_relays,
            pace.host_ceiling_per_h
        ),
        ("relay.example.com", 40, 60)
    );

    // An alias: its address, `state` alias, its target, and no pace: the census does not measure it.
    let head = spec_line("cli.md", "relay", "wss://relay.example.com/inbox · ");
    let target = between(&head, "state alias of ", "\n");
    let under = spec_line("cli.md", "relay", "no measurements: ");
    assert_eq!(between(&under, "count under ", "\n"), target, "one target");
    let doc = relay_with(|d| {
        d["url"] = json!(head.split(" · ").next().unwrap());
        d["state"] = json!("alias");
        d["alias_of"] = json!(target);
        d["pace"] = Value::Null;
        d["live"] = Value::Null;
    })
    .unwrap();
    assert_eq!(doc.alias_of.as_deref(), Some("wss://relay.example.com"));
    assert!(doc.pace.is_none());
}

// Property: the facts of one line agree, as one read of the store gives them; a document whose parts come from two
// reads (a count of one instant and the answer of another, an interval stretched after `stretched` was read) is
// refused when it is read, as when it is built. Source of truth: docs/spec/census.md#pace (the host ceiling only
// lengthens the interval, `stretched` says it did) and docs/spec/api.md#res-relay (`answer` null with `count` 0).
#[test]
fn line_facts_from_two_reads_are_refused() {
    let answer = json!({ "reason": "timeout", "http_status": null, "retry_after": null });
    for (count, answer, good) in [
        (0, Value::Null, true),
        (3, answer.clone(), true),
        (0, answer.clone(), false),
        (3, Value::Null, false),
    ] {
        let read = relay_with(|d| {
            d["limited"] = json!({ "window": "24h", "count": count, "answer": answer });
        });
        assert_eq!(
            read.is_ok(),
            good,
            "count {count}, answer {answer}: {:?}",
            read.err()
        );
        let built = Limited::try_from(LimitedRounds {
            window: "24h".into(),
            count,
            answer: serde_json::from_value(answer.clone()).unwrap(),
        });
        assert_eq!(built.is_ok(), good, "built: count {count}");
    }
    // The base is the interval that census.md#cadence gives the relay; a relay checked once a day by that table is
    // not stretched.
    for (interval, base, stretched, good) in [
        (1800, 1800, false, true),
        (3600, 1800, true, true),
        // dormant, or active and up while it refuses with HTTP 403 for 7 days: once a day
        (86_400, 86_400, false, true),
        (1800, 1800, true, false),
        (3600, 1800, false, false),
        (900, 1800, false, false),
        (900, 1800, true, false),
    ] {
        let fields = PaceFields {
            interval_s: interval,
            base_interval_s: base,
            stretched,
            host: "relay.example.com".into(),
            host_active_relays: 40,
            host_ceiling_per_h: 60,
        };
        let read = relay_with(|d| d["pace"] = serde_json::to_value(&fields).unwrap());
        assert_eq!(read.is_ok(), good, "{fields:?}: {:?}", read.err());
        let built = Pace::try_from(fields.clone());
        assert_eq!(built.is_ok(), good, "built: {fields:?}");
        if let Err(e) = built {
            assert!(e.to_string().starts_with("pace: "), "{e}");
        }
    }
}

// Property: the `pace` of a `down` relay that collect reads, the larger of 900 and the nominal wait after its last
// failed connection (the run counted over both roles), reads as a document, and the stale rule (3 × `pace.interval_s`
// from the `at` of the last stored check, docs/spec/api.md#conventions) is not passed before the row of the next
// connection is stored: at every step of a run, the 2 s steps and the changes at 1 h and 24 h too, and when collect
// begins to read a relay that the census's ladder holds.
// Source of truth: the ladder of docs/spec/collect.md#backoff, walked from the first failure with
// `core::retry::failure` (tests/retry.rs checks it against the table); the times of the connections at its two
// changes, worked out by hand: 2 + 4 + … + 512 = 1,022; + 3 × 900 = 3,722; + 22 × 3600 = 82,922; + 3600 = 86,522; the
// open timeouts and the registry read of collect, parsed from docs/spec/collect.md.
#[test]
fn a_down_relay_that_collect_reads_has_a_pace() {
    // Connection limits: open timeout 10 s on clearnet, 30 s on Tor. …
    let limits = numbers(&spec_line(
        "collect.md",
        "dial-guard",
        "Connection limits: ",
    ));
    let open_timeouts_ms = [limits[0] * 1000, limits[1] * 1000];
    // collect reads the registry every 30 s (start value). …
    let registry_read_ms = numbers(&spec_line(
        "collect.md",
        "relays",
        "collect reads the registry every ",
    ))[0]
        * 1000;
    assert_eq!(
        (open_timeouts_ms, registry_read_ms),
        ([10_000, 30_000], 30_000)
    );

    let wait_ms = |failures: usize, since_first_s: u64, spread: i32| {
        let failures = u32::try_from(failures).unwrap();
        let wait = retry::failure(failures, Duration::from_secs(since_first_s), spread);
        u64::try_from(wait.as_millis()).unwrap()
    };
    let pace_s = |failures: usize, since_first_s: u64| {
        (wait_ms(failures, since_first_s, 0) / 1000).max(retry::FIRST_HOUR_MAX_S)
    };
    // The document of the relay with this pace; the time after which the stale rule calls its last check old.
    let stale_after_ms = |pace_s: u64| {
        let doc = relay_with(|d| {
            d["health"] = json!("down");
            d["pace"]["interval_s"] = json!(pace_s);
            d["pace"]["base_interval_s"] = json!(pace_s);
        })
        .unwrap_or_else(|e| panic!("pace {pace_s}: {e}"));
        assert!(doc.collected, "collect reads it");
        let pace = doc.pace.unwrap();
        assert!(!pace.stretched, "the ladder has no stretch");
        3 * 1000 * u64::from(pace.interval_s)
    };
    // From the `at` of a failed connection to the stored row of the next one: its own open timeout, the wait with the
    // most spread, the open timeout of the next.
    let next_row_ms = |timeout_ms: u64, failures: usize, since_first_s: u64| {
        timeout_ms + wait_ms(failures, since_first_s, SPREAD_PERMILLE) + timeout_ms
    };

    // One run of failures: (seconds from its first failed connection to this one, the nominal wait after it).
    let mut run: Vec<(u64, u64)> = vec![];
    let mut since_first_s = 0;
    while since_first_s <= 86_522 {
        let nominal_s = wait_ms(run.len() + 1, since_first_s, 0) / 1000;
        run.push((since_first_s, nominal_s));
        since_first_s += nominal_s;
    }
    assert_eq!(run[0], (0, 2));
    assert_eq!(run[12], (3_722, 3_600), "the connection that passes 1 h");
    assert_eq!(run[34], (82_922, 3_600));
    assert_eq!(run[35], (86_522, 21_600), "the connection that passes 24 h");
    assert_eq!(
        [0, 12, 35].map(|i| pace_s(i + 1, run[i].0)),
        [900, 3_600, 21_600]
    );
    for (i, &(since_first_s, _)) in run.iter().enumerate() {
        let stale = stale_after_ms(pace_s(i + 1, since_first_s));
        for timeout_ms in open_timeouts_ms {
            let next = next_row_ms(timeout_ms, i + 1, since_first_s);
            assert!(stale > next, "at {since_first_s} s: {stale} ms, {next} ms");
        }
    }
    // The wait that ended at a connection is not the value: where the ladder changes, 3 × it ends before the earliest
    // next connection. The bare wait of a short step is not the value: 3 × 2 s ends before the next row is stored.
    for change in [12, 35] {
        let earliest_next = wait_ms(change + 1, run[change].0, -SPREAD_PERMILLE);
        assert!(3 * 1000 * run[change - 1].1 < earliest_next, "at {change}");
    }
    assert!(3 * 1000 * run[0].1 < next_row_ms(open_timeouts_ms[0], 1, 0));

    // collect begins to read a relay that the census took to `down`: after 3 failed checks in 48 min, or with the
    // census's ladder at 6 h. The run goes on over the rows of both roles; collect's own ladder starts at 2 s.
    for (census_failures, census_since_s) in [(3, 2_880), (36, 86_522)] {
        let stale = stale_after_ms(pace_s(census_failures, census_since_s));
        // Before collect's first row: the census's wait was not over, collect reads the registry, then dials.
        let census_wait_ms = wait_ms(census_failures, census_since_s, SPREAD_PERMILLE);
        for timeout_ms in open_timeouts_ms {
            let first_row = census_wait_ms + registry_read_ms + timeout_ms;
            assert!(
                stale > first_row,
                "{census_failures} census checks: {first_row} ms"
            );
        }
        let mut own_since_s = 0;
        for own_failures in 1..=40 {
            let stale = stale_after_ms(pace_s(
                census_failures + own_failures,
                census_since_s + own_since_s,
            ));
            for timeout_ms in open_timeouts_ms {
                let next = next_row_ms(timeout_ms, own_failures, own_since_s);
                assert!(
                    stale > next,
                    "collect failure {own_failures}: {stale} ms, {next} ms"
                );
            }
            own_since_s += wait_ms(own_failures, own_since_s, 0) / 1000;
        }
    }
}

// Property: an answer that no `limited` round can have is refused, and a stranger's text in a kept header, a host or
// an alias target is kept byte for byte: the document never rewrites a fact (the render makes it inert,
// docs/spec/security.md#output). Source of truth: docs/spec/census.md#check-result (`http_status` with the reason
// `http`, the kept headers of an HTTP answer, the closed reason list) and #health-evidence (`blocked-address` is
// never `limited`).
#[test]
fn hostile_limited_answers() {
    let hostile = "\u{1b}[2J\u{1b}]0;owned\u{7}\u{202e}gpj.exe\n\tx";
    for (answer, good) in [
        (
            json!({ "reason": "http", "http_status": 429, "retry_after": hostile }),
            true,
        ),
        (
            json!({ "reason": "rate-limited", "http_status": null, "retry_after": null }),
            true,
        ),
        (
            json!({ "reason": hostile, "http_status": null, "retry_after": null }),
            false,
        ),
        (
            json!({ "reason": "HTTP", "http_status": 503, "retry_after": null }),
            false,
        ),
        (
            json!({ "reason": "blocked-address", "http_status": null, "retry_after": null }),
            false,
        ),
        (
            json!({ "reason": "timeout", "http_status": 503, "retry_after": null }),
            false,
        ),
        (
            json!({ "reason": "http", "http_status": null, "retry_after": null }),
            false,
        ),
        (
            json!({ "reason": "timeout", "http_status": null, "retry_after": "600" }),
            false,
        ),
    ] {
        let read = relay_with(|d| {
            d["limited"] = json!({ "window": "24h", "count": 1, "answer": answer });
        });
        assert_eq!(read.is_ok(), good, "{answer}: {:?}", read.err());
    }
    let doc = relay_with(|d| {
        d["limited"] = json!({ "window": "24h", "count": 1,
            "answer": { "reason": "http", "http_status": 429, "retry_after": hostile } });
        d["pace"]["host"] = json!(hostile);
    })
    .unwrap();
    let answer = doc.limited.answer.as_ref().unwrap();
    assert_eq!(answer.retry_after.as_deref(), Some(hostile));
    assert_eq!(doc.pace.as_ref().unwrap().host, hostile);
    // An alias has no pace (api.md#res-relay).
    let alias = relay_with(|d| {
        d["state"] = json!("alias");
        d["alias_of"] = json!(hostile);
        d["pace"] = Value::Null;
    })
    .unwrap();
    assert_eq!(alias.alias_of.as_deref(), Some(hostile));
}

// Property: `bigbrotr.event/1` holds the count of stored versions of a coordinate that the address line of
// docs/spec/cli.md#event prints ("current version of 3"); the count includes the event itself, so 0 is refused by
// the type and by the schema; an addressable event stored at `meta` keeps no `d` and has no coordinate, so its count
// is `null` while a replaceable one at `meta` keeps its count (docs/spec/data.md#current-state, "Levels"). Source
// of truth: the line of cli.md#event, parsed here, and data.md#current-state.
#[test]
fn event_holds_its_versions() {
    let line = spec_line("cli.md", "event", "address ");
    let versions = numbers(between(&line, "current version of ", " "))[0];
    let event: Value = serde_json::from_str(&golden("event")).unwrap();
    assert_eq!(event["versions"], Value::Null, "kind 1 has no coordinate");
    let with = |kind: u16, level: &str, versions: Value| {
        let mut doc = event.clone();
        doc["event"]["kind"] = json!(kind);
        doc["level"] = json!(level);
        if level == "meta" {
            for key in ["content", "tags", "sig"] {
                doc["event"][key] = Value::Null;
            }
        }
        doc["versions"] = versions;
        doc
    };
    let addressable = with(30023, "full", json!(versions));
    let back = round_trip("event", &addressable.to_string()).unwrap();
    let typed: EventDoc = serde_json::from_str(&back).unwrap();
    assert_eq!(typed.versions.map(u64::from), Some(3));
    assert_eq!(schema_errors("event", &addressable), Vec::<String>::new());

    let zero = with(30023, "full", json!(0));
    assert!(round_trip("event", &zero.to_string()).is_err());
    assert!(!schema_errors("event", &zero).is_empty());

    for doc in [
        with(30023, "meta", Value::Null),
        with(10002, "meta", json!(4)),
    ] {
        let back: Value =
            serde_json::from_str(&round_trip("event", &doc.to_string()).unwrap()).unwrap();
        assert_eq!(back, doc);
        assert_eq!(schema_errors("event", &doc), Vec::<String>::new());
    }
}

/// The keys of `bigbrotr.checks/1` before the fields of the check types, with their types: the new fields only add
/// keys to them (docs/spec/code.md#migrations).
const CHECKS_BEFORE: &[(&str, &str)] = &[
    ("as_of_ms", "integer"),
    ("format", "string"),
    ("items", "array"),
    ("items[]", "object"),
    ("items[].at_ms", "integer"),
    ("items[].ms", "integer|null"),
    ("items[].reason", "string"),
    ("items[].reason_text", "string"),
    ("items[].round", "integer"),
    ("items[].status", "string"),
    ("items[].type", "string"),
    ("next", "null|string"),
    ("plan", "string"),
    ("relay", "string"),
];

/// A checks page of one item, as JSON.
fn checks_page(item: Value) -> Value {
    let mut page: Value = serde_json::from_str(&golden("checks")).unwrap();
    page["items"] = json!([item]);
    page
}

// Property: an item of the checks page carries the fields of its check type with the names of `latest.open` and
// `latest.read`, each `null` on a row of another type and never absent; a phase not reached is `null`, never 0; a
// `read` row keeps the `events` count of its row (`UInt32`), so a relay that sends more than the `limit` of 1 keeps
// its count; a value out of range or of another type is refused by the type and by the schema; a page written before
// these keys stays valid and reads them as `null`; the example of api.md is the golden document and is valid; the
// schema only adds keys.
// Source of truth: docs/spec/api.md#res-relay (the checks example and `latest` of the relay example), the column types
// of `checks` in docs/spec/data.md, and the JSON written here by hand.
#[test]
fn check_item_fields() {
    let text = example(
        "api.md",
        "res-relay",
        "$ curl -s 'http://localhost:7070/v1/relays/wss/relay.primal.net/-/checks?type=open&since=1796688000&limit=2'",
    );
    assert_eq!(
        serde_json::from_str::<Ordered>(&text).unwrap(),
        serde_json::from_str::<Ordered>(&golden("checks")).unwrap(),
        "the example of api.md is the golden document"
    );
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(schema_errors("checks", &value), Vec::<String>::new());

    // An `ok` open of a `ws://` relay: no TLS phase, an address behind a CDN.
    let open = CheckItem {
        kind: CheckType::Open,
        round: 1750,
        status: CheckStatus::Ok,
        reason: None,
        reason_text: None,
        ms: Some(42),
        family: Some("v4".into()),
        ip: Some("198.51.100.7".into()),
        cdn: Some("cloudflare".into()),
        phases_ms: Some(Phases {
            dns: Some(5),
            tcp: Some(20),
            tls: None,
            upgrade: Some(22),
        }),
        events: None,
        at_ms: 1_796_816_403_000,
    };
    let open_text = r#"{"type": "open", "round": 1750, "status": "ok", "ms": 42, "family": "v4",
        "ip": "198.51.100.7", "cdn": "cloudflare", "phases_ms": {"dns": 5, "tcp": 20, "tls": null, "upgrade": 22},
        "events": null, "at_ms": 1796816403000}"#;
    // A `read` that got its `EOSE` after one event.
    let read = CheckItem {
        kind: CheckType::Read,
        round: 1750,
        status: CheckStatus::Ok,
        reason: None,
        reason_text: None,
        ms: Some(64),
        family: None,
        ip: None,
        cdn: None,
        phases_ms: None,
        events: Some(1),
        at_ms: 1_796_816_403_000,
    };
    let read_text = r#"{"type": "read", "round": 1750, "status": "ok", "ms": 64, "family": null, "ip": null,
        "cdn": null, "phases_ms": null, "events": 1, "at_ms": 1796816403000}"#;
    let (open_json, read_json): (Value, Value) = (
        serde_json::from_str(open_text).unwrap(),
        serde_json::from_str(read_text).unwrap(),
    );
    for (item, want, want_text) in [
        (&open, &open_json, open_text),
        (&read, &read_json, read_text),
    ] {
        let text = serde_json::to_string(item).unwrap();
        assert_eq!(
            serde_json::from_str::<Ordered>(&text).unwrap(),
            serde_json::from_str::<Ordered>(want_text).unwrap(),
            "keys, values and order"
        );
        assert_eq!(&serde_json::from_str::<CheckItem>(&text).unwrap(), item);
        assert_eq!(
            schema_errors("checks", &checks_page(want.clone())),
            Vec::<String>::new()
        );
    }
    // The same fields and words as `latest.open` and `latest.read` of the relay example.
    let relay: Value = serde_json::from_str(&golden("relay")).unwrap();
    for key in ["family", "ip", "cdn", "phases_ms"] {
        assert!(relay["latest"]["open"].get(key).is_some(), "{key}");
    }
    let phases: BTreeSet<&String> = relay["latest"]["open"]["phases_ms"]
        .as_object()
        .unwrap()
        .keys()
        .collect();
    assert_eq!(
        phases,
        open_json["phases_ms"].as_object().unwrap().keys().collect()
    );
    assert!(relay["latest"]["read"].get("events").is_some());

    // A relay that floods the `limit` of 1: the row keeps its count, up to the largest `UInt32`.
    let mut flood = read_json.clone();
    flood["events"] = json!(u32::MAX);
    let back: Value = serde_json::from_str(
        &round_trip("checks", &checks_page(flood.clone()).to_string()).unwrap(),
    )
    .unwrap();
    assert_eq!(back["items"][0], flood);
    assert_eq!(
        schema_errors("checks", &checks_page(flood)),
        Vec::<String>::new()
    );

    // Out of range or of another type: refused by the type and by the schema.
    for (key, bad) in [
        ("/events", json!(u64::from(u32::MAX) + 1)),
        ("/events", json!(-1)),
        ("/phases_ms/tcp", json!(-1)),
        ("/phases_ms/dns", json!("18")),
        ("/phases_ms", json!(0)),
        ("/family", json!(4)),
        ("/ip", json!([203, 0, 113, 45])),
    ] {
        let item = if key == "/events" {
            &read_json
        } else {
            &open_json
        };
        let mut item = item.clone();
        *item.pointer_mut(key).unwrap() = bad.clone();
        let page = checks_page(item);
        assert!(
            round_trip("checks", &page.to_string()).is_err(),
            "{key} {bad}"
        );
        assert!(!schema_errors("checks", &page).is_empty(), "{key} {bad}");
    }

    // An item without the new keys, as a page written before them: valid under the schema (it requires no `Option`
    // key, as `ms` before), read, and written back with each key `null`, never absent and never 0.
    for item in [&open_json, &read_json] {
        let mut item = item.clone();
        for key in ["family", "ip", "cdn", "phases_ms", "events"] {
            item.as_object_mut().unwrap().remove(key);
        }
        let page = checks_page(item);
        assert_eq!(schema_errors("checks", &page), Vec::<String>::new());
        let back: Value =
            serde_json::from_str(&round_trip("checks", &page.to_string()).unwrap()).unwrap();
        for key in ["family", "ip", "cdn", "phases_ms", "events"] {
            assert_eq!(back["items"][0].get(key), Some(&Value::Null), "{key}");
        }
    }
    // A phase that is absent is not read as 0.
    let mut item = open_json.clone();
    item["phases_ms"].as_object_mut().unwrap().remove("tls");
    let back: Value =
        serde_json::from_str(&round_trip("checks", &checks_page(item).to_string()).unwrap())
            .unwrap();
    assert_eq!(back["items"][0]["phases_ms"]["tls"], Value::Null);

    // The schema only adds keys: each key of before keeps its type, and the new ones are the fields above.
    let schema = (DOCUMENTS
        .iter()
        .find(|d| d.name == "checks")
        .unwrap()
        .schema)()
    .to_value();
    let now = keys(&schema);
    for (path, was) in CHECKS_BEFORE {
        assert_eq!(now.get(*path).map(String::as_str), Some(*was), "{path}");
    }
    let added: BTreeSet<(&str, &str)> = now
        .iter()
        .map(|(k, t)| (k.as_str(), t.as_str()))
        .filter(|(k, _)| !CHECKS_BEFORE.iter().any(|(b, _)| b == k))
        .collect();
    assert_eq!(
        added,
        BTreeSet::from([
            ("items[].cdn", "null|string"),
            ("items[].events", "integer|null"),
            ("items[].family", "null|string"),
            ("items[].ip", "null|string"),
            ("items[].phases_ms", "null|object"),
            ("items[].phases_ms.dns", "integer|null"),
            ("items[].phases_ms.tcp", "integer|null"),
            ("items[].phases_ms.tls", "integer|null"),
            ("items[].phases_ms.upgrade", "integer|null"),
        ])
    );
}

// Property: `latest.read.events` of `bigbrotr.relay/1` holds every value of the `events` column of the `read` row it
// comes from: a count above 255 (a relay that sends more than the `limit` of 1 before its `EOSE`) and the largest
// value of the column read and write back unchanged and are valid under the schema, as `null` (no count) does; one
// more than the largest, a negative count, a fraction and a string are refused by the type and by the schema.
// Source of truth: the type of the `events` column of `checks` in docs/spec/data.md#census-tables, parsed here, and
// the values written here by hand.
#[test]
fn read_check_events() {
    let line = spec_line("data.md", "census-tables", "  events ");
    assert!(line.contains(" Nullable(UInt32) "), "{line}");
    // The largest UInt32: 2^32 - 1.
    let largest: u64 = (1 << 32) - 1;
    for events in [json!(256), json!(largest), Value::Null] {
        let doc = relay_with(|d| d["latest"]["read"]["events"] = events.clone())
            .unwrap_or_else(|e| panic!("{events}: {e}"));
        assert_eq!(
            doc.latest.read.unwrap().events.map(u64::from),
            events.as_u64()
        );
    }
    for bad in [json!(largest + 1), json!(-1), json!(1.5), json!("256")] {
        let mut doc: Value = serde_json::from_str(&golden("relay")).unwrap();
        doc["latest"]["read"]["events"] = bad.clone();
        assert!(!schema_errors("relay", &doc).is_empty(), "schema: {bad}");
        assert!(
            serde_json::from_value::<RelayDoc>(doc).is_err(),
            "type: {bad}"
        );
    }
}
