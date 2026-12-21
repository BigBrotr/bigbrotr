//! What this build does with the file (docs/spec/config.md#config-check): the keys that it reads but does not apply
//! yet, each with the open issue that applies it, and the value that collect refuses. The file is read with the keys of
//! `RELEASE`, while the roles apply them one issue at a time; `config check` and the start of collect run this one
//! check, so neither states a rule that the record does not follow. collect applies the kind policy of `default` and
//! `[collect.kinds]` with its skip of the ephemeral kinds, `since`, `provenance`, `disk_free_min` and `bandwidth`
//! (`collect::role`), so no row of them is marked; the issue that a mark names removes it.

use serde_json::Value;

use super::{Config, Relays};

/// Why this build does not apply the row `key` with the value `value` that `config check` prints; `None` when it does
/// what the row says.
pub(super) fn not_applied(key: &str, value: &Value) -> Option<&'static str> {
    match key {
        "census.canary" => {
            Some("the census of this build runs no canary probe and stores each round ok (#1759)")
        }
        "resources.connections" => Some(
            "collect of this build opens a live socket to every listed relay and caps no socket count (#645)",
        ),
        "resources.new_connections_per_second" => {
            Some("collect of this build paces new connections per address only (#1918)")
        }
        // 0 is no limit, which collect keeps.
        "resources.transfer_per_month" if *value != 0 => Some(
            "collect of this build counts no received byte into the month, so the quota never ends (#2149)",
        ),
        _ => None,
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
