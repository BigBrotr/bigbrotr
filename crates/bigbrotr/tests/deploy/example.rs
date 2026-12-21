//! The first file, config/example.toml (docs/spec/config.md#init-files): a line for every key that this build reads,
//! and each commented line shows the default.

use std::collections::BTreeSet;
use std::process::Command;

use bigbrotr_store::testkit::fresh_name;
use serde_json::Value;

use super::{Removed, read, root};

/// `config check --json` of `text`, written as a file of its own in `dir`, with the seed list of the tracer: the
/// document, after an exit 0.
fn check(dir: &std::path::Path, text: &str) -> Value {
    let file = dir.join(format!("{}.toml", fresh_name()));
    std::fs::write(&file, text).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["config", "check", "--json"])
        .arg(&file)
        .env_remove("BIGBROTR_CONFIG")
        .env("BIGBROTR_SEEDS", root().join("config/tracer-seeds.txt"))
        .output()
        .unwrap();
    let doc: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stderr)));
    assert_eq!(out.status.code(), Some(0), "{text}\n{doc}");
    doc
}

/// The value and the origin that config check gives for `key`.
fn value<'a>(doc: &'a Value, key: &str) -> (&'a Value, &'a str) {
    let row = doc["values"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["key"] == key)
        .unwrap_or_else(|| panic!("config check gives no {key}"));
    (&row["value"], row["origin"].as_str().unwrap())
}

/// A key line of the file: its table, its key, its index, whether it is commented, and the index of the line of its
/// table.
struct KeyLine {
    key: String,
    at: usize,
    commented: bool,
    table_at: usize,
}

/// Each line `key = value` or `# key = value` with the table (`[t]` or `# [t]`) above it, as `<table>.<key>`.
fn key_lines(lines: &[&str]) -> Vec<KeyLine> {
    let mut table: Option<(String, usize)> = None;
    let mut found = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        let (commented, body) = line
            .strip_prefix("# ")
            .map_or((false, *line), |b| (true, b));
        if let Some(name) = body.strip_prefix('[').and_then(|b| b.strip_suffix(']')) {
            table = Some((name.to_owned(), at));
            continue;
        }
        let Some((key, _)) = body.split_once(" = ") else {
            continue;
        };
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            continue;
        }
        let (name, table_at) = table.clone().expect("a key line before any table");
        found.push(KeyLine {
            key: format!("{name}.{key}"),
            at,
            commented,
            table_at,
        });
    }
    found
}

// Property: config/example.toml has one line for each key of the file that config check of this build reads, active
// or commented, and no line of a key that it does not read; each commented line, made active alone (with its table
// line), passes config check and gives the value that config check gives with the line commented, so the comment shows
// the default. A key of a later stage would be refused as unknown. Source of truth: config check of this build (the
// `values` of --json: each key, its value, its origin).
#[test]
fn example_names_every_key_with_its_default() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(fresh_name());
    std::fs::create_dir_all(&dir).unwrap();
    let _folder = Removed(dir.clone());
    let text = read("config/example.toml");
    let lines: Vec<&str> = text.lines().collect();
    let base = check(&dir, &text);
    // The keys of the file: a pseudo key such as "ephemeral kinds" has no line.
    let read_keys: BTreeSet<&str> = base["values"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["key"].as_str().unwrap())
        .filter(|k| !k.contains(' '))
        .collect();
    let found = key_lines(&lines);
    let named: Vec<&str> = found.iter().map(|k| k.key.as_str()).collect();
    assert_eq!(
        named.iter().copied().collect::<BTreeSet<_>>(),
        read_keys,
        "the keys of config/example.toml"
    );
    assert_eq!(
        named.len(),
        read_keys.len(),
        "a key on two lines: {named:?}"
    );

    for line in found.iter().filter(|k| k.commented) {
        let active: Vec<&str> = lines
            .iter()
            .enumerate()
            .map(|(i, l)| {
                if i == line.at || i == line.table_at {
                    l.strip_prefix("# ").unwrap_or(l)
                } else {
                    l
                }
            })
            .collect();
        let doc = check(&dir, &(active.join("\n") + "\n"));
        let (default, default_origin) = value(&base, &line.key);
        let (got, origin) = value(&doc, &line.key);
        assert_eq!(got, default, "{}: not the default", line.key);
        // A key that the build computes from "auto" keeps the computation as its origin.
        if !default_origin.starts_with("computed") {
            assert!(
                origin.ends_with(&format!(".toml:{}", line.at + 1)),
                "{}: read from {origin}",
                line.key
            );
        }
    }
}
