//! The one table of the keys of `bigbrotr.toml` that this build reads (docs/spec/config.md#reload): for each key the
//! services that read it, how the file gives its value and how a file writes it. The parser, the start of a role, the
//! file and the hash of a role and `config check` take the keys from here, so a key without a row exists for none of
//! them.

use bigbrotr_core::Level;
use bigbrotr_core::url::RelayUrl;

use super::kinds::{self, Rule};
use super::{Config, Connections, Directory, DiskFreeMin, File, Item, Quantity, Relays, size};
use crate::key::npub_text as npub;

/// A service that runs on keys of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Service {
    Migrate,
    Collect,
    Census,
    Maintain,
    /// It reads every key, because it shows the file, so no row but those of `[serve]` names it.
    Serve,
}

impl Service {
    pub(super) const fn name(self) -> &'static str {
        match self {
            Service::Migrate => "migrate",
            Service::Collect => "collect",
            Service::Census => "census",
            Service::Maintain => "maintain",
            Service::Serve => "serve",
        }
    }
}

/// One key of the file.
pub(crate) struct Key {
    pub(super) table: &'static str,
    pub(super) name: &'static str,
    /// The column "Read by" of docs/spec/config.md#reload in this release. A service that is not here runs on the
    /// default, whatever the file says.
    pub(super) readers: &'static [Service],
    /// Takes the value of the file. A value that it refuses is an error of the file.
    pub(super) read: fn(&mut File, &Item<'_>, &mut Config),
    /// The value as TOML, one text for one value; `None` for `memory` when the file gives none.
    pub(super) write: fn(&Config) -> Option<String>,
}

impl Key {
    /// `collect.relays`, as an origin and a finding name it.
    pub(super) fn path(&self) -> String {
        format!("{}.{}", self.table, self.name)
    }

    pub(super) fn read_by(&self, service: Service) -> bool {
        service == Service::Serve || self.readers.contains(&service)
    }
}

use Service::{Census, Collect, Maintain, Migrate, Serve};

/// In the order of docs/spec/config.md#reload, the order of the file of a role.
pub(crate) const KEYS: &[Key] = &[
    Key {
        table: "collect",
        name: "relays",
        readers: &[Collect, Census, Maintain],
        read: |file, item, config| {
            if let Some(list) = file.relay_list("collect.relays", item, true) {
                config.relays = list.map_or(Relays::Discovered, Relays::Listed);
            }
        },
        write: |c| {
            Some(match &c.relays {
                Relays::Discovered => string("discovered"),
                Relays::Listed(list) => urls(list),
            })
        },
    },
    Key {
        table: "collect",
        name: "networks",
        readers: &[Collect, Census, Maintain, Migrate],
        read: |file, item, config| {
            if let Some(networks) = file.networks(item) {
                config.networks = networks;
            }
        },
        write: |c| Some(list(c.networks.iter().map(|n| n.as_str()))),
    },
    Key {
        table: "collect",
        name: "since",
        readers: &[Collect],
        read: |file, item, config| {
            if let Some(since) = file.since(item) {
                config.since = since;
            }
        },
        write: |c| Some(string(&c.since.to_string())),
    },
    Key {
        table: "collect",
        name: "keep",
        readers: &[Collect, Maintain],
        read: |file, item, config| {
            if let Some(keep) = file.keep(item) {
                config.keep = keep;
            }
        },
        write: |c| Some(string(&c.keep.written)),
    },
    Key {
        table: "collect",
        name: "provenance",
        readers: &[Collect],
        read: |file, item, config| {
            if let Some(provenance) = file.provenance(item) {
                config.provenance = provenance;
            }
        },
        write: |c| Some(string(if c.provenance { "all" } else { "off" })),
    },
    Key {
        table: "collect",
        name: "default",
        readers: &[Collect, Census, Maintain],
        read: |file, item, config| {
            if let Some(level) = file.level("collect.default", "default", item) {
                config.kinds.default.level = level;
                config.kinds.default.line = Some(file.line_of(item.span().start));
            }
        },
        write: |c| Some(string(kinds::level_name(c.kinds.default.level))),
    },
    Key {
        table: "collect",
        name: "kinds",
        readers: &[Collect, Census, Maintain],
        read: |file, item, config| {
            if let Some(rules) = file.table("collect.kinds", item) {
                file.kind_rules(rules, &mut config.kinds);
            }
        },
        write: |c| Some(kind_rules(&c.kinds)),
    },
    Key {
        table: "collect",
        name: "max_event_size",
        readers: &[Collect],
        read: |file, item, config| {
            if let Some(bytes) = file.event_size(item) {
                config.max_event_size = bytes;
            }
        },
        write: |c| Some(string(&size::text(c.max_event_size))),
    },
    Key {
        table: "collect",
        name: "auth",
        readers: &[Collect],
        read: |file, item, config| {
            if let Some(auth) = file.auth(item) {
                config.auth = auth;
            }
        },
        write: |c| Some(string(if c.auth { "on" } else { "off" })),
    },
    Key {
        table: "identity",
        name: "name",
        readers: &[Collect, Census, Maintain],
        read: |file, item, config| config.identity.name = file.identity_name(item),
        write: |c| c.identity.name.as_deref().map(string),
    },
    Key {
        table: "identity",
        name: "contact",
        readers: &[Collect, Census, Maintain],
        read: |file, item, config| config.identity.contact = file.contact(item),
        write: |c| c.identity.contact.as_deref().map(string),
    },
    Key {
        table: "identity",
        name: "nip05",
        readers: &[Collect, Census, Maintain],
        read: |file, item, config| config.identity.nip05 = file.nip05(item),
        write: |c| c.identity.nip05.as_deref().map(string),
    },
    Key {
        table: "identity",
        name: "licence",
        readers: &[],
        read: |file, item, config| config.identity.licence = file.licence(item),
        write: |c| c.identity.licence.as_deref().map(string),
    },
    Key {
        table: "resources",
        name: "memory",
        readers: &[Collect, Maintain, Migrate],
        read: |file, item, config| config.memory = file.memory(item),
        write: |c| c.memory.map(|bytes| string(&size::text(bytes))),
    },
    Key {
        table: "resources",
        name: "connections",
        readers: &[Collect],
        read: |file, item, config| {
            if let Some(connections) = file.connections(item) {
                config.connections = connections;
            }
        },
        write: |c| {
            Some(match c.connections {
                Connections::Auto => string("auto"),
                Connections::Fixed(n) => n.to_string(),
            })
        },
    },
    Key {
        table: "resources",
        name: "disk_free_min",
        readers: &[Collect, Maintain],
        read: |file, item, config| {
            if let Some(min) = file.disk_free_min(item) {
                config.disk_free_min = min;
            }
        },
        write: |c| {
            Some(string(&match c.disk_free_min {
                DiskFreeMin::Auto => "auto".to_owned(),
                DiskFreeMin::Bytes(bytes) => size::text(bytes),
                DiskFreeMin::Percent(percent) => format!("{percent}%"),
            }))
        },
    },
    Key {
        table: "resources",
        name: "bandwidth",
        readers: &[Collect],
        read: |file, item, config| {
            if let Some(limit) = file.limit("resources.bandwidth", item, Quantity::Rate) {
                config.bandwidth = limit;
            }
        },
        write: |c| {
            Some(string(&c.bandwidth.map_or_else(
                || "0".to_owned(),
                |bytes| format!("{}/s", size::text(bytes)),
            )))
        },
    },
    Key {
        table: "resources",
        name: "transfer_per_month",
        readers: &[Collect],
        read: |file, item, config| {
            if let Some(limit) = file.limit("resources.transfer_per_month", item, Quantity::Size) {
                config.transfer_per_month = limit;
            }
        },
        write: |c| {
            Some(string(
                &c.transfer_per_month
                    .map_or_else(|| "0".to_owned(), size::text),
            ))
        },
    },
    Key {
        table: "resources",
        name: "new_connections_per_second",
        readers: &[Collect, Census],
        read: |file, item, config| {
            if let Some(n) = file.new_connections(item) {
                config.new_connections_per_second = n;
            }
        },
        write: |c| Some(c.new_connections_per_second.to_string()),
    },
    Key {
        table: "census",
        name: "canary",
        readers: &[Census],
        read: |file, item, config| {
            if let Some(list) = file.relay_list("census.canary", item, false) {
                config.census.canary = list.unwrap_or_default();
            }
        },
        write: |c| Some(urls(&c.census.canary)),
    },
    Key {
        table: "census",
        name: "directories",
        readers: &[Census],
        read: |file, item, config| {
            if let Some(directories) = file.directories(item) {
                config.census.directories = directories;
            }
        },
        write: |c| Some(directories(&c.census.directories)),
    },
    Key {
        table: "census",
        name: "write_probe",
        readers: &[Census],
        read: |file, item, config| {
            if let Some(flag) = file.flag("census.write_probe", item) {
                config.census.write_probe = flag;
            }
        },
        write: |c| Some(c.census.write_probe.to_string()),
    },
    Key {
        table: "census",
        name: "geo_database",
        readers: &[Census],
        read: |file, item, config| {
            config.census.geo_database = file.database("census.geo_database", item);
        },
        write: |c| Some(string(c.census.geo_database.as_deref().unwrap_or(""))),
    },
    Key {
        table: "census",
        name: "asn_database",
        readers: &[Census],
        read: |file, item, config| {
            config.census.asn_database = file.database("census.asn_database", item);
        },
        write: |c| Some(string(c.census.asn_database.as_deref().unwrap_or(""))),
    },
    Key {
        table: "census",
        name: "geohash_precision",
        readers: &[Census],
        read: |file, item, config| {
            if let Some(digits) = file.geohash_precision(item) {
                config.census.geohash_precision = digits;
            }
        },
        write: |c| Some(c.census.geohash_precision.to_string()),
    },
    Key {
        table: "census.publish",
        name: "enabled",
        readers: &[Census],
        read: |file, item, config| {
            if let Some(flag) = file.flag("census.publish.enabled", item) {
                config.publish.enabled = flag;
            }
        },
        write: |c| Some(c.publish.enabled.to_string()),
    },
    Key {
        table: "census.publish",
        name: "relays",
        readers: &[Census],
        read: |file, item, config| {
            if let Some(list) = file.relay_list("census.publish.relays", item, false) {
                config.publish.relays = list.unwrap_or_default();
            }
        },
        write: |c| Some(urls(&c.publish.relays)),
    },
    Key {
        table: "census.publish",
        name: "key_file",
        readers: &[Census],
        read: |file, item, config| config.publish.key_file = file.key_file(item),
        write: |c| Some(string(c.publish.key_file.as_deref().unwrap_or(""))),
    },
    Key {
        table: "census.publish",
        name: "extended",
        readers: &[Census],
        read: |file, item, config| {
            if let Some(flag) = file.flag("census.publish.extended", item) {
                config.publish.extended = flag;
            }
        },
        write: |c| Some(c.publish.extended.to_string()),
    },
    Key {
        table: "census.publish",
        name: "vantage",
        readers: &[Census],
        read: |file, item, config| {
            if let Some(vantage) = file.vantage(item) {
                config.publish.vantage = vantage;
            }
        },
        write: |c| Some(string(c.publish.vantage.text())),
    },
    Key {
        table: "rank",
        name: "seeds",
        readers: &[Maintain, Collect, Migrate],
        read: |file, item, config| {
            if let Some(seeds) = file.seeds(item) {
                config.rank.seeds = seeds;
            }
        },
        write: |c| {
            let npubs: Vec<String> = c.rank.seeds.iter().map(|k| npub(*k)).collect();
            Some(list(npubs.iter().map(String::as_str)))
        },
    },
    Key {
        table: "rank.publish",
        name: "enabled",
        readers: &[Maintain, Census],
        read: |file, item, config| {
            if let Some(flag) = file.flag("rank.publish.enabled", item) {
                config.rank.publish.enabled = flag;
            }
        },
        write: |c| Some(c.rank.publish.enabled.to_string()),
    },
    Key {
        table: "rank.publish",
        name: "relays",
        readers: &[Maintain, Census],
        read: |file, item, config| {
            if let Some(list) = file.relay_list("rank.publish.relays", item, false) {
                config.rank.publish.relays = list.unwrap_or_default();
            }
        },
        write: |c| Some(urls(&c.rank.publish.relays)),
    },
    Key {
        table: "serve",
        name: "access",
        readers: &[Serve],
        read: |file, item, config| {
            if let Some(access) = file.access(item) {
                config.serve.access = access;
            }
        },
        write: |c| Some(string(c.serve.access.as_str())),
    },
    Key {
        table: "serve",
        name: "allowed_origins",
        readers: &[Serve],
        read: |file, item, config| {
            if let Some(origins) = file.allowed_origins(item) {
                config.serve.allowed_origins = origins;
            }
        },
        write: |c| Some(list(c.serve.allowed_origins.iter().map(|o| o.as_str()))),
    },
    Key {
        table: "serve",
        name: "trusted_proxies",
        readers: &[Serve],
        read: |file, item, config| {
            if let Some(proxies) = file.trusted_proxies(item) {
                config.serve.trusted_proxies = proxies;
            }
        },
        write: |c| {
            let proxies: Vec<String> = c
                .serve
                .trusted_proxies
                .iter()
                .map(|b| b.to_string())
                .collect();
            Some(list(proxies.iter().map(String::as_str)))
        },
    },
    Key {
        table: "serve",
        name: "surfaces",
        readers: &[Serve],
        read: |file, item, config| {
            if let Some(surfaces) = file.surfaces(item) {
                config.serve.surfaces = surfaces;
            }
        },
        write: |c| Some(list(c.serve.surfaces.iter().map(|s| s.as_str()))),
    },
];

/// The keys and the tables (`[name]`) of later releases, each with its release: an error that names the release, not an
/// unknown key (docs/spec/config.md#errors). An empty table sets nothing, so it is no error: `init` of a later release
/// writes it with commented keys only.
pub(super) const LATER: &[(&str, &str)] = &[
    ("collect.marked", "v0.5"),
    ("serve.url", "v0.9"),
    ("[search]", "v0.9"),
];

/// The tables that hold a key of this build, each once, in the order of `KEYS`.
pub(super) fn tables() -> Vec<&'static str> {
    let mut tables: Vec<&str> = KEYS.iter().map(|k| k.table).collect();
    tables.dedup();
    tables
}

/// The row of the key `name` of `table`.
pub(super) fn find(table: &str, name: &str) -> Option<&'static Key> {
    KEYS.iter().find(|k| k.table == table && k.name == name)
}

/// The names that `table` can hold, now or in a later release, for "did you mean".
pub(super) fn names(table: &str) -> Vec<&'static str> {
    let now = KEYS.iter().filter(|k| k.table == table).map(|k| k.name);
    let later = LATER.iter().filter_map(|(path, _)| {
        let (t, name) = path.trim_matches(['[', ']']).split_once('.')?;
        (t == table).then_some(name)
    });
    let inner = tables()
        .into_iter()
        .filter_map(|t| t.strip_prefix(table)?.strip_prefix('.'));
    now.chain(inner).chain(later).collect()
}

/// The default of the key at `path` as the file writes it, with no quotes; `None` for a path that is no key of `KEYS`
/// and for `memory`, which has no default.
pub(super) fn default_text(path: &str) -> Option<String> {
    let text = value(path, &Config::default())?;
    Some(text.trim_matches('"').to_owned())
}

/// The value of the key at `path` in `config`, as the file writes it.
pub(super) fn value(path: &str, config: &Config) -> Option<String> {
    let key = KEYS.iter().find(|k| k.path() == path)?;
    (key.write)(config)
}

/// Whether the service `service` reads the key at `path`; the whole file (`None`) reads every key.
pub(super) fn reads(service: Option<Service>, path: &str) -> bool {
    service.is_none_or(|s| KEYS.iter().any(|k| k.path() == path && k.read_by(s)))
}

/// A string of TOML. JSON writes a subset of its basic strings for every text without the character DEL, which no value
/// of a checked file holds.
fn string(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

fn list<'a>(items: impl Iterator<Item = &'a str>) -> String {
    let items: Vec<String> = items.map(string).collect();
    format!("[{}]", items.join(", "))
}

fn urls(relays: &[RelayUrl]) -> String {
    list(relays.iter().map(RelayUrl::as_str))
}

/// `[census] directories` as a list of inline tables.
fn directories(list: &[Directory]) -> String {
    let entry = |d: &Directory| {
        let [name, url, path] = [&d.name, &d.url, &d.path].map(|text| string(text));
        format!("{{ name = {name}, url = {url}, path = {path} }}")
    };
    format!(
        "[{}]",
        list.iter().map(entry).collect::<Vec<_>>().join(", ")
    )
}

/// `[collect.kinds]` as an inline table, so that every key is one line under the header of its table: the numbers and
/// the ranges by their first kind, then the classes, then `encrypted` when it is not at its default.
fn kind_rules(k: &kinds::Kinds) -> String {
    let mut rules: Vec<&Rule> = k.rules.iter().collect();
    rules.sort_by_key(|r| (r.left.span().is_none(), r.left.span(), r.left.key()));
    if k.encrypted.level != Level::Lean {
        rules.push(&k.encrypted);
    }
    let rules: Vec<String> = rules
        .iter()
        .map(|r| format!("{} = {}", r.left.key(), string(kinds::level_name(r.level))))
        .collect();
    if rules.is_empty() {
        "{}".to_owned()
    } else {
        format!("{{ {} }}", rules.join(", "))
    }
}
