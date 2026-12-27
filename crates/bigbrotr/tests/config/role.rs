//! What each service takes from the configuration (docs/spec/config.md#reload): the table of the keys against the
//! configuration type and against the table of the specification, the start of a role, its file and its hash. The
//! module `role_tests` of `crates/bigbrotr/src/config/mod.rs`; the exit codes and the log lines of a start are the
//! process tests of `tests/config.rs`.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use bigbrotr_query::config::ConfigDoc;
use bigbrotr_serve::settings::Settings;
use bigbrotr_store::applied::Loaded;
use sha2::{Digest, Sha256};

use super::check_tests::fixture;
use super::keys::{self, KEYS};
use super::kinds::Search;
use super::rank::RankPublish;
use super::role::{Given, for_role, role_file, role_hash, shown_file};
use super::{Census, Config, File, Finding, Identity, Publish, Rank, Service, Split, kinds};
use crate::date::today;
use crate::maintain;

const SERVICES: [(Service, &str); 5] = [
    (Service::Migrate, "migrate"),
    (Service::Collect, "collect"),
    (Service::Census, "census"),
    (Service::Maintain, "maintain"),
    (Service::Serve, "serve"),
];

/// A value of each key that is not its default, as the file writes it.
pub(super) const SET: [(&str, &str); 54] = [
    (
        "collect.relays",
        "[\"wss://b.example.com\", \"wss://a.example.com/%22x\", \"wss://[2606:4700::1]:8443\"]",
    ),
    ("collect.networks", "[\"clearnet\", \"tor\"]"),
    ("collect.since", "\"180 days\""),
    ("collect.keep", "\"18 months\""),
    ("collect.provenance", "\"off\""),
    ("collect.default", "\"meta\""),
    (
        "collect.kinds",
        "{ \"9\" = \"meta\", \"10002\" = \"full\", \"30000-30099\" = \"skip\", replaceable = \"full\", encrypted = \"skip\" }",
    ),
    ("collect.content_max", "\"16KiB\""),
    ("collect.max_event_size", "\"256KiB\""),
    ("collect.auth", "\"on\""),
    ("identity.name", "\"Example \\\"Observatory\\\"\""),
    ("identity.contact", "\"mailto:ops@example.org\""),
    ("identity.nip05", "\"_@example.org\""),
    ("identity.licence", "\"CC0-1.0\""),
    ("resources.memory", "\"12500MB\""),
    ("resources.cores", "3"),
    ("resources.connections", "64"),
    ("resources.disk_free_min", "\"15%\""),
    ("resources.bandwidth", "\"0\""),
    ("resources.transfer_per_month", "\"10TB\""),
    ("resources.new_connections_per_second", "7"),
    ("resources.requests_per_minute", "30"),
    ("resources.page_max", "1000"),
    ("resources.own_hosts", "[\"relays.example.com\"]"),
    ("resources.quiet_hour", "\"04:30-03:30\""),
    ("resources.arrivals", "\"60 days\""),
    ("resources.backups", "\"90 days\""),
    ("resources.memory_parts.clickhouse", "\"5GB\""),
    ("resources.memory_parts.collect", "\"2GB\""),
    ("resources.memory_parts.postgres", "\"300MB\""),
    ("resources.memory_parts.serve", "\"200MB\""),
    ("resources.memory_parts.census", "\"100MB\""),
    ("resources.memory_parts.maintain", "\"90MB\""),
    ("census.canary", "[\"wss://c.example.com\"]"),
    (
        "census.directories",
        "[{ name = \"watch\", url = \"https://api.example.org/online?key=\\\"1\\\"\", path = \"$.relays\" }]",
    ),
    ("census.write_probe", "true"),
    ("census.geo_database", "\"geo/Country.mmdb\""),
    ("census.asn_database", "\"geo/ASN.mmdb\""),
    ("census.publish.enabled", "true"),
    ("census.publish.relays", "[\"wss://p.example.com\"]"),
    ("census.publish.key_file", "\"secrets/monitor_key\""),
    ("census.publish.extended", "true"),
    ("census.publish.vantage", "\"u0\""),
    (
        "rank.seeds",
        "[\"3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d\"]",
    ),
    ("rank.publish.enabled", "true"),
    ("rank.publish.relays", "[\"wss://r.example.com\"]"),
    ("serve.access", "\"public\""),
    ("serve.allowed_origins", "[\"https://App.example.org:443\"]"),
    ("serve.trusted_proxies", "[\"10.0.0.5\", \"2001:db8::/32\"]"),
    ("serve.surfaces", "[\"api\"]"),
    ("serve.url", "\"wss://own.example.org/relay\""),
    ("search.enabled", "false"),
    ("search.kinds", "[1, \"30000-30009\"]"),
    ("alerts.notify", "\"all\""),
];

/// Each field of `Config` with its value. The pattern names every field, so a new field does not compile until it is
/// here, and then a key must set it.
fn fields(config: &Config) -> BTreeMap<&'static str, String> {
    let Config {
        relays,
        networks,
        since,
        keep,
        provenance,
        kinds: levels,
        max_event_size,
        auth,
        identity:
            Identity {
                name,
                contact,
                nip05,
                licence,
            },
        census:
            Census {
                canary,
                directories,
                write_probe,
                geo_database,
                asn_database,
            },
        publish:
            Publish {
                enabled,
                relays: publish_relays,
                key_file,
                extended,
                vantage,
            },
        rank:
            Rank {
                seeds: rank_seeds,
                publish:
                    RankPublish {
                        enabled: rank_enabled,
                        relays: rank_relays,
                    },
            },
        serve:
            Settings {
                access,
                allowed_origins,
                trusted_proxies,
                surfaces,
                url,
            },
        memory,
        memory_parts: [clickhouse, collect, postgres, of_serve, of_census, maintain],
        disk_free_min,
        bandwidth,
        transfer_per_month,
        connections,
        new_connections_per_second,
        requests_per_minute,
        page_max,
        own_hosts,
        search: Search {
            enabled: search,
            kinds: search_kinds,
        },
        cores,
        quiet_hour,
        notify,
        arrivals,
        backups,
    } = config;
    // The line of a rule is where it stands, not what it says.
    let mut rules: Vec<String> = levels.rules.iter().map(kinds::text).collect();
    rules.sort();
    rules.push(kinds::text(&levels.encrypted));
    BTreeMap::from([
        ("relays", format!("{relays:?}")),
        ("networks", format!("{networks:?}")),
        ("since", format!("{since:?}")),
        ("keep", format!("{keep:?}")),
        ("provenance", format!("{provenance:?}")),
        ("default", kinds::text(&levels.default)),
        ("kinds", rules.join(", ")),
        ("content_max", format!("{:?}", levels.content_max)),
        ("own_hosts", format!("{own_hosts:?}")),
        ("arrivals", format!("{arrivals:?}")),
        ("backups", format!("{backups:?}")),
        ("max_event_size", format!("{max_event_size:?}")),
        ("name", format!("{name:?}")),
        ("auth", format!("{auth:?}")),
        ("contact", format!("{contact:?}")),
        ("nip05", format!("{nip05:?}")),
        ("licence", format!("{licence:?}")),
        ("directories", format!("{directories:?}")),
        ("write_probe", format!("{write_probe:?}")),
        ("geo_database", format!("{geo_database:?}")),
        ("asn_database", format!("{asn_database:?}")),
        ("enabled", format!("{enabled:?}")),
        ("publish_relays", format!("{publish_relays:?}")),
        ("key_file", format!("{key_file:?}")),
        ("extended", format!("{extended:?}")),
        ("vantage", format!("{vantage:?}")),
        ("canary", format!("{canary:?}")),
        ("rank_seeds", format!("{rank_seeds:?}")),
        ("rank_enabled", format!("{rank_enabled:?}")),
        ("rank_relays", format!("{rank_relays:?}")),
        ("access", format!("{access:?}")),
        ("allowed_origins", format!("{allowed_origins:?}")),
        ("trusted_proxies", format!("{trusted_proxies:?}")),
        ("surfaces", format!("{surfaces:?}")),
        ("url", format!("{url:?}")),
        ("memory", format!("{memory:?}")),
        ("part of clickhouse", format!("{clickhouse:?}")),
        ("part of collect", format!("{collect:?}")),
        ("part of postgres", format!("{postgres:?}")),
        ("part of serve", format!("{of_serve:?}")),
        ("part of census", format!("{of_census:?}")),
        ("part of maintain", format!("{maintain:?}")),
        ("disk_free_min", format!("{disk_free_min:?}")),
        ("bandwidth", format!("{bandwidth:?}")),
        ("transfer_per_month", format!("{transfer_per_month:?}")),
        ("connections", format!("{connections:?}")),
        (
            "new_connections_per_second",
            format!("{new_connections_per_second:?}"),
        ),
        ("requests_per_minute", format!("{requests_per_minute:?}")),
        ("page_max", format!("{page_max:?}")),
        ("search", format!("{search:?}")),
        ("search_kinds", format!("{search_kinds:?}")),
        ("cores", format!("{cores:?}")),
        ("quiet_hour", format!("{quiet_hour:?}")),
        ("notify", format!("{notify:?}")),
    ])
}

/// The fields of `config` that are not at their default.
fn changed(config: &Config) -> BTreeSet<&'static str> {
    let default = fields(&Config::default());
    let differs = |(name, value): &(&'static str, String)| default[name] != *value;
    let now = fields(config).into_iter();
    now.filter(differs).map(|(name, _)| name).collect()
}

pub(super) fn write(name: &str, text: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bigbrotr-role-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{name}.toml"));
    std::fs::write(&path, text).unwrap();
    path
}

/// `for_role` with the seed list fixture at 3.0 M events a day.
fn start(service: Service, name: &str, text: &str) -> Result<super::Start, Vec<Finding>> {
    let seeds = fixture(3_000_000);
    for_role(&write(name, text), service, today(), Some(Ok(seeds)))
}

/// The configuration of a whole file, with no check across keys.
fn whole(name: &str, text: &str) -> Config {
    let mut file = File::read(&write(name, text), today(), None);
    let config = file.config();
    config.unwrap_or_else(|| panic!("{name}: {:?}", file.errors))
}

/// The one key with no default.
const MEMORY: (&str, &str) = ("resources.memory", "\"13GB\"");

/// The configuration of the file `name` whose one key is `path`; a whole file needs `memory` too, which is then taken
/// away.
fn alone(name: &str, path: &str, value: &str) -> Config {
    if path == MEMORY.0 {
        return whole(name, &toml(&[(path, value)]));
    }
    let config = whole(name, &toml(&[(path, value), MEMORY]));
    Config {
        memory: None,
        ..config
    }
}

/// A file with the lines `set`, each under its table.
pub(super) fn toml(set: &[(&str, &str)]) -> String {
    let mut text = String::new();
    for table in keys::tables() {
        text.push_str(&format!("[{table}]\n"));
        for (path, value) in set {
            let name = path.strip_prefix(&format!("{table}."));
            if let Some(name) = name.filter(|name| !name.contains('.')) {
                text.push_str(&format!("{name} = {value}\n"));
            }
        }
    }
    text
}

/// `v0.10` as (0, 10).
fn release(text: &str) -> (u32, u32) {
    let (major, minor) = text.trim_start_matches('v').split_once('.').unwrap();
    (major.parse().unwrap(), minor.parse().unwrap())
}

/// The release whose keys the parser reads, all but the ones of `keys::LATER`.
const OF_THIS_BUILD: (u32, u32) = (0, 5);

/// The table of docs/spec/config.md#reload: for each key the services that read it in this release. A key is its path
/// (`collect.relays`), or its table alone (`[census]`) for a row of the whole table.
fn table_of_the_spec() -> Vec<(String, BTreeSet<String>)> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/spec/config.md");
    let text = std::fs::read_to_string(path).unwrap();
    let part = text.split("| Key | Effect | Read by |").nth(1).unwrap();
    let mut rows = Vec::new();
    for line in part.lines().skip(2).take_while(|l| l.starts_with('|')) {
        let cells: Vec<&str> = line.split('|').map(str::trim).collect();
        let readers: BTreeSet<String> = cells[3]
            .split(", ")
            .filter(|reader| *reader != "—")
            .filter_map(|reader| match reader.split_once(" (from ") {
                Some((name, from)) => {
                    let from = release(from.trim_end_matches(')'));
                    (from <= OF_THIS_BUILD).then_some(name)
                }
                None => Some(reader),
            })
            .map(str::to_owned)
            .collect();
        let mut table = String::new();
        for name in cells[1].split('`').skip(1).step_by(2) {
            let key = match name.strip_prefix('[').map(|n| n.split_once(']').unwrap()) {
                // `[collect.kinds]` is a key of `[collect]`, `[census]` a table.
                Some((path, "")) => path.to_owned(),
                Some((of, name)) => {
                    of.clone_into(&mut table);
                    format!("{of}.{}", name.trim())
                }
                // `contact` after `[identity] name`: the same table; else the one table that has the name.
                None if !table.is_empty() => format!("{table}.{name}"),
                None => {
                    let known = KEYS.iter().map(|k| k.path());
                    known
                        .into_iter()
                        .find(|p| p.ends_with(&format!(".{name}")))
                        .unwrap_or_else(|| panic!("no table holds the key {name}"))
                }
            };
            rows.push((key, readers.clone()));
        }
    }
    assert!(rows.len() >= 25, "{rows:?}");
    rows
}

/// Property: every field of the configuration type is set by a key of the table, and the table in the code equals the
/// one of the specification: each key has the readers of its row, and each row names a key. A changed key changes the file of the services of its row and of no other; a comment, the order of the keys,
/// another spelling of a value and a default that is written out change none. Source of truth: the fields of `Config`,
/// which the pattern in `fields` names with no `..`, and the table of docs/spec/config.md#reload, read from the text.
#[test]
fn role_files_follow_the_table() {
    let mut set_by_a_key = BTreeSet::new();
    for (path, value) in SET {
        let fields = changed(&alone("follow-table", path, value));
        assert_eq!(fields.len(), 1, "{path} sets {fields:?}");
        set_by_a_key.extend(fields);
    }
    let every: BTreeSet<&str> = fields(&Config::default()).into_keys().collect();
    assert_eq!(every, set_by_a_key, "a field that no key sets");
    let sampled: BTreeSet<String> = SET.iter().map(|(path, _)| (*path).to_owned()).collect();
    let known: BTreeSet<String> = KEYS.iter().map(keys::Key::path).collect();
    assert_eq!(known, sampled, "a key that the parser accepts");

    let spec = table_of_the_spec();
    for key in KEYS {
        let path = key.path();
        let readers: BTreeSet<String> = SERVICES
            .iter()
            .filter(|(service, _)| key.readers.contains(service))
            .map(|(_, name)| (*name).to_owned())
            .collect();
        let rows: Vec<_> = spec
            .iter()
            .filter(|(p, _)| *p == path || (p == key.table && p != "collect"))
            .collect();
        assert_eq!(rows.len(), 1, "{path} has one row: {rows:?}");
        assert_eq!(rows[0].1, readers, "{path}");
    }
    for (path, _) in &spec {
        let is_key = KEYS.iter().any(|k| k.path() == *path || k.table == path);
        assert!(is_key, "{path}");
    }

    let files = |config: &Config| SERVICES.map(|(service, _)| role_file(config, service));
    let default = files(&Config::default());
    assert_eq!(default, ["", "", "", "", ""], "no key at its default");
    for (path, value) in SET {
        let config = alone("follow-table", path, value);
        let key = KEYS.iter().find(|k| k.path() == path).unwrap();
        for ((service, name), (file, before)) in
            SERVICES.iter().zip(files(&config).iter().zip(&default))
        {
            let reads = key.readers.contains(service);
            assert_eq!(file != before, reads, "{path}: {name}");
        }
    }
    let one = "[collect]\nrelays = [\"wss://a.example.com\"]\nsince = \"1 year\"\n[resources]\nmemory = \"6GB\"\n";
    let same = "# another day\n[resources] # the host\nmemory = \"6000MB\"\nbandwidth = \"5000KB/s\"\n\
                connections = \"auto\"\n[census]\ncanary = []\n[collect]\nsince = \"1 years\"\nprovenance = \"all\"\n\
                networks = [\"clearnet\", \"clearnet\"]\nrelays = [\"WSS://A.example.com:443/\"]\n[collect.kinds]\n\
                encrypted = \"lean\"\n";
    assert_eq!(files(&whole("one", one)), files(&whole("same", same)));
}

/// Property: with every key at a value that is not its default, each service starts from the value of the file for each
/// key of its rows and from the default for every other one, the same from its own file and from the whole file; the
/// file of the census has no `memory`; a value that a service does not read may be wrong, and a key that no service
/// reads stops each. Source of truth: the values of `SET`, read with no service, and `Config::default`, compared field by
/// field with the readers of the table of docs/spec/config.md#reload.
#[test]
fn role_starts_from_its_keys() {
    let text = toml(&SET);
    let whole = whole("every-key", &text);
    let default = Config::default();
    assert_eq!(changed(&whole).len(), SET.len(), "every key is set");
    let spec = table_of_the_spec();
    // The row of a key, or the one of its whole table (`[census]`).
    let row = |path: &str| {
        let table = path.rsplit_once('.').unwrap().0;
        let of = |name: &str| spec.iter().find(|(p, _)| p == name);
        of(path).or_else(|| of(table)).unwrap()
    };
    let key_of: BTreeMap<&str, &str> = SET
        .iter()
        .map(|(path, value)| {
            (
                *changed(&alone("starts-from", path, value)).first().unwrap(),
                *path,
            )
        })
        .collect();
    for (service, name) in SERVICES {
        let own = role_file(&whole, service);
        for (from, text) in [("its own file", &own), ("the whole file", &text)] {
            let start = start(service, &format!("start-{name}"), text)
                .unwrap_or_else(|e| panic!("{name} from {from}: {e:?}"));
            let got = fields(&start.config);
            for (field, value) in &got {
                let reads = row(key_of[field]).1.contains(name);
                let want = fields(if reads { &whole } else { &default });
                assert_eq!(*value, want[field], "{name} from {from}: {field}");
            }
            let sized = service == Service::Collect;
            assert_eq!(start.derived.is_some(), sized, "{name} from {from}");
            let shares = service != Service::Census;
            assert_eq!(start.keys.is_some(), shares, "{name} from {from}");
        }
    }
    assert!(!role_file(&whole, Service::Census).contains("memory"));

    let relays = "[collect]\nrelays = [\"wss://a.example.com\"]\n";
    for (service, name) in SERVICES {
        // No `memory`: an error for each service whose row names it.
        let no_memory = start(service, &format!("no-memory-{name}"), relays);
        if service == Service::Census {
            assert!(no_memory.is_ok());
        } else {
            let errors = no_memory.unwrap_err();
            assert_eq!(
                (errors.len(), errors[0].rule.as_str()),
                (1, "required"),
                "{name}"
            );
        }
        // An empty file: the census runs on its defaults.
        let empty = start(service, &format!("empty-{name}"), "");
        assert_eq!(empty.is_ok(), service == Service::Census, "{name}");
        // A key that nobody reads, a type that its reader refuses, one that another service reads.
        let file = |line: &str| format!("{relays}{line}[resources]\nmemory = \"6GB\"\n");
        let unknown = start(service, &format!("unknown-{name}"), &file("relay = 1\n"));
        assert_eq!(unknown.unwrap_err()[0].rule, "unknown-key", "{name}");
        let since = start(service, &format!("since-{name}"), &file("since = 5\n"));
        assert_eq!(since.is_ok(), service != Service::Collect, "{name}");
        let canary = format!("{}[census]\ncanary = 5\n", file(""));
        let canary = start(service, &format!("canary-{name}"), &canary);
        assert_eq!(canary.is_ok(), service != Service::Census, "{name}");
        // The login of a URL is in no message, which a role logs.
        let login = "[collect]\nrelays = \"wss://user:hunter2@relay.example.com\"\n[resources]\nmemory = \"6GB\"\n";
        if let Err(errors) = start(service, &format!("login-{name}"), login) {
            assert!(!format!("{errors:?}").contains("hunter2"), "{errors:?}");
            assert!(errors[0].message.contains("wss://…@relay.example.com"));
        } else {
            assert_eq!(service, Service::Migrate, "it does not read relays");
        }
    }
}

/// Property: with no seed list, and with one that cannot be read, a role that takes something of it does not start, and
/// its error names the list and the variable: collect, which sizes itself by its rates, and the census, whose candidates
/// it holds. The others start with the shares of the file; what serve shows has no plan of collect, and has it with the
/// list; a file that is refused for another reason is not shown. The seeds of the ranking are keys of the file and no part of that list: without it maintain and serve have them
/// with their bound, 1/16 of `memory`, and a wrong one stops maintain. Source of truth: "What reads it" of
/// docs/spec/census.md#seeds, and docs/spec/config.md#shares.
#[test]
fn seed_list_stops_only_its_readers() {
    let file = write(
        "no-seeds",
        &toml(&[("collect.relays", "\"discovered\""), MEMORY]),
    );
    let broken = || Some(Err("cannot read seeds.txt".to_owned()));
    for seeds in [|| None, broken] {
        for (service, name) in SERVICES {
            let started = for_role(&file, service, today(), seeds());
            if matches!(service, Service::Collect | Service::Census) {
                let errors = started.unwrap_err();
                assert_eq!((errors.len(), errors[0].rule.as_str()), (1, "seeds"));
                let message = &errors[0].message;
                assert!(message.contains("seed"), "{name}: {message}");
                assert!(message.contains("BIGBROTR_SEEDS"), "{name}: {message}");
                continue;
            }
            let start = started.unwrap_or_else(|e| panic!("{name}: {e:?}"));
            let keys = start.keys.unwrap();
            assert!(start.derived.is_none(), "{name}");
            if service == Service::Serve {
                let doc = super::shown(&file, today(), seeds()).unwrap().loaded;
                assert!(doc.collect.is_none());
                assert_eq!(doc.memory.bytes("serve"), keys.split.serve);
            }
        }
    }
    let shown = |file: &PathBuf| super::shown(file, today(), Some(Ok(fixture(3_000_000))));
    assert!(shown(&file).unwrap().loaded.collect.is_some());
    let wrong = write("shown-not", &toml(&[MEMORY, ("collect.since", "5")]));
    let errors = shown(&wrong).err().unwrap();
    assert_eq!(errors.len(), 1, "{errors:?}");

    let key = "\"3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d\"";
    let ranks = |name, seed: &str| {
        let seeds = format!("[{seed}]");
        write(name, &toml(&[MEMORY, ("rank.seeds", &seeds)]))
    };
    let (good, wrong) = (ranks("ranks", key), ranks("ranks-not", "\"npub1x\""));
    for service in [Service::Maintain, Service::Serve] {
        let start = for_role(&good, service, today(), None).unwrap();
        let keys = start.keys.unwrap();
        assert_eq!(start.config.rank.seeds.len(), 1);
        assert_eq!(keys.split.rank, keys.memory / 16);
        let errors = for_role(&wrong, service, today(), None).unwrap_err();
        let rules: Vec<&str> = errors.iter().map(|e| e.rule.as_str()).collect();
        assert_eq!(rules, ["rank-seeds"]);
    }
}

/// Property: collect, maintain, serve and `migrate` derive from their keys what the whole file gives, for each key at a value
/// that is not its default and for a file with no relay or with every kind at `skip`: collect every value, the others
/// those that they use, the shares and whether collect runs, and serve what it answers of the file too. The same from its own file. Source of truth: the values of the whole file.
#[test]
fn role_derives_what_the_file_gives() {
    let skip = [
        ("collect.default", "\"skip\""),
        ("collect.kinds", "{ encrypted = \"skip\" }"),
    ];
    let relays = ("collect.relays", "[\"wss://a.example.com\"]");
    let one = |path, value| {
        let mut set = vec![relays, MEMORY, (path, value)];
        if path == "rank.publish.enabled" {
            let needs = ["rank.seeds", "rank.publish.relays"];
            set.extend(SET.iter().filter(|(path, _)| needs.contains(path)));
        }
        toml(&set)
    };
    let mut files: Vec<String> = SET
        .iter()
        .filter(|(path, _)| *path != MEMORY.0 && *path != relays.0)
        .map(|(path, value)| one(path, value))
        .collect();
    files.push(toml(&[relays, skip[0], skip[1], MEMORY]));
    files.push(toml(&[(relays.0, "[]"), MEMORY]));
    let mut runs = BTreeSet::new();
    for text in &files {
        let config = whole("derives", text);
        let seeds = fixture(3_000_000);
        let memory = config.memory.unwrap();
        let all = super::Derived::of(&config, memory, today(), &seeds);
        runs.insert(all.collects);
        for (service, _) in SERVICES.into_iter().filter(|(s, _)| *s != Service::Census) {
            let own = role_file(&config, service);
            for text in [text, &own] {
                let start = start(service, "derives-role", text).unwrap();
                if let Some(mut derived) = start.derived {
                    // Only `init` and `config check` read the cost of the search: the file of collect has no `[search]`.
                    derived.text = all.text.clone();
                    assert_eq!(format!("{derived:?}"), format!("{all:?}"), "{text}");
                }
                let keys = start.keys.unwrap();
                assert_eq!(keys.collects, all.collects, "{service:?}: {text}");
                assert_eq!(keys.split, all.split, "{service:?}: {text}");
                if service == Service::Serve {
                    let of = |c: &Config| {
                        let answers = (crate::read::about(c), crate::relay::collect(c));
                        format!("{answers:?} {:?} {}", c.serve, c.identity.user_agent())
                    };
                    assert_eq!(of(&start.config), of(&config), "{text}");
                }
            }
        }
    }
    assert_eq!(runs.len(), 2, "a file with collect and one without");
}

/// Property: the records of the NIP-77 sessions have what the part of serve holds above 128 MiB and its ranking: 128 MiB
/// more at the default, none where the file turns the archive relay off, which leaves serve its 128 MiB, and what a part
/// by hand adds; a part below 128 MiB has none. Source of truth: the row `serve` of docs/spec/config.md#shares, and
/// docs/spec/api.md#sync-memory.
#[test]
fn sessions_have_the_rest_of_serve() {
    let mib = 1 << 20;
    let key = "[\"3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d\"]";
    let part = "resources.memory_parts.serve";
    // 16 sessions at the cap: the last one opens when 15 hold theirs, and has half of what is free.
    let full = 850_000_000 - 128 * mib;
    assert!(full >= 17_000_000 * 40);
    // The keys set, the part of serve, and the records of the sessions in it.
    type Case<'a> = (&'a [(&'a str, &'a str)], u64, u64);
    let cases: [Case<'_>; 7] = [
        (&[(part, "\"850MB\"")], 850_000_000, full),
        (&[], 256 * mib, 128 * mib),
        (&[("rank.seeds", key)], 256 * mib + 1_000_000_000, 128 * mib),
        (&[("serve.surfaces", "[\"web\", \"api\"]")], 128 * mib, 0),
        (&[(part, "\"1GiB\"")], 1_024 * mib, 896 * mib),
        (&[(part, "\"128MiB\"")], 128 * mib, 0),
        (&[(part, "\"64MiB\"")], 64 * mib, 0),
    ];
    for (keys, serve, sessions) in cases {
        let mut set = vec![("resources.memory", "\"16GB\"")];
        set.extend(keys);
        let config = whole("sessions", &toml(&set));
        let split = Split::of(config.memory.unwrap(), &config.layout());
        assert_eq!(
            (split.serve, split.sessions()),
            (serve, sessions),
            "{keys:?}"
        );
    }
}

/// Property: maintain names the installation in its notifications with `[identity] name`, from the whole file and from
/// its own; with no name or an empty one, with `BIGBROTR_INSTANCE`. Source of truth: "The name of the installation in
/// notifications" of docs/spec/config.md#identity.
#[test]
fn maintain_starts_with_the_name_of_the_file() {
    let identity = |line: &str| {
        format!(
            "[collect]\nrelays = [\"wss://a.example.com\"]\n[identity]\n{line}[resources]\nmemory = \"6GB\"\n"
        )
    };
    for (case, line, want) in [
        (
            "set",
            "name = \"Example Observatory\"\n",
            "Example Observatory",
        ),
        ("empty", "name = \"\"\n", "attic"),
        ("none", "", "attic"),
    ] {
        let text = identity(line);
        let own = role_file(&whole(case, &text), Service::Maintain);
        for text in [&text, &own] {
            let start = start(Service::Maintain, &format!("name-{case}"), text).unwrap();
            let name = maintain::instance(&start.config, Some("attic".to_owned()));
            assert_eq!(name, want, "{case}: {text}");
        }
    }
}

/// Property: the file of each service, read by `for_role` and written again, has the same bytes, and so has the one
/// that comes from the whole file, with every key set, with 200 listed relays and with no key set but `memory`; 200
/// relays make about 6 KB. Source of truth: the bytes of the first writing; the size of docs/spec/config.md#reload ("The
/// files stay").
#[test]
fn role_file_is_a_fixpoint() {
    let relays: Vec<String> = (0..200)
        .map(|i| format!("\"wss://relay-{i}.example.com\""))
        .collect();
    let relays = format!("[{}]", relays.join(", "));
    for (case, set) in [
        ("every", SET.to_vec()),
        (
            "relays",
            vec![
                ("collect.relays", relays.as_str()),
                ("resources.memory", "\"16GB\""),
            ],
        ),
        (
            "bare",
            vec![("collect.relays", "[\"wss://a.example.com\"]"), MEMORY],
        ),
        ("memory", vec![MEMORY]),
    ] {
        let text = toml(&set);
        let config = whole(case, &text);
        for (service, name) in SERVICES {
            let first = role_file(&config, service);
            for text in [&first, &text] {
                let start = start(service, &format!("fixpoint-{case}-{name}"), text)
                    .unwrap_or_else(|e| panic!("{case} {name}: {e:?}"));
                assert_eq!(role_file(&start.config, service), first, "{case} {name}");
            }
            if case == "relays" && service == Service::Maintain {
                assert!((6_000..8_000).contains(&first.len()), "{} B", first.len());
            }
            if case == "memory" {
                let want = if service == Service::Census {
                    ""
                } else {
                    "[resources]\nmemory = \"13GB\"\n"
                };
                assert_eq!(first, want, "{name}");
            }
        }
    }
}

/// Property: each input changes the hash of the services that get it and of no other, and a login in the endpoint of the
/// backup target changes none, because the whole line then counts as `refused`; the hash of a service with no input
/// beside its file is the SHA-256 of that file. Source of truth: "The hash of a role" of docs/spec/config.md#reload and
/// the optional secret files of maintain in docs/spec/deploy.md#secrets; the digest is computed here.
#[test]
fn role_hash_inputs() {
    let config = whole("hash", &toml(&SET));
    let hashes =
        |given: &Given<'_>| SERVICES.map(|(service, _)| role_hash(&config, service, given));
    let moved = |a: &Given<'_>, b: &Given<'_>| -> Vec<&'static str> {
        let (a, b) = (hashes(a), hashes(b));
        let names = SERVICES.iter().map(|(_, name)| *name);
        let pairs = names.zip(a.iter().zip(&b));
        pairs.filter(|(_, (a, b))| a != b).map(|(n, _)| n).collect()
    };
    let none = Given::default();
    for (hash, (service, name)) in hashes(&none).iter().zip(SERVICES) {
        let digest = Sha256::digest(role_file(&config, service));
        assert_eq!(*hash, hex::encode(digest), "{name}");
    }

    let instance = |name| Given {
        instance: Some(name),
        ..none
    };
    assert_eq!(moved(&none, &instance("a")), ["maintain"]);
    assert_eq!(moved(&instance("a"), &instance("b")), ["maintain"]);
    let backup = |url| Given {
        backup_url: Some(url),
        ..none
    };
    let both = ["migrate", "maintain"];
    assert_eq!(moved(&none, &backup("file:///mnt/a")), both);
    for (a, b) in [
        ("file:///mnt/a", "file:///mnt/b"),
        ("s3://bucket/a", "s3://bucket/b"),
        ("s3://bucket/a", "s3://bucket/a?region=eu-west-1"),
        (
            "s3://bucket/a",
            "s3://bucket/a?endpoint=https://s3.example.com",
        ),
    ] {
        assert_eq!(moved(&backup(a), &backup(b)), both, "{a} {b}");
    }
    fn secrets<'a>(secrets: &'a [&'a str]) -> Given<'a> {
        Given {
            secrets,
            ..Given::default()
        }
    }
    for name in ["notify_url", "heartbeat_url"] {
        assert_eq!(moved(&none, &secrets(&[name])), ["maintain"], "{name}");
    }

    // What changes none: a blank line, another spelling of one target, the order of the names, a secret that every
    // installation has or that a key of the file gives, the credentials that an `s3://` target always has, and the
    // login.
    let nothing: [&str; 0] = [];
    assert_eq!(moved(&none, &instance(" ")), nothing);
    assert_eq!(moved(&none, &backup("")), nothing);
    assert_eq!(
        moved(
            &backup("s3://bucket/a/"),
            &backup("s3://bucket/a?region=us-east-1")
        ),
        nothing
    );
    assert_eq!(
        moved(
            &secrets(&["notify_url", "heartbeat_url"]),
            &secrets(&["heartbeat_url", "notify_url"])
        ),
        nothing
    );
    assert_eq!(
        moved(
            &none,
            &secrets(&["ch_admin", "identity_key", "backup_credentials"])
        ),
        nothing
    );
    let login =
        |password: &str| format!("s3://bucket/a?endpoint=https://key:{password}@s3.example.com");
    assert_eq!(
        moved(&backup(&login("one")), &backup(&login("two"))),
        nothing
    );

    // No value reads as the next input.
    let joined = Given {
        instance: Some("a\nsecret notify_url"),
        ..none
    };
    let apart = Given {
        instance: Some("a"),
        secrets: &["notify_url"],
        ..none
    };
    assert_eq!(moved(&joined, &apart), ["maintain"]);
}

/// Property: the file that serve shows, and its document, have of a directory the name and the host alone, for each form of
/// a URL that `config check` takes, and entries with one host stay apart. Source of truth: the parts of a URL of the
/// WHATWG standard, where `\` is `/` and the slashes after `https:` may be missing; docs/spec/config.md#census.
#[test]
fn a_directory_shows_its_host_alone() {
    let forms = [
        ("https://api.example.org/t0ken", "https://api.example.org"),
        (
            "https://api.example.org?key=t0ken",
            "https://api.example.org",
        ),
        ("https:api.example.org/t0ken", "https://api.example.org"),
        (r"https://api.example.org\\t0ken", "https://api.example.org"),
        (
            "HTTP://API.example.org:8080#t0ken",
            "http://api.example.org:8080",
        ),
    ];
    let mut text = "[resources]\nmemory = \"11GB\"\n[census]\ndirectories = [".to_owned();
    for (i, (url, _)) in forms.iter().enumerate() {
        text.push_str(&format!(
            "{{ name = \"d{i}\", url = \"{url}\", path = \"$.relays\" }}, "
        ));
    }
    text.push_str("]\n");
    let made = shown_file(&whole("directory-host", &text));
    let file = write("directory-host-shown", &made);
    let shown = super::shown(&file, today(), Some(Ok(fixture(3_000_000))));
    let values = shown.unwrap().loaded.values;
    let got = values.iter().find(|v| v.key == "census.directories");
    let want: Vec<String> = forms
        .iter()
        .enumerate()
        .map(|(i, (_, host))| format!("d{i} ({host})"))
        .collect();
    assert_eq!(got.unwrap().value, serde_json::json!(want));
    assert!(!made.contains("t0ken"), "{made}");
}

/// Property (`query::config_document`): what serve shows of a file that sets every key holds each key at the value of
/// the file, and from a file with `memory` alone each other key at its default; the derived values are those of
/// `Derived`; no byte of a secret file is in it, only its path. Source of truth: the lines of `SET`, with the values
/// that the file rules write in another form given here by hand, and `Derived` of the same file.
#[test]
fn config_document() {
    let secret = "5ecc0de5ecc0de5ecc0de5ecc0de5ecc0de5ecc0de5ecc0de5ecc0de5ecc0de5";
    let text = toml(&SET);
    let folder = write("config-document", &text).with_file_name("secrets");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("monitor_key"), secret).unwrap();

    let loaded = |text: &str| {
        let file = write("config-document", text);
        let seeds = fixture(3_000_000);
        let config = whole("config-document", text);
        let derived = super::Derived::of(&config, config.memory.unwrap(), today(), &seeds);
        let doc = super::shown(&file, today(), Some(Ok(seeds)))
            .unwrap()
            .loaded;
        (doc, derived)
    };
    let (doc, derived) = loaded(&text);
    // The file that `config env` makes for these pages says the same, with no comment and no token.
    let made = shown_file(&whole("config-document", &format!("# a note\n{text}")));
    assert!(text.contains("/online?key"));
    for left_out in ["online", "key=", "a note"] {
        assert!(!made.contains(left_out), "{left_out}: {made}");
    }
    assert_eq!(loaded(&made).0, doc);
    let value = |text: &str| {
        let line = format!("value = {text}");
        let mut table: BTreeMap<String, serde_json::Value> = ::toml::from_str(&line).unwrap();
        table.remove("value").unwrap()
    };
    let paths: Vec<&str> = doc.values.iter().map(|v| v.key.as_str()).collect();
    assert_eq!(paths, SET.map(|(path, _)| path), "every key, in order");
    for (got, (path, written)) in doc.values.iter().zip(SET) {
        let want = match path {
            "resources.memory" => serde_json::json!("12.5GB"),
            "serve.allowed_origins" => serde_json::json!(["https://app.example.org"]),
            // docs/spec/config.md#census: the query of the URL can hold a token
            "census.directories" => serde_json::json!(["watch (https://api.example.org)"]),
            // the npub of the hex key in `SET` (NIP-19)
            "rank.seeds" => serde_json::json!([
                "npub180cvv07tjdrrgpa0j7j7tmnyl2yr6yr7l8j4s3evf6u64th6gkwsyjh6w6"
            ]),
            _ => value(written),
        };
        assert_eq!(got.value, want, "{path}");
    }
    // The census gave no tick since its start, and maintain does not run.
    let runs = Loaded {
        collect: Some("5e1d"),
        census: None,
        serve: Some("7a1d"),
        maintain: None,
        clickhouse: None,
        postgres: None,
    };
    let answer = ConfigDoc::of(&doc, runs, 1_796_812_937_104);
    let json = serde_json::to_string(&answer).unwrap();
    assert!(json.contains("secrets/monitor_key") && !json.contains(secret));
    assert!(json.starts_with(
        r#"{"format":"bigbrotr.config/1","values":[{"key":"collect.relays","value":["#
    ));
    let hashes =
        r#""config_loaded":{"collect":"5e1d","census":null,"serve":"7a1d","maintain":null}"#;
    assert!(
        json.ends_with(&format!(
            r#"{hashes},"as_of_ms":1796812937104,"links":{{"self":"/v1/config"}}}}"#
        )),
        "{json}"
    );

    let (split, collect) = (derived.split, derived.collect);
    let plan = doc.collect.unwrap();
    assert_eq!(doc.memory.memory_bytes, 12_500_000_000);
    assert_eq!(
        [
            "clickhouse",
            "collect",
            "postgres",
            "serve",
            "census",
            "maintain",
        ]
        .map(|service| doc.memory.bytes(service)),
        [
            split.clickhouse,
            split.collect,
            split.postgres,
            split.serve,
            split.census,
            split.maintain,
        ]
    );
    assert_eq!(
        [
            plan.live,
            plan.history_pool,
            plan.live_pool_bytes,
            plan.cold_total_bytes,
            plan.message_limit_bytes,
        ],
        [
            collect.live,
            collect.history_pool,
            collect.live_bytes,
            collect.cold_total,
            derived.message_limit,
        ]
    );
    // docs/spec/config.md#shares: the three listed relays have a live socket and a place in the history pool each, under
    // the cap of 64.
    assert_eq!(plan.sockets, 6);
    assert_eq!(doc.traffic.bandwidth_bytes_per_s, derived.bandwidth);
    assert_eq!(
        doc.traffic.transfer_per_month_bytes,
        Some(10_000_000_000_000)
    );
    assert_eq!(doc.filters.live_kinds, derived.filters.live);
    let from = today().days_ago(180).to_string();
    assert_eq!(doc.history_from, from);

    let (least, _) = loaded("[resources]\nmemory = \"13GB\"\n");
    for got in &least.values {
        let want = match keys::value(&got.key, &Config::default()) {
            _ if got.key == MEMORY.0 => "13GB".into(),
            Some(text) => value(&text),
            // `[identity]` has no default.
            None => serde_json::Value::Null,
        };
        assert_eq!(got.value, want, "{}", got.key);
    }
    assert_eq!(least.history_from, "all");
}
