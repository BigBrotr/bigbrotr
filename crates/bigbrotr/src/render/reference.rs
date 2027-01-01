//! The references that the binary prints as Markdown (docs/spec/cli.md#short-commands): the pages of the documentation
//! site for the keys, the alerts and the metrics are these texts.

use crate::alerts::{AlertRule, AlertRulesDoc};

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
