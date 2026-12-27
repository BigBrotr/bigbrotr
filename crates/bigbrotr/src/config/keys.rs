//! The one table of the keys of `bigbrotr.toml` that this build reads (docs/spec/config.md#reload): for each key the
//! services that read it, how the file gives its value and how a file writes it. The parser, the start of a role, the
//! file and the hash of a role, `config check` and `schema config` take the keys from here, so a key without a row
//! exists for none of them.

use std::collections::HashMap;

use bigbrotr_core::Level;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_net::walk::PAGE_START;
use bigbrotr_store::ops::backup::verify::LATE_DAYS;
use serde_json::Value;

use super::kinds::{self, Rule};
use super::{
    Config, Connections, Cores, Directory, DiskFreeMin, File, Item, NEW_CONNECTIONS_MAX, PAGE_MOST,
    Part, Quantity, REQUESTS_MAX, Relays, size,
};
use bigbrotr_core::service::Service;

use crate::key::npub_text as npub;

/// The services of the release `compose.yaml` that have a file in `deploy/roles/`, in the order in which they start.
/// serve reads every key, because it shows the file, so no row but those of `[serve]` names it.
pub(crate) const INSTALLED: [Service; 5] = [
    Service::Migrate,
    Service::Collect,
    Service::Census,
    Service::Maintain,
    Service::Serve,
];

/// One key of the file.
#[derive(Clone, Copy)]
pub(crate) struct Key {
    pub(super) table: &'static str,
    pub(super) name: &'static str,
    /// The release that added it, as docs/spec/config.md names it: `v0.5` is a stage before the first release `0.1.0`,
    /// a key of a later release has its version, `0.2.0`.
    pub(super) release: &'static str,
    /// The values that it takes, in the words of the column "Type" of docs/spec/config.md.
    pub(super) takes: &'static str,
    /// What the number of its value counts; `None` for a value that is no quantity.
    pub(super) unit: Option<&'static str>,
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

    /// The services that read it.
    pub(super) fn services(&self) -> impl Iterator<Item = Service> {
        let others = self.readers.iter().filter(|s| **s != Service::Serve);
        others.copied().chain([Service::Serve])
    }

    pub(super) fn read_by(&self, service: Service) -> bool {
        self.services().any(|s| s == service)
    }
}

/// What a level is, for `default` and the rules of `[collect.kinds]`.
pub(super) const LEVEL: &str = r#"level: `"full"`, `"lean"`, `"meta"` or `"skip"`"#;

/// The path of the one key that a file must set (docs/spec/config.md#rules).
pub(super) const REQUIRED: &str = "resources.memory";

use Service::{Census, Collect, Maintain, Migrate, Serve};

/// A key of `[resources.memory_parts]`. The three services that take a number from the split read all six, because each
/// part follows the others.
macro_rules! part {
    ($name:literal, $part:expr, $takes:literal) => {
        Key {
            table: "resources.memory_parts",
            name: $name,
            release: "v0.6",
            takes: $takes,
            unit: Some("bytes"),
            readers: &[Collect, Maintain, Migrate],
            read: |file, item, config| {
                if let Some(bytes) = file.memory_part($part, item) {
                    config.memory_parts[$part.at()] = bytes;
                }
            },
            write: |c| {
                let bytes = c.memory_parts[$part.at()];
                Some(string(&bytes.map_or_else(|| "auto".to_owned(), size::text)))
            },
        }
    };
}

/// In the order of docs/spec/config.md#reload, the order of the file of a role.
pub(crate) const KEYS: &[Key] = &[
    Key {
        table: "collect",
        name: "relays",
        release: "v0.1",
        takes: r#"array of URLs, or `"discovered"`"#,
        unit: None,
        readers: &[Collect, Census, Maintain, Migrate],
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
        release: "v0.1",
        takes: r#"array of `"clearnet"`, `"tor"`"#,
        unit: None,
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
        release: "v0.2",
        takes: r#"`"all"`, a date `"YYYY-MM-DD"`, a duration (`"180 days"`), or `"none"`"#,
        unit: Some("days, months or years"),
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
        release: "v0.4",
        takes: r#"`"off"`, a duration in months or years (`"18 months"`), or a size (`"400GB"`)"#,
        unit: Some("months, years or bytes"),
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
        release: "v0.3",
        takes: r#"`"all"` or `"off"`"#,
        unit: None,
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
        release: "v0.3",
        takes: LEVEL,
        unit: None,
        readers: &[Collect, Census, Maintain, Migrate],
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
        release: "v0.3",
        takes: "table: rule → level",
        unit: None,
        readers: &[Collect, Census, Maintain, Migrate],
        read: |file, item, config| {
            if let Some(rules) = file.table("collect.kinds", item) {
                file.kind_rules(rules, &mut config.kinds);
            }
        },
        write: |c| Some(kind_rules(&c.kinds)),
    },
    Key {
        table: "collect",
        name: "content_max",
        release: "v0.5",
        takes: r#"`"none"`, or a size, `"1KiB"` to `"512KiB"`"#,
        unit: Some("bytes"),
        readers: &[Collect, Census, Maintain],
        read: |file, item, config| {
            if let Some(most) = file.content_max(item) {
                config.kinds.content_max = most;
            }
        },
        write: |c| Some(string(&kinds::content_max(c.kinds.content_max))),
    },
    Key {
        table: "collect",
        name: "max_event_size",
        release: "v0.1",
        takes: r#"size, `"1KiB"` to `"512KiB"`"#,
        unit: Some("bytes"),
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
        release: "v0.5",
        takes: r#"`"off"` or `"on"`"#,
        unit: None,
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
        release: "v0.4",
        takes: "one line of text, at most 64 characters",
        unit: None,
        readers: &[Collect, Census, Maintain],
        read: |file, item, config| config.identity.name = file.identity_name(item),
        write: |c| c.identity.name.as_deref().map(string),
    },
    Key {
        table: "identity",
        name: "contact",
        release: "v0.5",
        takes: r"a URI: `https:`, `mailto:` or `nostr:npub1…`, at most 200 characters of visible ASCII without `(`, `)` and `\`",
        unit: None,
        readers: &[Collect, Census, Maintain],
        read: |file, item, config| config.identity.contact = file.contact(item),
        write: |c| c.identity.contact.as_deref().map(string),
    },
    Key {
        table: "identity",
        name: "nip05",
        release: "v0.5",
        takes: "a NIP-05 identifier in lower case",
        unit: None,
        readers: &[Collect, Census, Maintain],
        read: |file, item, config| config.identity.nip05 = file.nip05(item),
        write: |c| c.identity.nip05.as_deref().map(string),
    },
    Key {
        table: "identity",
        name: "licence",
        release: "v0.4",
        takes: "an SPDX identifier (`CC0-1.0`, `CC-BY-4.0`) of the SPDX License List in the binary, without the deprecated ones",
        unit: None,
        readers: &[],
        read: |file, item, config| config.identity.licence = file.licence(item),
        write: |c| c.identity.licence.as_deref().map(string),
    },
    Key {
        table: "resources",
        name: "memory",
        release: "v0.1",
        takes: r#"size, at least what the services need together: `"3GB"` at the default keys"#,
        unit: Some("bytes"),
        readers: &[Collect, Maintain, Migrate],
        read: |file, item, config| config.memory = file.size("resources.memory", item, "11GB"),
        write: |c| c.memory.map(|bytes| string(&size::text(bytes))),
    },
    Key {
        table: "resources",
        name: "cores",
        release: "v0.3",
        takes: r#"`"auto"` or a whole number from 1"#,
        unit: Some("cores"),
        readers: &[Collect, Maintain, Migrate],
        read: |file, item, config| {
            if let Some(cores) = file.cores(item) {
                config.cores = cores;
            }
        },
        write: |c| {
            Some(match c.cores {
                Cores::Auto => string("auto"),
                Cores::Fixed(n) => n.to_string(),
            })
        },
    },
    Key {
        table: "resources",
        name: "connections",
        release: "v0.1",
        takes: r#"`"auto"` or an integer"#,
        unit: Some("sockets"),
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
        release: "v0.2",
        takes: r#"`"auto"`, a size (`"200GB"`), or a percent (`"10%"` to `"50%"`)"#,
        unit: Some("bytes or percent"),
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
        release: "v0.2",
        takes: r#"rate (`"5MB/s"`), `"0"` = no limit"#,
        unit: Some("bytes per second"),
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
        release: "v0.3",
        takes: r#"size (`"500GB"`), `"0"` = no limit"#,
        unit: Some("bytes per month"),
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
        release: "v0.3",
        takes: "a whole number from 1 to 1,000",
        unit: Some("connections per second"),
        readers: &[Collect, Census],
        read: |file, item, config| {
            let key = "resources.new_connections_per_second";
            let what = "new connections a second";
            if let Some(n) = file.count(key, item, what, 1..=NEW_CONNECTIONS_MAX) {
                config.new_connections_per_second = n;
            }
        },
        write: |c| Some(c.new_connections_per_second.to_string()),
    },
    Key {
        table: "resources",
        name: "requests_per_minute",
        release: "v0.3",
        takes: "a whole number from 1 to 120",
        unit: Some("requests per minute"),
        readers: &[Collect],
        read: |file, item, config| {
            let key = "resources.requests_per_minute";
            let what = "requests a minute to one host";
            if let Some(n) = file.count(key, item, what, 1..=REQUESTS_MAX) {
                config.requests_per_minute = n;
            }
        },
        write: |c| Some(c.requests_per_minute.to_string()),
    },
    Key {
        table: "resources",
        name: "page_max",
        release: "v0.3",
        takes: "a whole number from 500 to 10,000",
        unit: Some("events"),
        readers: &[Collect],
        read: |file, item, config| {
            let key = "resources.page_max";
            if let Some(n) = file.count(key, item, "events", PAGE_START..=PAGE_MOST) {
                config.page_max = n;
            }
        },
        write: |c| Some(c.page_max.to_string()),
    },
    Key {
        table: "resources",
        name: "own_hosts",
        release: "v0.6",
        takes: "array of host names, each as in the URLs of its relays, with no port",
        unit: None,
        readers: &[Collect, Census],
        read: |file, item, config| {
            if let Some(hosts) = file.own_hosts(item) {
                config.own_hosts = hosts;
            }
        },
        write: |c| Some(list(c.own_hosts.names())),
    },
    Key {
        table: "resources",
        name: "quiet_hour",
        release: "v0.3",
        takes: r#"a time of the day, `"HH:MM"` in UTC or `"HH:MM+HH:MM"` with an offset from it"#,
        unit: None,
        readers: &[Maintain],
        read: |file, item, config| {
            if let Some(hour) = file.quiet_hour(item) {
                config.quiet_hour = hour;
            }
        },
        write: |c| Some(string(&c.quiet_hour.to_string())),
    },
    Key {
        table: "resources",
        name: "arrivals",
        release: "v0.5",
        takes: r#"`"7 days"` to `"3650 days"`"#,
        unit: Some("days"),
        readers: &[Maintain],
        read: |file, item, config| {
            // From a week, which is a partition.
            if let Some(days) = file.days(item, "arrivals", 7, "sort=arrived_ms goes back") {
                config.arrivals = days;
            }
        },
        write: |c| Some(string(&format!("{} days", c.arrivals))),
    },
    Key {
        table: "resources",
        name: "backups",
        release: "v0.6",
        takes: r#"`"33 days"` to `"3650 days"`"#,
        unit: Some("days"),
        readers: &[Maintain],
        read: |file, item, config| {
            if let Some(days) = file.days(item, "backups", LATE_DAYS, "a backup is kept") {
                config.backups = days;
            }
        },
        write: |c| Some(string(&format!("{} days", c.backups))),
    },
    part!(
        "clickhouse",
        Part::ClickHouse,
        r#"`"auto"` or a size, at least `"1GiB"`"#
    ),
    part!(
        "collect",
        Part::Collect,
        r#"`"auto"` or a size, at least `"790MB"`"#
    ),
    part!(
        "postgres",
        Part::Postgres,
        r#"`"auto"` or a size, at least `"192MiB"`"#
    ),
    part!(
        "serve",
        Part::Serve,
        r#"`"auto"` or a size, at least `"64MiB"`"#
    ),
    part!(
        "census",
        Part::Census,
        r#"`"auto"` or a size, at least `"32MiB"`"#
    ),
    part!(
        "maintain",
        Part::Maintain,
        r#"`"auto"` or a size, at least `"32MiB"`"#
    ),
    Key {
        table: "census",
        name: "canary",
        release: "v0.3",
        takes: "array of URLs, clearnet",
        unit: None,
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
        release: "v0.5",
        takes: "array of `{ name, url, path }`",
        unit: None,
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
        release: "v0.5",
        takes: "boolean",
        unit: None,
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
        release: "v0.5",
        takes: "path to a `.mmdb` file",
        unit: None,
        readers: &[Census, Collect, Maintain, Migrate],
        read: |file, item, config| {
            config.census.geo_database = file.database("census.geo_database", item);
        },
        write: |c| Some(string(c.census.geo_database.as_deref().unwrap_or(""))),
    },
    Key {
        table: "census",
        name: "asn_database",
        release: "v0.5",
        takes: "path to a `.mmdb` file",
        unit: None,
        readers: &[Census, Collect, Maintain, Migrate],
        read: |file, item, config| {
            config.census.asn_database = file.database("census.asn_database", item);
        },
        write: |c| Some(string(c.census.asn_database.as_deref().unwrap_or(""))),
    },
    Key {
        table: "census.publish",
        name: "enabled",
        release: "v0.5",
        takes: "boolean",
        unit: None,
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
        release: "v0.5",
        takes: "array of URLs",
        unit: None,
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
        release: "v0.5",
        takes: "path",
        unit: None,
        readers: &[Census],
        read: |file, item, config| config.publish.key_file = file.key_file(item),
        write: |c| Some(string(c.publish.key_file.as_deref().unwrap_or(""))),
    },
    Key {
        table: "census.publish",
        name: "extended",
        release: "v0.5",
        takes: "boolean",
        unit: None,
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
        release: "v0.5",
        takes: r#"string: `"auto"`, a 2-character geohash, or `""`"#,
        unit: None,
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
        release: "v0.10",
        takes: "array of keys (`npub1…` or hex)",
        unit: None,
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
        release: "v0.10",
        takes: "boolean",
        unit: None,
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
        release: "v0.10",
        takes: "array of URLs",
        unit: None,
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
        release: "v0.6",
        takes: r#"`"private"` or `"public"`"#,
        unit: None,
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
        release: "v0.6",
        takes: "array of origins",
        unit: None,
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
        release: "v0.6",
        takes: "array of addresses or CIDR blocks",
        unit: None,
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
        release: "v0.6",
        takes: r#"array of `"web"`, `"api"`, `"relay"`, at least one"#,
        unit: None,
        readers: &[Serve, Census, Collect, Maintain, Migrate],
        read: |file, item, config| {
            if let Some(surfaces) = file.surfaces(item) {
                config.serve.surfaces = surfaces;
            }
        },
        write: |c| Some(list(c.serve.surfaces.iter().map(|s| s.as_str()))),
    },
    Key {
        table: "serve",
        name: "url",
        release: "v0.9",
        takes: "a `ws` or `wss` URL, or absent",
        unit: None,
        readers: &[Serve, Census, Collect],
        read: |file, item, config| config.serve.url = file.serve_url(item),
        write: |c| c.serve.url.as_ref().map(|url| string(url.as_str())),
    },
    Key {
        table: "search",
        name: "enabled",
        release: "v0.9",
        takes: "boolean",
        unit: None,
        readers: &[Maintain],
        read: |file, item, config| {
            if let Some(flag) = file.flag("search.enabled", item) {
                config.search.enabled = flag;
            }
        },
        write: |c| Some(c.search.enabled.to_string()),
    },
    Key {
        table: "search",
        name: "kinds",
        release: "v0.9",
        takes: r#"`"text"`, `"all"`, or an array of kinds and ranges"#,
        unit: None,
        readers: &[Maintain],
        read: |file, item, config| {
            if let Some(kinds) = file.search_kinds(item) {
                config.search.kinds = kinds;
            }
        },
        write: |c| Some(c.search.kinds.to_string()),
    },
    Key {
        table: super::ALERTS,
        name: "notify",
        release: "v0.6",
        takes: r#"`"action"` or `"all"`"#,
        unit: None,
        readers: &[Maintain],
        read: |file, item, config| {
            if let Some(notify) = file.notify(item) {
                config.notify = notify;
            }
        },
        write: |c| Some(string(c.notify.word())),
    },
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

/// The names that `table` can hold, for "did you mean".
pub(super) fn names(table: &str) -> Vec<&'static str> {
    let now = KEYS.iter().filter(|k| k.table == table).map(|k| k.name);
    let inner = tables()
        .into_iter()
        .filter_map(|t| t.strip_prefix(table)?.strip_prefix('.'));
    now.chain(inner).collect()
}

/// The default of the key at `path` as the file writes it, with no quotes; `None` for a path that is no key of `KEYS`
/// and for `memory`, which has no default.
pub(super) fn default_text(path: &str) -> Option<String> {
    let text = value(path, super::defaults())?;
    Some(text.trim_matches('"').to_owned())
}

/// The value of the key at `path` in `config`, as the file writes it.
pub(super) fn value(path: &str, config: &Config) -> Option<String> {
    let key = KEYS.iter().find(|k| k.path() == path)?;
    (key.write)(config)
}

/// The value of `key` in `config` as JSON, in the words of the file; `null` for a key that is not set.
pub(super) fn json(key: &Key, config: &Config) -> Value {
    let line = (key.write)(config).map(|text| format!("value = {text}"));
    line.and_then(|line| toml::from_str::<HashMap<String, Value>>(&line).ok())
        .and_then(|mut table| table.remove("value"))
        .unwrap_or_default()
}

/// Whether the service `service` reads the key at `path`; the whole file (`None`) reads every key.
pub(super) fn reads(service: Option<Service>, path: &str) -> bool {
    service.is_none_or(|s| KEYS.iter().any(|k| k.path() == path && k.read_by(s)))
}

/// A string of TOML. JSON writes a subset of its basic strings for every text without the character DEL, which no value
/// of a checked file holds.
fn string(text: &str) -> String {
    Value::from(text).to_string()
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
