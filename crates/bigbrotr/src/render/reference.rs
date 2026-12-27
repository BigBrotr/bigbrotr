//! The references that the binary prints as Markdown (docs/spec/cli.md#short-commands): the pages of the documentation
//! site for the keys, the alerts and the metrics are these texts.

use crate::alerts::{AlertRule, AlertRulesDoc};
use crate::config::{ConfigKey, ConfigKeysDoc};

/// A Markdown table; a `|` inside a cell is escaped, and an empty cell is `-`.
pub(crate) fn table(head: &[&str], rows: impl Iterator<Item = Vec<String>>) -> String {
    let line = |cells: Vec<String>| format!("| {} |\n", cells.join(" | "));
    let mut out = line(head.iter().map(|h| (*h).to_owned()).collect());
    out.push_str(&format!("|{}\n", "---|".repeat(head.len())));
    for row in rows {
        let cell = |c: String| match c.as_str() {
            "" => "-".to_owned(),
            _ => c.replace('|', "\\|"),
        };
        out.push_str(&line(row.into_iter().map(cell).collect()));
    }
    out
}

/// One table per table of the file.
pub(crate) fn config_keys(doc: &ConfigKeysDoc) -> String {
    let tables = doc.keys.chunk_by(|a, b| a.table == b.table);
    let parts: Vec<String> = tables
        .map(|keys| {
            let head = [
                "Key",
                "Type",
                "Unit",
                "Default",
                "First release",
                "Restarts",
            ];
            let name = keys.first().map_or("", |k| k.table);
            format!("## [{name}]\n\n{}", table(&head, keys.iter().map(cells)))
        })
        .collect();
    parts.join("\n")
}

fn cells(key: &ConfigKey) -> Vec<String> {
    let default = match &key.default {
        Some(value) => format!("`{value}`"),
        None if key.required => "required".to_owned(),
        None => "unset".to_owned(),
    };
    vec![
        format!("`{}`", key.name),
        key.takes.to_owned(),
        key.unit.unwrap_or_default().to_owned(),
        default,
        key.release.to_owned(),
        key.restarts.join(", "),
    ]
}

/// A table of the alerts that go to `notify_url`, then one of the others.
pub(crate) fn alert_rules(doc: &AlertRulesDoc) -> String {
    let head = [
        "Name",
        "Severity",
        "Condition",
        "What it says",
        "Fix",
        "Page",
    ];
    let part = |title: &str, notifies: bool| {
        let rules = doc.rules.iter().filter(|r| r.notifies == notifies);
        format!("## {title}\n\n{}", table(&head, rules.map(rule_cells)))
    };
    let others = "Shown in status alone, posted with [alerts] notify = \"all\"";
    format!(
        "{}\n{}",
        part("Posted to notify_url", true),
        part(others, false)
    )
}

fn rule_cells(rule: &AlertRule) -> Vec<String> {
    let texts = [rule.severity, rule.condition, rule.says, rule.fix].map(str::to_owned);
    std::iter::once(format!("`{}`", rule.name))
        .chain(texts)
        .chain([rule.doc.clone()])
        .collect()
}
