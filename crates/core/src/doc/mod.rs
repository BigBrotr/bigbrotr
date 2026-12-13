//! The documents of docs/spec/api.md#documents: one Rust type per schema, serde and schemars. The CLI renders text
//! from them; serve writes them as JSON; neither adds a fact.
//!
//! A settled document has its generated schema committed as `crates/core/schemas/<name>-<major>.json`, and the
//! schema changes only by added keys (docs/spec/code.md#migrations): `removed_or_retyped` is that check.

use std::collections::{BTreeMap, BTreeSet};

use schemars::{JsonSchema, Schema};
use serde_json::Value;

mod status;

pub use status::{
    Alert, CollectRelays, CollectStatus, Disk, Governor, Ingest, Lag, Memory, MemoryUse, RoleState,
    Roles, SchemaVersions, StatusDoc, StatusFormat,
};

/// One document type of core.
#[derive(Clone, Copy, Debug)]
pub struct Document {
    /// The argument of `bigbrotr schema json`: `<name>` of `"format": "bigbrotr.<name>/<major>"`.
    pub name: &'static str,
    pub major: u32,
    /// The JSON Schema that schemars generates from the Rust type.
    pub schema: fn() -> Schema,
}

/// Every document type of core.
pub const DOCUMENTS: &[Document] = &[Document {
    name: "status",
    major: 1,
    schema: schema_of::<StatusDoc>,
}];

fn schema_of<T: JsonSchema>() -> Schema {
    schemars::schema_for!(T)
}

/// Every key of a schema, as a path (`roles.collect.state`; `[]` stands for the items of an array), with its JSON
/// types joined by `|` (`integer|null`). A `$ref` is followed, so the names of the Rust types do not count.
pub fn keys(schema: &Value) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    walk(schema, schema, "", &mut out);
    out
}

/// The keys of `committed` that `generated` removes or retypes, each as `<path>: <what changed>`; empty when
/// `generated` only adds keys.
pub fn removed_or_retyped(committed: &Value, generated: &Value) -> Vec<String> {
    let now = keys(generated);
    keys(committed)
        .into_iter()
        .filter_map(|(path, was)| match now.get(&path) {
            None => Some(format!("{path}: removed (was {was})")),
            Some(is) if *is != was => Some(format!("{path}: {was} became {is}")),
            Some(_) => None,
        })
        .collect()
}

// A path or a chain of variants this deep is a recursive type; the documents have none, and the walk must end.
const MAX_DEPTH: usize = 32;

fn walk(root: &Value, node: &Value, path: &str, out: &mut BTreeMap<String, String>) {
    if path.matches(['.', '[']).count() > MAX_DEPTH {
        return;
    }
    let node = resolve(root, node);
    if !path.is_empty() {
        let types: Vec<&str> = types(root, node, 0).into_iter().collect();
        out.insert(path.to_string(), types.join("|"));
    }
    for variant in variants(node) {
        walk_children(root, resolve(root, variant), path, out);
    }
    walk_children(root, node, path, out);
}

fn walk_children(root: &Value, node: &Value, path: &str, out: &mut BTreeMap<String, String>) {
    if let Some(properties) = node.get("properties").and_then(Value::as_object) {
        for (key, child) in properties {
            let child_path = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            walk(root, child, &child_path, out);
        }
    }
    if let Some(items) = node.get("items") {
        walk(root, items, &format!("{path}[]"), out);
    }
}

/// The JSON types a value of `node` can have: from `type`, `const`, `enum` and the variants, `depth` variants down.
fn types<'a>(root: &'a Value, node: &'a Value, depth: usize) -> BTreeSet<&'a str> {
    let mut set = BTreeSet::new();
    if depth > MAX_DEPTH {
        return set;
    }
    match node.get("type") {
        Some(Value::String(t)) => {
            set.insert(t.as_str());
        }
        Some(Value::Array(list)) => set.extend(list.iter().filter_map(Value::as_str)),
        _ => {}
    }
    let constants = node.get("const").into_iter();
    let listed = node
        .get("enum")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    set.extend(constants.chain(listed).map(|v| -> &'a str { json_type(v) }));
    for variant in variants(node) {
        set.extend(types(root, resolve(root, variant), depth + 1));
    }
    set
}

fn variants(node: &Value) -> impl Iterator<Item = &Value> {
    ["anyOf", "oneOf", "allOf"]
        .into_iter()
        .filter_map(|k| node.get(k).and_then(Value::as_array))
        .flatten()
}

/// The schema that a local `$ref` (`#/$defs/Name`) points to; any other node as it is.
fn resolve<'a>(root: &'a Value, node: &'a Value) -> &'a Value {
    match node
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix('#'))
    {
        Some(pointer) => root.pointer(pointer).unwrap_or(node),
        None => node,
    }
}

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
