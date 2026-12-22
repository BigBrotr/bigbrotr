//! The examples of the specification that the render tests read at test time: docs/spec/cli.md, docs/spec/api.md,
//! and the documents of api.md as `crates/core/tests/golden/` holds them (the core tests check them equal to
//! api.md).

use serde::de::DeserializeOwned;
use serde_json::Value;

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
