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

use bigbrotr_core::doc::{
    ChecksDoc, CountError, DOCUMENTS, EventDoc, Presence, PresenceCounts, ProblemDoc, RelayDoc,
    RelaysDoc, SessionsDoc, Sighting, SightingsDoc, StatusDoc, StoppedByCause, UnknownByReason,
    WriteRelayCounts, WriteRelays, keys,
};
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
