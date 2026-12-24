//! The reference of the alerts, `bigbrotr schema alerts` (docs/spec/cli.md#short-commands): the rows of `RULES`, which
//! the evaluation, `status` and the notifications read too.

use schemars::JsonSchema;
use serde::Serialize;

use super::{RULES, Severity, anchor};

/// `bigbrotr.alert_rules/1`: every rule that maintain evaluates, the alerts first, then the warnings.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct AlertRulesDoc {
    format: Format,
    ok: bool,
    /// The rules, in the order of the documentation.
    pub(crate) rules: Vec<AlertRule>,
}

#[derive(Debug, Serialize, JsonSchema)]
enum Format {
    #[serde(rename = "bigbrotr.alert_rules/1")]
    V1,
}

/// One rule.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct AlertRule {
    /// The name of the alert.
    pub(crate) name: &'static str,
    /// `critical` or `warn`, the state of the verdict while it fires (`critical` gives `fail`).
    pub(crate) severity: &'static str,
    /// It is posted to `notify_url`. `false`: a warning, which shows only in `status` and on the status page.
    pub(crate) notifies: bool,
    /// When it fires. The numbers are start values.
    pub(crate) condition: &'static str,
    /// What it says.
    pub(crate) says: &'static str,
    /// What to do first, in words; its commands, which `status` lists, stand in backticks.
    pub(crate) fix: &'static str,
    /// The page about the alert.
    pub(crate) doc: String,
}

impl AlertRulesDoc {
    pub(crate) fn new() -> AlertRulesDoc {
        let mut rules: Vec<AlertRule> = RULES
            .iter()
            .map(|r| AlertRule {
                name: r.name,
                severity: r.severity.word(),
                notifies: r.severity != Severity::Warning,
                condition: r.when,
                says: r.says,
                fix: r.fix,
                doc: anchor(r.name),
            })
            .collect();
        rules.sort_by_key(|r| !r.notifies);
        AlertRulesDoc {
            format: Format::V1,
            ok: true,
            rules,
        }
    }
}
