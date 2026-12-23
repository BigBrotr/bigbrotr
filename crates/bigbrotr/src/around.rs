//! What `config check` compares a valid file with: the registry of relays and the memory of this machine
//! (docs/spec/config.md#config-check).

use std::collections::HashMap;
use std::path::Path;

use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::{Registered, State};

use crate::config::{Checked, Config, Finding, Relays};
use crate::init::answers::shown;
use crate::render::form::gb1;

/// The number of relays that collect reads by the registry of `postgres_url`: the active ones in `networks`, and of a
/// list those that are active or new. Each listed relay in another state is a warning. `None`: the file has an error,
/// or the registry was not read, which is a note.
pub(crate) fn relays(checked: &mut Checked, postgres_url: &str) -> Option<u64> {
    let (config, _) = checked.valid.as_ref()?;
    let read = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())
        .and_then(|runtime| {
            runtime
                .block_on(async { Coordination::connect(postgres_url).await?.relays().await })
                .map_err(|e| crate::store_problem(&e).title)
        });
    let registry = match read {
        Ok(registry) => registry,
        Err(why) => {
            checked.notes.push(format!(
                "the registry is not read: {why}; the relays are those of the seed list"
            ));
            return None;
        }
    };
    let (count, warnings) = compare(config, &registry);
    for message in warnings {
        warn(checked, "collect.relays", "relay-state", message);
    }
    Some(count)
}

fn compare(config: &Config, registry: &[Registered]) -> (u64, Vec<String>) {
    let read = |url: &RelayUrl| config.networks.contains(&url.network());
    let mut warnings = Vec::new();
    let count = match &config.relays {
        Relays::Discovered => {
            let active = registry.iter().filter(|r| r.state == State::Active);
            active
                .filter_map(|r| canonical(&r.url).ok())
                .filter(read)
                .count()
        }
        Relays::Listed(list) => {
            let states: HashMap<&str, State> =
                registry.iter().map(|r| (r.url.as_str(), r.state)).collect();
            let listed = list.iter().filter(|u| read(u));
            listed
                .filter(|url| {
                    let what = match states.get(url.as_str()) {
                        None | Some(State::Active) => return true,
                        Some(State::Blocked) => "blocked",
                        Some(State::Dormant) => "dormant",
                        Some(State::Alias) => "an alias of another relay",
                    };
                    warnings.push(format!(
                        "{} is {what} in the registry, so collect does not read it",
                        shown(url)
                    ));
                    false
                })
                .count()
        }
    };
    (u64::try_from(count).unwrap_or(u64::MAX), warnings)
}

/// Warns when `memory` is above what the machine whose `/proc` and `/sys` are under `root` has available.
pub(crate) fn memory(checked: &mut Checked, root: &Path) {
    let Some((_, derived)) = &checked.valid else {
        return;
    };
    let memory = derived.memory;
    match crate::machine::memory(root) {
        None => checked.notes.push(
            "the memory of this machine is not known: /proc/meminfo cannot be read".to_owned(),
        ),
        Some(host) if memory > host.available => {
            let message = format!(
                "memory = \"{}\" is above the {} GB of RAM available here (the smaller of MemAvailable and the \
                 container limit; an installation that runs here uses a part of it)",
                crate::config::size::text(memory),
                gb1(host.available)
            );
            warn(checked, "resources.memory", "available-memory", message);
        }
        Some(_) => {}
    }
}

/// A warning at the line of `key`, when the file has one.
fn warn(checked: &mut Checked, key: &str, rule: &str, message: String) {
    let setting = checked.values.iter().find(|v| v.key == key && v.set);
    let line = setting.and_then(|v| v.origin.rsplit_once(':')?.1.parse().ok());
    checked.warnings.push(Finding {
        key: key.to_owned(),
        line,
        column: line.map(|_| 1),
        rule: rule.to_owned(),
        message,
    });
}
