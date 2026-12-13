//! Property: each committed schema of a settled document, in any crate of the workspace, is what `bigbrotr schema
//! json` prints, and the printed schema only adds keys to it (docs/spec/cli.md#json-contract,
//! docs/spec/code.md#migrations). Source of truth: the committed files `crates/*/schemas/<name>-<major>.json`; the
//! planted copy is built from one of them, not from the check.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;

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

/// What `bigbrotr schema json` prints for the file `<name>-<major>.json`; the name has its words joined by dots.
fn printed(file: &str) -> Value {
    let name = file.rsplit_once('-').unwrap().0;
    let words: Vec<&str> = name.split('.').collect();
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["schema", "json"])
        .args(&words)
        .output()
        .unwrap();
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

/// `schema json` of a name that no command prints exits 2 (docs/spec/cli.md#short-commands).
#[test]
fn unknown_command_exits_2() {
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["schema", "json", "nosuch"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
}
