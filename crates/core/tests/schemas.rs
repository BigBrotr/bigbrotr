//! Property: each committed schema under crates/core/schemas/ is the schema that its Rust type generates
//! (docs/spec/code.md#migrations, docs/spec/api.md#documents). Source of truth: the committed files.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;

use bigbrotr_core::doc::{DOCUMENTS, Document, keys};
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
fn committed_equals_generated() {
    let files = committed();
    for name in ["status-1.json", "event-1.json"] {
        assert!(files.iter().any(|(f, _)| f == name), "{name} is committed");
    }
    for (file, schema) in files {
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

/// A schema that refers to itself, through a key or through a variant, ends the walk: no document type has one, and
/// a walk that never ends would hang the tests that read the keys.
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
