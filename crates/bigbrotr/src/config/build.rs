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
const ENCRYPTED_FULL: &str =
    "collect of this build stores every kind at full (the encrypted group: #644)";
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
        "collect.kinds.encrypted" if !full => Some(ENCRYPTED_FULL),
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
        "resources.new_connections_per_second" => {
            Some("collect of this build paces new connections per address only (#1918)")
        }
        "resources.bandwidth" | "resources.transfer_per_month" => {
            Some("collect of this build reads no history, the traffic that this limit bounds")
        }
        _ => None,
    }
}

/// The level that collect of this build gives `kind`, whatever the file says: its actors store every kind `full` and
/// skip every ephemeral kind (#1291). The marks of the kind rules and of `--kind` are its differences from the file.
fn collect_level(kind: u16) -> Level {
    if EPHEMERAL.contains(&kind) {
        Level::Skip
    } else {
        Level::Full
    }
}

/// Why collect of this build does not apply the rule `rule` of `[collect.kinds]`, whose row is `key` with the value
/// `value`; `None` when collect does what the rule says. `collect_level` is constant on the ephemeral kinds of a span
/// and on the others, so one kind of each part tells where the rule is not applied.
pub(super) fn rule_not_applied(rule: &Rule, key: &str, value: &Value) -> Option<&'static str> {
    let Some((a, b)) = rule.left.span() else {
        return not_applied(key, value);
    };
    let (start, end) = (*EPHEMERAL.start(), *EPHEMERAL.end());
    let differs = |k: Option<u16>| k.is_some_and(|k| collect_level(k) != rule.level);
    let ephemeral = differs((a <= end && start <= b).then(|| a.max(start)));
    let other = differs((a < start).then_some(a)) || differs((end < b).then_some(b));
    match (ephemeral, other) {
        (false, false) => None,
        (true, false) => Some(SKIPS_EPHEMERAL),
        (false, true) => Some(STORES_FULL),
        (true, true) => Some(SKIPS_EPHEMERAL_STORES_FULL),
    }
}

/// Why collect of this build does not store `kind` at `level`, the level the file gives it, for `--kind`; `None` when
/// it does. `group` says that the level comes from the encrypted group.
pub(crate) fn kind_not_applied(kind: u16, level: Level, group: bool) -> Option<&'static str> {
    if level == collect_level(kind) {
        None
    } else if EPHEMERAL.contains(&kind) {
        Some(SKIPS_EPHEMERAL)
    } else if group {
        Some(ENCRYPTED_FULL)
    } else {
        Some(STORES_FULL)
    }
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
