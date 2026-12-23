//! The examples of the specification that the render tests read at test time: docs/spec/cli.md, docs/spec/api.md,
//! and the documents of api.md as `crates/core/tests/golden/` holds them (the core tests check them equal to
//! api.md).

use bigbrotr_core::doc::{ChecksDoc, RelaysDoc, SessionsDoc, SightingsDoc};
use bigbrotr_store::lookup::Candidates;
use bigbrotr_store::ops::backup::list::ListDoc;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::form::Listing;
use super::{backup, event, relay};
use crate::cli::Style;

// Each list as a command prints one page of it: a new table, with no `--all`.
pub(super) fn relays(doc: &RelaysDoc, style: &Style) -> String {
    relay::relays(doc, style, &mut Listing::default())
}

pub(super) fn sockets(doc: &RelaysDoc, style: &Style) -> String {
    super::relay::sockets(doc, style, &mut Listing::default())
}

pub(super) fn candidates(doc: &Candidates, style: &Style) -> String {
    super::relay::candidates(doc, style, &mut Listing::default())
}

pub(super) fn sessions(doc: &SessionsDoc, style: &Style) -> String {
    relay::sessions(doc, style, &mut Listing::default())
}

pub(super) fn checks(doc: &ChecksDoc, style: &Style) -> String {
    relay::checks(doc, style, &mut Listing::default())
}

pub(super) fn absence(page: &SightingsDoc, style: &Style) -> String {
    event::absence(page, style, &mut Listing::default())
}

pub(super) fn backups(doc: &ListDoc, style: &Style) -> String {
    backup::list(doc, style, &mut Listing::default())
}

pub(super) fn spec(name: &str) -> String {
    let path = format!("{}/../../docs/spec/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The output that follows the line `command` in the section `anchor` of a spec file: up to the next command line
/// or the end of the code block.
pub(super) fn output(file: &str, anchor: &str, command: &str) -> String {
    let text = spec(file);
    let section = &text[text
        .find(&format!("<a id=\"{anchor}\"></a>"))
        .unwrap_or_else(|| panic!("{file}#{anchor}"))..];
    let start = section
        .find(&format!("{command}\n"))
        .unwrap_or_else(|| panic!("{command}"))
        + command.len()
        + 1;
    section[start..]
        .lines()
        .take_while(|l| !l.starts_with("```") && !l.starts_with("$ "))
        .map(|l| format!("{l}\n"))
        .collect()
}

/// The document of `backup list --json` of docs/spec/cli.md#backup.
pub(super) fn backup_list() -> Value {
    serde_json::from_str(&output(
        "cli.md",
        "backup",
        "$ ./bigbrotr backup list --json",
    ))
    .unwrap()
}

/// The document of api.md kept as `crates/core/tests/golden/<name>-1.json`.
pub(super) fn golden<T: DeserializeOwned>(name: &str) -> T {
    let path = format!(
        "{}/../core/tests/golden/{name}-1.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The `bigbrotr.status/1` of `status --json` in docs/spec/cli.md#status: the document of its first example.
pub(super) fn cli_status() -> Value {
    let text = spec("cli.md");
    let section = &text[text.find("<a id=\"status\"></a>").unwrap()..];
    let command = "$ bigbrotr status --json\n";
    let start = section.find(command).unwrap() + command.len();
    serde_json::from_str(&section[start..start + section[start..].find("\n```").unwrap()]).unwrap()
}

/// The items of `presence=absent` of docs/spec/api.md#res-sightings: one proof by an audit, one by a session.
pub(super) fn absent_items() -> Vec<Value> {
    let api = spec("api.md");
    let section = &api[api.find("<a id=\"res-sightings\"></a>").unwrap()..];
    section
        .lines()
        .filter(|l| l.starts_with("{\"relay\":") && l.contains("\"absent\""))
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}
