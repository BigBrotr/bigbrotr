//! The examples of the specification that the render tests read at test time: docs/spec/cli.md, docs/spec/api.md,
//! and the documents of api.md as `crates/core/tests/golden/` holds them (the core tests check them equal to
//! api.md).

use bigbrotr_core::doc::{ChecksDoc, EventRelaysDoc, ReadingsDoc, RelaysDoc};
use bigbrotr_store::lookup::{Candidates, EventRelayFilter};
use bigbrotr_store::ops::backup::list::ListDoc;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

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

pub(super) fn readings(doc: &ReadingsDoc, style: &Style) -> String {
    relay::readings(doc, style, &mut Listing::default())
}

pub(super) fn checks(doc: &ChecksDoc, style: &Style) -> String {
    relay::checks(doc, style, &mut Listing::default())
}

pub(super) fn event_relays(page: &EventRelaysDoc, style: &Style) -> String {
    // asked with the words that it has
    let words = page.items.iter().map(|item| item.presence).collect();
    event::relays(
        page,
        &EventRelayFilter::Words(words),
        style,
        &mut Listing::default(),
    )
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
pub(crate) fn golden<T: DeserializeOwned>(name: &str) -> T {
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

/// The page of docs/spec/api.md#res-event-relays with more items: a relay by each way that a sighting comes, with
/// `alias` as the other URL of one, and a proof by a retention horizon.
pub(super) fn every_relay(alias: &str) -> Value {
    let mut page: Value = golden("event_relays");
    let seen = |method: &str, access: &str, import: Option<u16>, first: i64| {
        json!({ "method": method, "access": access, "import_id": import, "first_seen_ms": first, "delay_ms": null,
                "session": null })
    };
    let first = 1_795_885_502_118_i64;
    let item = |relay: &str, word: &str, sightings: Value| {
        json!({ "relay": relay, "presence": word, "reason": null, "absent_as_of_ms": null, "first_seen_ms": first,
                "sightings": sightings, "transitions": [], "proof": null })
    };
    let mut by_alias = seen("req", "auth", None, first);
    by_alias["alias"] = alias.into();
    let mut below = item(
        "wss://relay.example.org",
        "absent",
        json!([seen("req", "anon", None, first)]),
    );
    below["absent_as_of_ms"] = 1_796_480_412_000_i64.into();
    below["proof"] = json!({ "retention": { "at_ms": 1_796_480_412_000_i64, "ended_ms": 1_796_480_501_000_i64, "session": 81_711_502, "access": "anon",
        "t_from": 1_793_491_200, "t_min": 1_795_910_400, "kind": null, "cause": "retention" } });
    let mut never = below.clone();
    (never["relay"], never["first_seen_ms"], never["sightings"]) =
        ("wss://relay.example.net".into(), Value::Null, json!([]));
    // it keeps older events of other kinds
    never["proof"]["retention"]["kind"] = 1.into();
    page["items"].as_array_mut().unwrap().extend([
        item(
            "wss://nos.lol",
            "served",
            json!([seen("import", "anon", Some(3), first), by_alias]),
        ),
        item(
            "wss://relay.nostr.bg",
            "announced",
            json!([seen("neg", "anon", None, first)]),
        ),
        below,
        never,
    ]);
    page
}
