//! Property: every path in the Path column of docs/CODEMAP.md exists in the repository, and every `crates/<crate>/`
//! it names is a workspace member (docs/spec/code.md#codemap, docs/spec/code.md#ci, T1). Source of truth: the
//! file tree and `cargo metadata`, not the map; a planted row shows that each check finds a wrong path.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn codemap() -> String {
    std::fs::read_to_string(workspace_root().join("docs/CODEMAP.md")).unwrap()
}

fn cells(line: &str) -> Vec<&str> {
    let inner = line.trim().trim_start_matches('|').trim_end_matches('|');
    inner.split('|').map(str::trim).collect()
}

/// The rows of the first table with a Path column: (first cell, backticked paths of the Path cell).
fn path_rows(text: &str) -> Vec<(String, Vec<String>)> {
    let mut lines = text
        .lines()
        .skip_while(|l| !(l.trim_start().starts_with('|') && cells(l).contains(&"Path")));
    let Some(header) = lines.next() else {
        panic!("docs/CODEMAP.md has no table with a Path column");
    };
    let col = cells(header).iter().position(|c| *c == "Path").unwrap();
    lines
        .skip(1) // the separator row
        .take_while(|l| l.trim_start().starts_with('|'))
        .map(|l| {
            let row = cells(l);
            let paths = row
                .get(col)
                .unwrap_or_else(|| panic!("row without a Path cell: {l}"))
                .split('`')
                .skip(1)
                .step_by(2)
                .map(str::to_owned)
                .collect();
            (row[0].to_owned(), paths)
        })
        .collect()
}

/// Each path of the map that does not exist under `root`, as "row: path".
fn missing_paths(root: &Path, text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (row, paths) in path_rows(text) {
        for p in paths {
            if !root.join(&p).exists() {
                found.push(format!("{row}: {p}"));
            }
        }
    }
    found
}

/// Each `crates/<crate>` of the map that is not in `members`, as "row: crates/<crate>".
fn non_members(text: &str, members: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    for (row, paths) in path_rows(text) {
        for p in paths {
            let mut parts = p.split('/');
            if let (Some("crates"), Some(name)) = (parts.next(), parts.next()) {
                let dir = format!("crates/{name}");
                if !members.contains(&dir) {
                    found.push(format!("{row}: {dir}"));
                }
            }
        }
    }
    found
}

/// The directories of the workspace members, relative to the root, from `cargo metadata`.
fn member_dirs() -> Vec<String> {
    let out = Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let root = PathBuf::from(meta["workspace_root"].as_str().unwrap());
    meta["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            let manifest = PathBuf::from(p["manifest_path"].as_str().unwrap());
            manifest
                .parent()
                .unwrap()
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect()
}

fn with_row(text: &str, row: &str) -> String {
    // The planted row goes right after the last row of the table, so the parser reads it as part of it.
    let mut lines: Vec<&str> = text.lines().collect();
    let last = lines
        .iter()
        .rposition(|l| l.trim_start().starts_with('|'))
        .unwrap();
    lines.insert(last + 1, row);
    lines.join("\n")
}

#[test]
fn paths_exist() {
    let root = workspace_root();
    let text = codemap();
    let rows = path_rows(&text);
    assert!(
        rows.len() >= 7,
        "the v0.1 rows of docs/CODEMAP.md are gone: {rows:?}"
    );
    assert!(
        rows.iter().all(|(_, paths)| !paths.is_empty()),
        "a row of docs/CODEMAP.md names no path: {rows:?}"
    );
    assert_eq!(missing_paths(&root, &text), Vec::<String>::new());

    let planted = with_row(
        &text,
        "| Planted | `net::nosuch` | `crates/net/src/nosuch.rs` | net | #938 |",
    );
    assert_eq!(
        missing_paths(&root, &planted),
        vec!["Planted: crates/net/src/nosuch.rs".to_owned()]
    );
}

#[test]
fn crates_are_members() {
    let members = member_dirs();
    assert!(
        members.contains(&"crates/bigbrotr".to_owned()),
        "cargo metadata lists no workspace crates: {members:?}"
    );
    let text = codemap();
    assert_eq!(non_members(&text, &members), Vec::<String>::new());

    let planted = with_row(
        &text,
        "| Planted | `jobs::stats` | `crates/jobs/src/stats.rs` | data | #938 |",
    );
    assert_eq!(
        non_members(&planted, &members),
        vec!["Planted: crates/jobs".to_owned()]
    );
}
