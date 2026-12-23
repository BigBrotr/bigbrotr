//! Property: each committed schema of a settled document under crates/core/schemas/ is the schema that its Rust type
//! generates, and a generated schema may only add keys to it (docs/spec/code.md#migrations, docs/spec/api.md#documents).
//! Source of truth: the committed files; the planted copies are built from them, not from the check.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;

use bigbrotr_core::doc::{DOCUMENTS, Document, keys, removed_or_retyped};
use serde_json::{Value, json};

/// Every committed schema: its file name and its parsed text.
fn committed() -> Vec<(String, Value)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("schemas");
    let mut out: Vec<(String, Value)> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| {
            let path = e.unwrap().path();
            let text = std::fs::read_to_string(&path).unwrap();
            let name = path.file_name().unwrap().to_str().unwrap().to_string();
            (name, serde_json::from_str(&text).unwrap())
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The document type that a committed file belongs to: `<name>-<major>.json`.
fn document(file: &str) -> Document {
    *DOCUMENTS
        .iter()
        .find(|d| format!("{}-{}.json", d.name, d.major) == file)
        .unwrap_or_else(|| panic!("{file}: no document type of core has this name and major"))
}

fn generated(doc: &Document) -> Value {
    (doc.schema)().to_value()
}

#[test]
fn frozen_documents_are_additive() {
    let files = committed();
    for settled in ["status-1.json", "event-1.json"] {
        assert!(
            files.iter().any(|(f, _)| f == settled),
            "{settled} is committed: status from v0.2, event from v0.3 (docs/EXIT.md#v0.3 row 4)"
        );
    }
    for (file, schema) in &files {
        let broken = removed_or_retyped(schema, &generated(&document(file)));
        assert!(broken.is_empty(), "{file}: {broken:#?}");
    }
}

#[test]
fn committed_equals_generated() {
    for (file, schema) in committed() {
        let doc = document(&file);
        let now = generated(&doc);
        assert!(
            schema == now,
            "{file} differs from the generated schema; the generated text:\n{}",
            serde_json::to_string_pretty(&now).unwrap()
        );
        // The format of the document names the same schema as the file.
        let format = format!("bigbrotr.{}/{}", doc.name, doc.major);
        assert_eq!(
            keys(&now).get("format").map(String::as_str),
            Some("string"),
            "{file}"
        );
        let def = now
            .pointer("/properties/format/$ref")
            .and_then(Value::as_str)
            .unwrap();
        let def = now.pointer(def.strip_prefix('#').unwrap()).unwrap();
        assert_eq!(def["enum"], json!([format]), "{file}");
        assert_eq!(
            now["required"][0], "format",
            "{file}: format is the first key"
        );
    }
}

/// The JSON pointers of every `properties` object in a schema: the places where a key can be planted.
fn property_maps(node: &Value, at: &str, out: &mut Vec<String>) {
    match node {
        Value::Object(map) => {
            for (k, v) in map {
                let here = format!("{at}/{}", k.replace('~', "~0").replace('/', "~1"));
                if k == "properties" && v.is_object() {
                    out.push(here.clone());
                }
                property_maps(v, &here, out);
            }
        }
        Value::Array(list) => {
            for (i, v) in list.iter().enumerate() {
                property_maps(v, &format!("{at}/{i}"), out);
            }
        }
        _ => {}
    }
}

/// One planted copy per key and change: each copy of a committed schema with one key removed, and each with one key
/// retyped, fails the check and names that key; a copy with one key added passes.
#[test]
fn a_removed_or_retyped_key_fails() {
    // Every property entry of each file, counted in the file: at the top, and in the definitions of its objects.
    let entries = [("event-1.json", 14 + 53), ("status-1.json", 18 + 112)];
    for (file, schema) in committed() {
        let want = entries
            .iter()
            .find(|(f, _)| *f == file)
            .unwrap_or_else(|| panic!("{file}: no count of its property entries"))
            .1;
        assert_eq!(plant_each(&file, &schema), want, "{file}: the planted keys");
    }
}

/// Plants each removal, retyping and addition in `schema` and returns the number of property entries planted.
fn plant_each(file: &str, schema: &Value) -> usize {
    let mut maps = Vec::new();
    property_maps(schema, "", &mut maps);
    let mut planted = 0;
    for map in &maps {
        let names: Vec<String> = schema
            .pointer(map)
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        for name in names {
            let mut removed = schema.clone();
            removed
                .pointer_mut(map)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove(&name);
            let broken = removed_or_retyped(schema, &removed);
            assert!(
                !broken.is_empty() && broken.iter().all(|b| b.contains(&name)),
                "{file}: {map}/{name} removed: {broken:?}"
            );

            let mut retyped = schema.clone();
            let other = if schema.pointer(map).unwrap()[&name]["type"] == "boolean" {
                "string"
            } else {
                "boolean"
            };
            retyped.pointer_mut(map).unwrap()[&name] = json!({ "type": other });
            let broken = removed_or_retyped(schema, &retyped);
            assert!(
                broken
                    .iter()
                    .any(|b| b.contains(&format!("{name}: ")) && b.contains("became")),
                "{file}: {map}/{name} retyped: {broken:?}"
            );
            planted += 1;
        }
        let mut added = schema.clone();
        added.pointer_mut(map).unwrap()["planted_new_key"] = json!({ "type": "string" });
        assert_eq!(
            removed_or_retyped(schema, &added),
            Vec::<String>::new(),
            "{file}: {map}: added key"
        );
    }
    planted
}

/// A schema that refers to itself, through a key or through a variant, ends the walk: no document type has one, but
/// the check reads whatever file is committed.
#[test]
fn a_recursive_schema_ends() {
    let schema = json!({
        "type": "object",
        "properties": { "next": { "$ref": "#/$defs/Node" } },
        "$defs": {
            "Node": { "type": "object", "properties": { "next": { "$ref": "#/$defs/Node" } } },
            "Loop": { "anyOf": [{ "$ref": "#/$defs/Loop" }] }
        }
    });
    let found = keys(&schema);
    assert_eq!(found["next"], "object");
    assert!(found.contains_key("next.next.next"));
    let looped =
        json!({ "properties": { "a": { "$ref": "#/$defs/Loop" } }, "$defs": schema["$defs"] });
    assert_eq!(keys(&looped)["a"], "");
}
