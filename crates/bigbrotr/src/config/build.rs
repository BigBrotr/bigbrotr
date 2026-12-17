//! What collect of this build does with the file (docs/spec/config.md#config-check): the keys it reads but does not
//! apply yet (a row, and a kind of `--kind`), and the value it refuses. The file is read with the keys of `RELEASE`,
//! while collect applies them one issue at a time; `config check` and the start of collect run this one check, so
//! neither states a rule that the record does not follow. A row goes in an app issue that waits for the collect issue that applies it: ephemeral
//! kinds #1455, `since` #1459, `bandwidth` and `connections` #1460, `disk_free_min` #1461, `canary` #1462,
//! `provenance` and `encrypted` #1458. `default`, the other kind rules and `transfer_per_month` have no such issue
//! yet (#599).

use bigbrotr_core::Level;
use serde_json::Value;

use super::kinds::{EPHEMERAL, Rule};
use super::{Config, Relays};

const STORES_FULL: &str = "collect of this build stores every kind at full";
const SKIPS_EPHEMERAL: &str = "collect of this build skips ephemeral kinds";
const SKIPS_EPHEMERAL_STORES_FULL: &str =
    "collect of this build skips ephemeral kinds and stores every other kind at full";

/// Why collect of this build does not apply the row `key` with the value `value` that `config check` prints; `None`
/// when collect does what the row says.
pub(super) fn not_applied(key: &str, value: &Value) -> Option<&'static str> {
    let full = value == "full";
    match key {
        "collect.since" if value != "none" => {
            Some("collect of this build reads live only, with no history window")
        }
        "collect.provenance" if value != "all" => {
            Some("collect of this build writes a sighting of every copy (provenance off: #644)")
        }
        "collect.kinds.encrypted" if !full => {
            Some("collect of this build stores every kind at full (the encrypted group: #644)")
        }
        "ephemeral kinds" => {
            Some("collect of this build stores ephemeral kinds at full (skip: #1291)")
        }
        k if (k == "collect.default" || k.starts_with("collect.kinds.")) && !full => {
            Some(STORES_FULL)
        }
        "census.canary" => Some("census is not in this build"),
        "resources.connections" => Some(
            "collect of this build opens one socket per listed relay, with no cap and no history pool",
        ),
        "resources.disk_free_min" => Some("collect of this build has no disk guard"),
        "resources.bandwidth" | "resources.transfer_per_month" => {
            Some("collect of this build reads no history, the traffic that this limit bounds")
        }
        _ => None,
    }
}

/// Why collect of this build does not apply the rule `rule` of `[collect.kinds]`, whose row is `key` with the value
/// `value`; `None` when collect does what the rule says. Collect gives its actors every kind `full` and every ephemeral
/// kind `skip` (#1291), so a number or a range that names an ephemeral kind at `full` or `meta` is not applied, and a
/// range at `skip` is applied only on its ephemeral kinds.
pub(super) fn rule_not_applied(rule: &Rule, key: &str, value: &Value) -> Option<&'static str> {
    let Some((a, b)) = rule.left.span() else {
        return not_applied(key, value);
    };
    let ephemeral = a <= *EPHEMERAL.end() && *EPHEMERAL.start() <= b;
    let other = a < *EPHEMERAL.start() || *EPHEMERAL.end() < b;
    match (ephemeral, rule.level) {
        (false, _) => not_applied(key, value),
        (true, Level::Skip) => other.then_some(STORES_FULL),
        (true, Level::Full) => Some(SKIPS_EPHEMERAL),
        (true, _) if other => Some(SKIPS_EPHEMERAL_STORES_FULL),
        (true, _) => Some(SKIPS_EPHEMERAL),
    }
}

/// Why collect of this build does not store `kind` at `level`, the level the file gives it, for `--kind`; `None` when
/// it does or when the reason is not an ephemeral kind (the other kind rules: #599).
pub(crate) fn kind_not_applied(kind: u16, level: Level) -> Option<&'static str> {
    (EPHEMERAL.contains(&kind) && level != Level::Skip).then_some(SKIPS_EPHEMERAL)
}

/// The refusal of a file that phases one and two pass but collect of this build does not run. The message starts with
/// the line that collect printed for it before this check.
pub(super) fn refusal(config: &Config) -> Option<&'static str> {
    match config.relays {
        Relays::Discovered => Some(
            "collect of this build reads only a list of relays: \"discovered\" takes the relays of the registry from \
             v0.3 (docs/spec/collect.md#relays); list the relays in [collect] relays",
        ),
        Relays::Listed(_) => None,
    }
}
