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
