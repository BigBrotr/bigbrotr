//! Property: each committed schema of a settled document, in any crate of the workspace, is what `bigbrotr schema
//! json` prints, and the printed schema only adds keys to it (docs/spec/cli.md#json-contract,
//! docs/spec/code.md#migrations). Source of truth: the committed files `crates/*/schemas/<name>-<major>.json`; the
//! planted copy is built from one of them, not from the check.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use bigbrotr_core::doc::removed_or_retyped;
use serde_json::Value;

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every committed schema of `dirs`: (file name, parsed text).
fn committed(dirs: &[PathBuf]) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for dir in dirs {
        for e in std::fs::read_dir(dir).unwrap() {
            let path = e.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            out.push((
                name,
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap(),
            ));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The `schemas/` folder of each crate that has one.
fn schema_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(workspace().join("crates"))
        .unwrap()
        .map(|e| e.unwrap().path().join("schemas"))
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs
}

fn schema_json(name: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["schema", "json"])
        .args(name)
        .output()
        .unwrap()
}

/// What `bigbrotr schema json` prints for the file `<name>-<major>.json`.
fn printed(file: &str) -> Value {
    let name = file.rsplit_once('-').unwrap().0;
    let out = schema_json(&[name]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{file}: no document type prints this name"
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// The keys that the printed schemas remove or retype, per committed file.
fn broken(files: &[(String, Value)]) -> Vec<String> {
    files
        .iter()
        .flat_map(|(file, schema)| {
            removed_or_retyped(schema, &printed(file))
                .into_iter()
                .map(move |k| format!("{file}: {k}"))
        })
        .collect()
}

#[test]
fn frozen_documents_are_additive() {
    let files = committed(&schema_dirs());
    assert!(
        files.iter().any(|(f, _)| f == "status-1.json"),
        "status-1.json is settled from v0.2"
    );
    assert_eq!(broken(&files), Vec::<String>::new());

    // A committed schema with a key that the printed one lacks: the check fails and names the key.
    let (file, mut schema) = files
        .into_iter()
        .find(|(f, _)| f == "status-1.json")
        .unwrap();
    schema["properties"]
        .as_object_mut()
        .unwrap()
        .insert("planted_key".into(), serde_json::json!({"type": "string"}));
    let found = broken(&[(file, schema)]);
    assert_eq!(found, ["status-1.json: planted_key: removed (was string)"]);
}

/// The open box of #1052: the committed file equals the schema that `bigbrotr schema json status` prints.
#[test]
fn committed_equals_printed() {
    for (file, schema) in committed(&schema_dirs()) {
        assert!(
            schema == printed(&file),
            "{file} differs from what bigbrotr schema json prints"
        );
    }
}

mod schema {
    use std::collections::BTreeSet;

    use super::{committed, printed, schema_dirs, schema_json};

    /// Property: `schema json` with no name prints the name of every document, one per line and each once, and each
    /// of them is a name that `schema json` takes; a name that no document has, an earlier name among them, and the
    /// words of a name one by one exit 2 with nothing on stdout. The schema of each has the format of the document as its
    /// `$id`. Source of truth: the names of the committed schemas,
    /// docs/spec/api.md#documents (`backups` and `keys` in place of `backup.list` and `key.show`) and
    /// docs/spec/cli.md#short-commands ("no second spelling").
    #[test]
    fn json_lists_every_name() {
        let out = schema_json(&[]);
        assert_eq!(out.status.code(), Some(0));
        let text = String::from_utf8(out.stdout).unwrap();
        let names: Vec<&str> = text.lines().collect();
        let once: BTreeSet<&str> = names.iter().copied().collect();
        assert_eq!(once.len(), names.len(), "{names:?}");
        for (file, _) in committed(&schema_dirs()) {
            let name = file.rsplit_once('-').unwrap().0;
            assert!(once.contains(name), "{name} is not in {names:?}");
        }
        for name in ["backups", "keys", "key.new", "backup.run", "problem"] {
            assert!(once.contains(name), "{name} is not in {names:?}");
        }
        for name in names {
            let schema = printed(&format!("{name}-1.json"));
            assert_eq!(schema["$id"], format!("bigbrotr.{name}/1"));
            assert!(schema["$schema"].is_string(), "{name}");
        }
        for bad in [
            &["nosuch"][..],
            &["backup.list"],
            &["key.show"],
            &[""],
            &["backups/1"],
            &["key", "new"],
        ] {
            let out = schema_json(bad);
            assert_eq!(out.status.code(), Some(2), "{bad:?}");
            assert!(out.stdout.is_empty(), "{bad:?}");
        }
    }
}

/// Every reference of `schema` to a type beside a document, collected into `named`, and as `schema json` writes it.
fn as_printed(schema: &mut Value, named: &mut Vec<String>) {
    match schema {
        Value::Object(object) => {
            for (key, value) in object {
                match value
                    .as_str()
                    .and_then(|at| at.strip_prefix("#/components/schemas/"))
                {
                    Some(name) if key == "$ref" => {
                        named.push(name.to_owned());
                        *value = format!("#/$defs/{name}").into();
                    }
                    _ => as_printed(value, named),
                }
            }
        }
        Value::Array(list) => list.iter_mut().for_each(|v| as_printed(v, named)),
        _ => {}
    }
}

/// Property: the schema of each document of the HTTP API is one thing on both surfaces: the component of the name in
/// `schema openapi`, with the types that it refers to put back beside it, is what `schema json` of that name prints, and
/// each answer of a route names such a component. Source of truth: the two commands, each against the other
/// (docs/spec/api.md#openapi, docs/spec/cli.md#json-contract).
#[test]
fn openapi_schemas_equal_cli() {
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["schema", "openapi"])
        .env_clear()
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let openapi: Value = serde_json::from_slice(&out.stdout).unwrap();
    let components = openapi["components"]["schemas"].as_object().unwrap();
    // A type of a document is in capitals, a document is not.
    let is_document = |name: &&String| name.starts_with(|c: char| c.is_ascii_lowercase());
    let documents: Vec<&String> = components.keys().filter(is_document).collect();
    for methods in openapi["paths"].as_object().unwrap().values() {
        for operation in methods.as_object().unwrap().values() {
            let answer = &operation["responses"]["200"]["content"]["application/json"]["schema"];
            let name = answer["$ref"].as_str().unwrap();
            let name = name.strip_prefix("#/components/schemas/").unwrap();
            assert!(documents.iter().any(|d| *d == name), "{name}");
        }
    }
    for name in documents {
        let mut component = components[name].clone();
        let mut named = Vec::new();
        as_printed(&mut component, &mut named);
        let mut beside = serde_json::Map::new();
        while let Some(name) = named.pop() {
            if !beside.contains_key(&name) {
                let mut shared = components[&name].clone();
                as_printed(&mut shared, &mut named);
                beside.insert(name, shared);
            }
        }
        let mut printed = printed(&format!("{name}-1"));
        let printed = printed.as_object_mut().unwrap();
        assert_eq!(printed["$id"], format!("bigbrotr.{name}/1"));
        printed.remove("$id");
        printed.remove("$schema");
        let types = printed.remove("$defs").unwrap_or_default();
        assert_eq!(component, Value::Object(printed.clone()), "{name}");
        assert_eq!(Value::Object(beside), types, "{name}");
    }
}
