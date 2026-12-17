//! `bigbrotr.toml` (docs/spec/config.md): the v0.3 keys read into `Config` (phase one: syntax, keys, types, units),
//! then `Derived`, the limits that `memory`, the relays, `bandwidth` and `disk_free_min` give and the filters that the
//! levels give (phase two: checks across keys). `config check` and every role run this one code, so a role never
//! starts with a file that `config check` refuses.

pub(crate) mod build;
mod derived;
pub(crate) mod filters;
pub(crate) mod kinds;
pub(crate) mod seeds;
mod size;

use std::collections::HashMap;
use std::path::Path;

use bigbrotr_core::Level;
use bigbrotr_core::policy::KindClass;
use bigbrotr_core::url::{self, Network, RelayUrl, UrlError};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Value, json};
use toml::Spanned;
use toml::de::{DeTable, DeValue};

use crate::date::Date;
use crate::render::thousands;
use derived::Load;
pub(crate) use derived::{
    AUTO_FLOOR, COLD_PER_RELAY, Collect, Connections, Disk, DiskFreeMin, Free, HISTORY_FLOOR,
    MESSAGE_POOL, POOL_FLOOR, SOCKET, Split, WORKING_MEMORY,
};
use filters::Filters;
use kinds::{Kinds, Left, Rule};
use seeds::Seeds;
pub(crate) use size::gb;
use size::{GB, KIB, SizeError};

/// The release whose keys this binary reads.
const RELEASE: &str = "v0.3";

const SMALLEST_MEMORY: u64 = 6 * GB;
const MIN_EVENT_SIZE: u64 = KIB;
const MAX_EVENT_SIZE: u64 = 512 * KIB;
/// The WebSocket message limit is `max_event_size` plus this (docs/spec/config.md#event-size).
const MESSAGE_MARGIN: u64 = KIB;
const DISK_PERCENT: std::ops::RangeInclusive<u8> = 10..=50;
/// `bandwidth = "5MB/s"`.
const BANDWIDTH: u64 = 5_000_000;
/// What relays see of this installation before `[identity]` (v0.5): the `User-Agent` of docs/spec/config.md#constants.
const OPERATORS_PAGE: &str = "https://bigbrotr.com/operators";

/// `relays`: every relay that the registry holds, or a list (docs/spec/config.md#which-relays).
#[derive(Debug)]
pub(crate) enum Relays {
    /// At v0.3 and v0.4 the relays of the seed list plus the relays the user adds.
    Discovered,
    /// Canonical, first occurrence kept.
    Listed(Vec<RelayUrl>),
}

/// The v0.3 keys, each as the file holds it or as its default.
#[derive(Debug)]
pub(crate) struct Config {
    pub(crate) relays: Relays,
    pub(crate) networks: Vec<Network>,
    pub(crate) since: Since,
    /// `provenance = "all"`: one sighting per relay and event; `"off"`: none.
    pub(crate) provenance: bool,
    /// `default` and `[collect.kinds]`.
    pub(crate) kinds: Kinds,
    pub(crate) max_event_size: u64,
    /// `[census] canary`; empty: the pool of the census (docs/spec/census.md#canary).
    pub(crate) canary: Vec<RelayUrl>,
    pub(crate) memory: u64,
    pub(crate) disk_free_min: DiskFreeMin,
    /// Bytes a second; `None`: no limit (`"0"`).
    pub(crate) bandwidth: Option<u64>,
    /// Bytes a calendar month; `None`: no limit (`"0"`).
    pub(crate) transfer_per_month: Option<u64>,
    pub(crate) connections: Connections,
}

/// `since` as written (docs/spec/config.md#time-window).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Since {
    All,
    /// `"none"`: live only.
    None,
    Day(Date),
    Back(u32, Unit),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unit {
    Days,
    Months,
    Years,
}

/// `since` resolved to a date when the role starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Window {
    /// No lower bound.
    All,
    /// No history.
    LiveOnly,
    From(Date),
}

impl Since {
    pub(crate) fn resolve(self, today: Date) -> Window {
        match self {
            Since::All => Window::All,
            Since::None => Window::LiveOnly,
            Since::Day(d) => Window::From(d),
            Since::Back(n, Unit::Days) => Window::From(today.days_ago(n)),
            Since::Back(n, Unit::Months) => Window::From(today.months_ago(n)),
            Since::Back(n, Unit::Years) => Window::From(today.months_ago(n.saturating_mul(12))),
        }
    }
}

/// What the keys give, in bytes and sockets.
#[derive(Debug)]
pub(crate) struct Derived {
    pub(crate) split: Split,
    pub(crate) message_limit: u64,
    /// What the relays bring, from the seed list.
    pub(crate) load: Load,
    pub(crate) collect: Collect,
    /// The computed need: every relay live and the full history pool (docs/spec/config.md#shares).
    pub(crate) need: u64,
    pub(crate) disk: Disk,
    pub(crate) bandwidth: Option<u64>,
    pub(crate) transfer_per_month: Option<u64>,
    pub(crate) since: Window,
    pub(crate) filters: Filters,
    /// The `# date:` of the seed list the estimates read.
    pub(crate) seeds_date: String,
}

impl Derived {
    fn of(config: &Config, today: Date, seeds: &Seeds) -> Derived {
        let split = Split::of(config.memory);
        let load = match &config.relays {
            Relays::Discovered => Load::discovered(seeds),
            Relays::Listed(list) => Load::listed(seeds, list.iter().map(RelayUrl::as_str)),
        };
        Derived {
            split,
            message_limit: config.max_event_size + MESSAGE_MARGIN,
            load,
            collect: Collect::of(
                split.collect,
                load.relays,
                load.events_per_day,
                config.bandwidth,
                config.connections,
            ),
            need: derived::need(
                derived::sockets_of_need(load.relays, config.bandwidth),
                load.events_per_day,
            ),
            disk: Disk::of(config.disk_free_min),
            bandwidth: config.bandwidth,
            transfer_per_month: config.transfer_per_month,
            since: config.since.resolve(today),
            filters: Filters::of(&config.kinds),
            seeds_date: seeds.date.clone(),
        }
    }
}

/// One error or warning: where, which key, which rule, and the sentence with its fix.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub(crate) struct Finding {
    /// The key path (`collect.relays[2]`); empty for a TOML syntax error.
    pub(crate) key: String,
    /// 1-based; `null` for a key that is missing.
    pub(crate) line: Option<u32>,
    pub(crate) column: Option<u32>,
    /// A stable name of the rule: `unknown-key`, `later-release`, `type`, `unit`, `event-size`, `smallest-memory`,
    /// `url-rules`, `credentials`, `empty-relays`, `required`, `alert-target`, `time-window`, `short-duration`,
    /// `since-future`, `disk-free-min`, `level`, `kind`, `ephemeral-class`, `ephemeral-lean`, `overlap`, `all-skip`,
    /// `seeds`, `collect-share`, `duplicate-relay`, `out-of-live`, `transfer`, `provenance`, `skip-refetch`,
    /// `deletions`, `toml`, `file`, `this-build`.
    pub(crate) rule: String,
    pub(crate) message: String,
}

/// A value used, with its origin: `<file>:<line>`, `default` or `computed: <inputs>`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub(crate) struct Setting {
    pub(crate) key: String,
    pub(crate) value: Value,
    pub(crate) origin: String,
    /// Why collect of this build does not apply the value yet; `null` when it does.
    pub(crate) not_applied: Option<String>,
}

/// What `check` found. `valid` is set when there is no error.
pub(crate) struct Checked {
    pub(crate) values: Vec<Setting>,
    pub(crate) errors: Vec<Finding>,
    pub(crate) warnings: Vec<Finding>,
    /// Facts that never change the exit code (encrypted content not stored).
    pub(crate) notes: Vec<String>,
    pub(crate) valid: Option<(Config, Derived)>,
    /// A file that only collect of this build refuses (`this-build`): what it gives, for the output. No role runs it.
    pub(crate) unbuilt: Option<(Config, Derived)>,
}

/// Reads and checks the file at `path` on the day `today` (UTC), with the seed list `seeds` (`Seeds::load`): phase
/// two runs only when phase one found no error, and all errors of a phase come out together
/// (docs/spec/config.md#errors).
pub(crate) fn check(path: &Path, today: Date, seeds: Option<Result<Seeds, String>>) -> Checked {
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let mut file = File {
        name,
        text: String::new(),
        errors: Vec::new(),
        warnings: Vec::new(),
        notes: Vec::new(),
        origins: HashMap::new(),
        today,
    };
    match std::fs::read_to_string(path) {
        Ok(text) => file.text = text,
        Err(e) => {
            file.errors.push(Finding {
                key: String::new(),
                line: None,
                column: None,
                rule: "file".into(),
                message: format!("cannot read {}: {e}", path.display()),
            });
            return file.finish(None, None);
        }
    }
    let text = file.text.clone();
    let config = match DeTable::parse(&text) {
        Ok(root) => file.phase_one(root.get_ref()),
        Err(e) => {
            let at = e.span().map_or(0, |s| s.start);
            file.error_at("", at, "toml", e.message().trim_end().to_owned());
            None
        }
    };
    let config = config.filter(|_| file.errors.is_empty());
    let seeds = match (config.is_some(), seeds) {
        (false, _) => None,
        (true, Some(Ok(s))) => Some(s),
        (true, None) => {
            file.no_seeds(format!(
                "this build ships no seed list (config/seeds.txt) and {} names none",
                seeds::ENV
            ));
            None
        }
        (true, Some(Err(e))) => {
            file.no_seeds(e);
            None
        }
    };
    let valid = config.zip(seeds).and_then(|(c, s)| {
        let derived = Derived::of(&c, today, &s);
        file.phase_two(&c, &derived, &s);
        file.errors.is_empty().then_some((c, derived))
    });
    // Phase three: a file that the spec takes but collect of this build does not run is refused here, so that
    // collect, which starts with this check, never refuses a file that `config check` passes.
    let refusal = valid.as_ref().and_then(|(c, _)| build::refusal(c));
    match refusal {
        Some(message) => {
            let at = file.origins.get("collect.relays").copied();
            let f = file.finding("collect.relays", at, "this-build", message.to_owned());
            file.errors.push(f);
            file.finish(None, valid)
        }
        None => file.finish(valid, None),
    }
}

/// Every setup gap of docs/spec/deploy.md#monitoring that is open, in the words of the `setup` line: no backup target,
/// no `notify_url`, no `heartbeat_url`. `env` reads a variable; a secret file counts when it holds a line.
pub(crate) fn setup_gaps(env: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let set = |name: &str| env(name).is_some_and(|v| !v.trim().is_empty());
    let secret = |name: &str| {
        env(name)
            .and_then(|path| std::fs::read_to_string(path).ok())
            .is_some_and(|v| !v.trim().is_empty())
    };
    let mut gaps = Vec::new();
    if !set("BIGBROTR_BACKUP_URL") {
        gaps.push("backup none".to_owned());
    }
    if !secret("BIGBROTR_NOTIFY_URL_FILE") {
        gaps.push("notify off".to_owned());
    }
    if !secret("BIGBROTR_HEARTBEAT_URL_FILE") {
        gaps.push("heartbeat off".to_owned());
    }
    gaps
}

/// The `User-Agent` that relays see (docs/spec/config.md#identity): no operator contact before `[identity]`.
pub(crate) fn relays_see() -> String {
    format!(
        "bigbrotr/{} (+{OPERATORS_PAGE}), no operator contact",
        env!("CARGO_PKG_VERSION")
    )
}

struct File {
    /// The file name, as an origin names it (`bigbrotr.toml:9`).
    name: String,
    text: String,
    errors: Vec<Finding>,
    warnings: Vec<Finding>,
    notes: Vec<String>,
    /// The byte offset of the value of each key written in the file: an origin names its line, a finding about
    /// the value its line and column.
    origins: HashMap<String, usize>,
    /// A `since` after it is an error.
    today: Date,
}

/// Tables of later releases: an error that names the release, not an unknown key (docs/spec/config.md#errors). An
/// empty one sets nothing, so it is no error: `init` of a later release writes them with commented keys only.
const LATER_TABLES: &[(&str, &str)] = &[
    ("identity", "v0.5"),
    ("rank", "v0.10"),
    ("serve", "v0.6"),
    ("search", "v0.9"),
];
const COLLECT_KEYS: &[&str] = &[
    "relays",
    "networks",
    "since",
    "provenance",
    "default",
    "max_event_size",
    "kinds",
];
const COLLECT_LATER: &[(&str, &str)] = &[("keep", "v0.4"), ("auth", "v0.5")];
const CENSUS_KEYS: &[&str] = &["canary"];
const CENSUS_LATER: &[(&str, &str)] = &[
    ("directories", "v0.5"),
    ("write_probe", "v0.5"),
    ("geo_database", "v0.5"),
    ("asn_database", "v0.5"),
    ("geohash_precision", "v0.5"),
    ("publish", "v0.5"),
];
const KINDS_KEYS: &[&str] = &["encrypted", "regular", "replaceable", "addressable"];
const RESOURCES_KEYS: &[&str] = &[
    "memory",
    "disk_free_min",
    "bandwidth",
    "transfer_per_month",
    "connections",
];
/// Alert targets are credentials: secret files, never keys (docs/spec/deploy.md#monitoring).
const ALERT_KEYS: &[&str] = &["notify_url", "heartbeat_url"];

type Table<'i> = DeTable<'i>;
type Item<'i> = Spanned<DeValue<'i>>;

/// Whether a value is or holds a table with a key `notify_url` or `heartbeat_url`, at any depth.
fn holds_alert_target(value: &DeValue<'_>) -> bool {
    match value {
        DeValue::Table(t) => t.iter().any(|(k, v)| {
            ALERT_KEYS.contains(&k.get_ref().as_ref()) || holds_alert_target(v.get_ref())
        }),
        DeValue::Array(a) => a.iter().any(|v| holds_alert_target(v.get_ref())),
        _ => false,
    }
}

/// The keys of `[collect]` as written, before the levels are put together.
struct CollectKeys {
    relays: Option<Relays>,
    networks: Vec<Network>,
    since: Since,
    provenance: bool,
    default: Rule,
    encrypted: Rule,
    rules: Vec<Rule>,
    max_event_size: u64,
}

/// The keys of `[resources]` as written; `memory` is `None` when it is missing or refused.
struct ResourceKeys {
    memory: Option<u64>,
    disk_free_min: DiskFreeMin,
    bandwidth: Option<u64>,
    transfer_per_month: Option<u64>,
    connections: Connections,
}

impl File {
    fn finish(
        mut self,
        valid: Option<(Config, Derived)>,
        unbuilt: Option<(Config, Derived)>,
    ) -> Checked {
        // In the order of the file; a missing key (no line) last.
        let order = |f: &Finding| (f.line.is_none(), f.line, f.column);
        self.errors.sort_by_key(order);
        self.warnings.sort_by_key(order);
        let values = valid
            .as_ref()
            .or(unbuilt.as_ref())
            .map(|(c, d)| self.values(c, d))
            .unwrap_or_default();
        Checked {
            values,
            errors: self.errors,
            warnings: self.warnings,
            notes: self.notes,
            valid,
            unbuilt,
        }
    }

    /// 1-based line and column (in characters) of a byte offset.
    fn position(&self, offset: usize) -> (u32, u32) {
        let before = self.text.get(..offset).unwrap_or(&self.text);
        let line = before.matches('\n').count() + 1;
        let column = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
        (
            u32::try_from(line).unwrap_or(u32::MAX),
            u32::try_from(column).unwrap_or(u32::MAX),
        )
    }

    fn finding(&self, key: &str, at: Option<usize>, rule: &str, message: String) -> Finding {
        let (line, column) = at.map(|o| self.position(o)).unzip();
        Finding {
            key: key.to_owned(),
            line,
            column,
            rule: rule.to_owned(),
            message,
        }
    }

    fn error_at(&mut self, key: &str, at: usize, rule: &str, message: String) {
        let f = self.finding(key, Some(at), rule, message);
        self.errors.push(f);
    }

    fn warn(&mut self, key: &str, rule: &str, message: String) {
        let at = self.origins.get(key).copied();
        let f = self.finding(key, at, rule, message);
        self.warnings.push(f);
    }

    /// The seed list cannot be read: nothing can be estimated, so the file is refused.
    fn no_seeds(&mut self, why: String) {
        let f = self.finding(
            "collect.relays",
            self.origins.get("collect.relays").copied(),
            "seeds",
            format!(
                "{why}; the memory need and the estimates read its header (docs/spec/census.md#seeds): set {} to a \
                 seed list file",
                seeds::ENV
            ),
        );
        self.errors.push(f);
    }

    /// The value as written in the file, for a message. A value that holds an alert target is never shown: its
    /// `alert-target` error names the key (docs/spec/config.md#errors).
    fn written(&self, item: &Item<'_>) -> String {
        if holds_alert_target(item.get_ref()) {
            return "(a value with an alert target, not shown)".to_owned();
        }
        let span = item.span();
        self.text.get(span).unwrap_or("").trim().to_owned()
    }

    fn line_of(&self, at: usize) -> u32 {
        self.position(at).0
    }

    fn phase_one(&mut self, root: &Table<'_>) -> Option<Config> {
        self.alert_targets(root, "");
        let mut collect = None;
        let mut census = None;
        let mut resources = None;
        for (key, item) in root.iter() {
            let at = key.span().start;
            match key.get_ref().as_ref() {
                "collect" => collect = self.table("collect", item),
                "census" => census = self.table("census", item),
                "resources" => resources = self.table("resources", item),
                "alerts" => {} // alert_targets reported it
                k => match LATER_TABLES.iter().find(|(t, _)| *t == k) {
                    Some(_) if is_empty_table(item) => {}
                    Some((t, release)) => self.later(&format!("[{t}]"), at, release),
                    None => {
                        self.unknown(k, "the top level", &["collect", "census", "resources"], at)
                    }
                },
            }
        }
        let collect = self.collect(collect);
        let canary = census.map_or_else(|| Some(Vec::new()), |t| self.census(t));
        let resources = self.resources(resources);
        let kinds = self.kinds(&collect);
        Some(Config {
            relays: collect.relays?,
            networks: collect.networks,
            since: collect.since,
            provenance: collect.provenance,
            kinds: kinds?,
            max_event_size: collect.max_event_size,
            canary: canary?,
            memory: resources.memory?,
            disk_free_min: resources.disk_free_min,
            bandwidth: resources.bandwidth,
            transfer_per_month: resources.transfer_per_month,
            connections: resources.connections,
        })
    }

    fn collect(&mut self, table: Option<&Table<'_>>) -> CollectKeys {
        let mut keys = CollectKeys {
            relays: Some(Relays::Discovered),
            networks: vec![Network::Clearnet],
            since: Since::All,
            provenance: true,
            default: Rule {
                left: Left::Default,
                level: Level::Full,
                line: None,
            },
            encrypted: Rule {
                left: Left::Encrypted,
                level: Level::Lean,
                line: None,
            },
            rules: Vec::new(),
            max_event_size: MAX_EVENT_SIZE,
        };
        let Some(table) = table else {
            return keys;
        };
        for (key, item) in table.iter() {
            let at = key.span().start;
            let name = key.get_ref().as_ref();
            if COLLECT_KEYS.contains(&name) {
                self.origins
                    .insert(format!("collect.{name}"), item.span().start);
            }
            match name {
                "relays" => {
                    keys.relays = self
                        .relay_list("collect.relays", item, true)
                        .map(|l| l.map_or(Relays::Discovered, Relays::Listed));
                }
                "networks" => keys.networks = self.networks(item).unwrap_or(keys.networks),
                "since" => keys.since = self.since(item).unwrap_or(keys.since),
                "provenance" => keys.provenance = self.provenance(item).unwrap_or(true),
                "default" => {
                    if let Some(level) = self.level("collect.default", "default", item) {
                        keys.default.level = level;
                        keys.default.line = Some(self.line_of(at));
                    }
                }
                "max_event_size" => {
                    keys.max_event_size = self.event_size(item).unwrap_or(keys.max_event_size);
                }
                "kinds" => {
                    if let Some(t) = self.table("collect.kinds", item) {
                        self.kind_rules(t, &mut keys);
                    }
                }
                k => self.other_key(k, "collect", COLLECT_KEYS, COLLECT_LATER, at),
            }
        }
        keys
    }

    fn census(&mut self, table: &Table<'_>) -> Option<Vec<RelayUrl>> {
        let mut canary = Some(Vec::new());
        for (key, item) in table.iter() {
            let at = key.span().start;
            match key.get_ref().as_ref() {
                "canary" => {
                    self.origins
                        .insert("census.canary".into(), item.span().start);
                    canary = self
                        .relay_list("census.canary", item, false)
                        .map(Option::unwrap_or_default);
                }
                "publish" if is_empty_table(item) => {}
                k => self.other_key(k, "census", CENSUS_KEYS, CENSUS_LATER, at),
            }
        }
        canary
    }

    fn resources(&mut self, table: Option<&Table<'_>>) -> ResourceKeys {
        let mut memory = None;
        let mut disk_free_min = DiskFreeMin::Auto;
        let mut bandwidth = Some(BANDWIDTH);
        let mut transfer_per_month = None;
        let mut connections = Connections::Auto;
        if let Some(table) = table {
            for (key, item) in table.iter() {
                let at = key.span().start;
                let name = key.get_ref().as_ref();
                if RESOURCES_KEYS.contains(&name) {
                    self.origins
                        .insert(format!("resources.{name}"), item.span().start);
                }
                match name {
                    "memory" => memory = self.memory(item),
                    "disk_free_min" => {
                        disk_free_min = self.disk_free_min(item).unwrap_or(disk_free_min);
                    }
                    "bandwidth" => {
                        bandwidth = self
                            .limit("resources.bandwidth", item, Quantity::Rate)
                            .unwrap_or(bandwidth);
                    }
                    "transfer_per_month" => {
                        transfer_per_month = self
                            .limit("resources.transfer_per_month", item, Quantity::Size)
                            .unwrap_or(transfer_per_month);
                    }
                    "connections" => connections = self.connections(item).unwrap_or(connections),
                    k => self.other_key(k, "resources", RESOURCES_KEYS, &[], at),
                }
            }
        }
        if !self.origins.contains_key("resources.memory") {
            let f = self.finding(
                "resources.memory",
                None,
                "required",
                "memory in [resources] is the one required key; write memory = \"6GB\" or more (bigbrotr init \
                 writes the computed need)"
                    .into(),
            );
            self.errors.push(f);
        }
        ResourceKeys {
            memory,
            disk_free_min,
            bandwidth,
            transfer_per_month,
            connections,
        }
    }

    fn table<'a, 'i>(&mut self, name: &str, item: &'a Item<'i>) -> Option<&'a Table<'i>> {
        match item.get_ref() {
            DeValue::Table(t) => Some(t),
            _ => {
                let message = format!("{name} = {} must be a table: [{name}]", self.written(item));
                self.error_at(name, item.span().start, "type", message);
                None
            }
        }
    }

    fn other_key(
        &mut self,
        key: &str,
        table: &str,
        known: &[&str],
        later: &[(&str, &str)],
        at: usize,
    ) {
        if ALERT_KEYS.contains(&key) {
            return; // alert_targets reported it
        }
        match later.iter().find(|(k, _)| *k == key) {
            Some((k, release)) => self.later(&format!("{k} in [{table}]"), at, release),
            None => {
                let mut candidates: Vec<&str> = known.to_vec();
                candidates.extend(later.iter().map(|(k, _)| *k));
                self.unknown(key, &format!("[{table}]"), &candidates, at);
            }
        }
    }

    fn later(&mut self, what: &str, at: usize, release: &str) {
        let message = format!(
            "{what} is read from {release}; this binary is bigbrotr {} ({RELEASE}); remove it",
            env!("CARGO_PKG_VERSION")
        );
        self.error_at(what, at, "later-release", message);
    }

    fn unknown(&mut self, key: &str, place: &str, candidates: &[&str], at: usize) {
        let near = candidates
            .iter()
            .map(|c| (distance(key, c), *c))
            .filter(|(d, _)| *d <= 2)
            .min();
        let message = match near {
            Some((_, c)) => format!("unknown key `{key}` in {place}; did you mean `{c}`?"),
            None => format!(
                "unknown key `{key}` in {place}; remove it (every key: docs/spec/config.md)"
            ),
        };
        self.error_at(key, at, "unknown-key", message);
    }

    /// An `[alerts]` table, or a key `notify_url` or `heartbeat_url` in any table: the message names the secret file
    /// and never prints the value.
    fn alert_targets(&mut self, table: &Table<'_>, path: &str) {
        for (key, item) in table.iter() {
            let name = key.get_ref().as_ref();
            let at = key.span().start;
            if path.is_empty() && name == "alerts" {
                self.error_at(
                    "alerts",
                    at,
                    "alert-target",
                    "[alerts] holds alert targets, which are credentials and never go in this file; remove the \
                     table and write each URL into its secret file, notify_url or heartbeat_url (docs/spec/deploy.md#monitoring)"
                        .into(),
                );
            } else if ALERT_KEYS.contains(&name) {
                let message = format!(
                    "{name} is an alert target, a credential that never goes in this file; remove the line and \
                     write the URL into the secret file {name} (docs/spec/deploy.md#monitoring)"
                );
                self.error_at(&format!("{path}{name}"), at, "alert-target", message);
            }
            self.alert_targets_in(item.get_ref(), &format!("{path}{name}"));
        }
    }

    /// The tables inside a value, also inside arrays, for `alert_targets`.
    fn alert_targets_in(&mut self, value: &DeValue<'_>, path: &str) {
        match value {
            DeValue::Table(t) => self.alert_targets(t, &format!("{path}.")),
            DeValue::Array(a) => {
                for (i, entry) in a.iter().enumerate() {
                    self.alert_targets_in(entry.get_ref(), &format!("{path}[{i}]"));
                }
            }
            _ => {}
        }
    }

    /// A list of relay URLs (`relays`, `canary`); `Ok(None)` inside for `"discovered"`, which only `relays` takes.
    /// `None`: an error was reported.
    fn relay_list(
        &mut self,
        key: &str,
        item: &Item<'_>,
        relays: bool,
    ) -> Option<Option<Vec<RelayUrl>>> {
        let at = item.span().start;
        let short = key.rsplit('.').next().unwrap_or(key);
        let list = match item.get_ref() {
            DeValue::Array(a) => a,
            DeValue::String(s) if relays && s == "discovered" => return Some(None),
            _ => {
                let other = if relays { "\"discovered\", or " } else { "" };
                let message = format!(
                    "{short} = {}: wrong type; write {other}a list of relay URLs, {short} = [\"wss://…\"]",
                    self.written(item)
                );
                self.error_at(key, at, "type", message);
                return None;
            }
        };
        if relays && list.is_empty() {
            self.error_at(
                key,
                at,
                "empty-relays",
                "relays = []: the list is empty, so nothing is collected; write at least one relay URL, or remove \
                 the line for \"discovered\""
                    .into(),
            );
            return None;
        }
        let mut out: Vec<RelayUrl> = Vec::new();
        let mut first: HashMap<RelayUrl, usize> = HashMap::new();
        let mut failed = false;
        for (i, entry) in list.iter().enumerate() {
            let entry_key = format!("{key}[{i}]");
            let at = entry.span().start;
            let written = self.written(entry);
            let DeValue::String(text) = entry.get_ref() else {
                self.error_at(
                    &entry_key,
                    at,
                    "type",
                    format!("{short}[{i}] = {written}: wrong type; write a URL in quotes"),
                );
                failed = true;
                continue;
            };
            match url::canonical(text) {
                Ok(u) if u.network() != Network::Clearnet => {
                    let message = format!(
                        "{short}[{i}] = {written}: network {} is read from v0.5; this binary ({RELEASE}) contacts \
                         only clearnet relays; remove it",
                        u.network()
                    );
                    self.error_at(&entry_key, at, "later-release", message);
                    failed = true;
                }
                Ok(u) => match first.get(&u) {
                    Some(j) => {
                        let message = format!(
                            "{short}[{i}] = {written} is {short}[{j}] after normalization ({u}); the second is \
                             ignored"
                        );
                        let f = self.finding(&entry_key, Some(at), "duplicate-relay", message);
                        self.warnings.push(f);
                    }
                    None => {
                        first.insert(u.clone(), i);
                        out.push(u);
                    }
                },
                Err(UrlError::Userinfo) => {
                    let message = format!(
                        "{short}[{i}] = {written}: credentials in a relay URL are refused; remove the part up to \
                         \"@\""
                    );
                    self.error_at(&entry_key, at, "credentials", message);
                    failed = true;
                }
                Err(e) => {
                    let message = format!(
                        "{short}[{i}] = {written}: the URL rules refuse it: {e} (docs/spec/census.md#url-rules); remove it \
                         or write the public URL of the relay"
                    );
                    self.error_at(&entry_key, at, "url-rules", message);
                    failed = true;
                }
            }
        }
        (!failed).then_some(Some(out))
    }

    fn networks(&mut self, item: &Item<'_>) -> Option<Vec<Network>> {
        let at = item.span().start;
        let DeValue::Array(list) = item.get_ref() else {
            let message = format!(
                "networks = {}: wrong type; write networks = [\"clearnet\"]",
                self.written(item)
            );
            self.error_at("collect.networks", at, "type", message);
            return None;
        };
        let mut out = Vec::new();
        for (i, entry) in list.iter().enumerate() {
            let key = format!("collect.networks[{i}]");
            let at = entry.span().start;
            match entry.get_ref() {
                DeValue::String(s) if s == "clearnet" => out.push(Network::Clearnet),
                DeValue::String(s) if s == "tor" => self.later(&key, at, "v0.5"),
                _ => {
                    let message = format!(
                        "networks[{i}] = {}: unknown network; the networks are \"clearnet\" and, from v0.5, \"tor\"",
                        self.written(entry)
                    );
                    self.error_at(&key, at, "type", message);
                }
            }
        }
        if list.is_empty() {
            self.error_at(
                "collect.networks",
                at,
                "type",
                "networks = []: no network, so nothing is contacted; write networks = [\"clearnet\"]".into(),
            );
        }
        Some(out)
    }

    fn provenance(&mut self, item: &Item<'_>) -> Option<bool> {
        match item.get_ref() {
            DeValue::String(s) if s == "all" => Some(true),
            DeValue::String(s) if s == "off" => Some(false),
            _ => {
                let message = format!(
                    "provenance = {}: write \"all\" (a sighting per relay and event) or \"off\" (none)",
                    self.written(item)
                );
                self.error_at("collect.provenance", item.span().start, "type", message);
                None
            }
        }
    }

    /// A level: `"full"`, `"lean"`, `"meta"` or `"skip"`. `shown` is the key as the message writes it.
    fn level(&mut self, key: &str, shown: &str, item: &Item<'_>) -> Option<Level> {
        let level = match item.get_ref() {
            DeValue::String(s) => kinds::parse_level(s),
            _ => None,
        };
        if level.is_none() {
            let written = self.written(item);
            let message = format!(
                "{shown} = {written}: unknown level {written}; levels are \"full\", \"lean\", \"meta\", \"skip\"; \
                 write one of them"
            );
            self.error_at(key, item.span().start, "level", message);
        }
        level
    }

    /// The rules of `[collect.kinds]` (docs/spec/config.md#kinds): each left side and its level, then the ranges
    /// that overlap without one containing the other.
    fn kind_rules(&mut self, table: &Table<'_>, keys: &mut CollectKeys) {
        for (key, item) in table.iter() {
            let at = key.span().start;
            let name = key.get_ref().as_ref();
            let path = format!("collect.kinds.{}", quoted(name));
            let shown = format!("kinds.{}", quoted(name));
            let left = match name {
                "encrypted" => Left::Encrypted,
                "regular" => Left::Class(KindClass::Regular),
                "replaceable" => Left::Class(KindClass::Replaceable),
                "addressable" => Left::Class(KindClass::Addressable),
                "ephemeral" => {
                    self.error_at(
                        &path,
                        at,
                        "ephemeral-class",
                        "kinds.ephemeral: ephemeral is not a rule; ephemeral kinds (20000 to 29999) are skip unless \
                         a number or a range names them; write one line per kind, such as \"20001\" = \"full\""
                            .into(),
                    );
                    continue;
                }
                _ if name.starts_with(|c: char| c.is_ascii_digit()) => match kind_left(name) {
                    Ok(left) => left,
                    Err(why) => {
                        self.error_at(&path, at, "kind", format!("{shown}: {why}"));
                        continue;
                    }
                },
                k => {
                    self.unknown(k, "[collect.kinds]", KINDS_KEYS, at);
                    continue;
                }
            };
            self.origins.insert(path.clone(), item.span().start);
            let Some(level) = self.level(&path, &shown, item) else {
                continue;
            };
            if let Some((a, b)) = left.span()
                && level == Level::Lean
                && a <= 29999
                && 20000 <= b
            {
                self.error_at(
                    &path,
                    item.span().start,
                    "ephemeral-lean",
                    format!(
                        "{shown} = \"lean\": lean is refused for an ephemeral kind (20000 to 29999): its signature \
                         could never be checked against a body that comes back later; write \"meta\" or \"full\""
                    ),
                );
                continue;
            }
            let rule = Rule {
                left,
                level,
                line: Some(self.line_of(at)),
            };
            if left == Left::Encrypted {
                keys.encrypted = rule;
            } else {
                keys.rules.push(rule);
            }
        }
        let ranges: Vec<(u16, u16, u32)> = keys
            .rules
            .iter()
            .filter_map(|r| match r.left {
                Left::Range(a, b) => Some((a, b, r.line.unwrap_or(0))),
                _ => None,
            })
            .collect();
        for (i, &(a, b, line)) in ranges.iter().enumerate() {
            for &(c, d, other) in &ranges[i + 1..] {
                let nested = (a <= c && d <= b) || (c <= a && b <= d);
                if a <= d && c <= b && !nested {
                    // Split the one that starts first where the other starts.
                    let ((lo, _), (hi_a, hi_b)) = if a < c {
                        ((a, b), (c, d))
                    } else {
                        ((c, d), (a, b))
                    };
                    let message = format!(
                        "kinds.\"{a}-{b}\" overlaps kinds.\"{c}-{d}\" (line {other}) and neither contains the other; \
                         split them, for example \"{lo}-{}\" and \"{hi_a}-{hi_b}\"",
                        hi_a - 1
                    );
                    let path = format!("collect.kinds.\"{a}-{b}\"");
                    let f = Finding {
                        key: path,
                        line: Some(line),
                        column: Some(1),
                        rule: "overlap".into(),
                        message,
                    };
                    self.errors.push(f);
                }
            }
        }
    }

    /// The levels of every kind, once the rules are valid; every kind `skip` is refused before v0.5.
    fn kinds(&mut self, collect: &CollectKeys) -> Option<Kinds> {
        if !self.errors.is_empty() {
            return None;
        }
        let kinds = match Kinds::new(collect.default, collect.encrypted, collect.rules.clone()) {
            Ok(k) => k,
            Err(e) => {
                let f = self.finding(
                    "collect.kinds",
                    self.origins.get("collect.kinds").copied(),
                    "kind",
                    format!("the rules of [collect.kinds] give no single level to some kind ({e}); remove the rule"),
                );
                self.errors.push(f);
                return None;
            }
        };
        if kinds.kept().next().is_none() {
            let f = self.finding(
                "collect.default",
                self.origins.get("collect.default").copied(),
                "all-skip",
                "every kind is skip, so nothing is stored; an installation that only measures relays is read from \
                 v0.5; keep at least one kind, for example \"0\" = \"full\" in [collect.kinds]"
                    .into(),
            );
            self.errors.push(f);
            return None;
        }
        Some(kinds)
    }

    /// A size string; `example` is the form a fix proposes.
    fn size(&mut self, key: &str, item: &Item<'_>, example: &str) -> Option<u64> {
        let at = item.span().start;
        let written = self.written(item);
        let short = key.rsplit('.').next().unwrap_or(key);
        let result = match item.get_ref() {
            DeValue::String(s) => size::parse(s),
            DeValue::Integer(_) | DeValue::Float(_) => Err(SizeError::NoUnit),
            _ => {
                let message = format!(
                    "{short} = {written}: wrong type; write a size in quotes, such as \"{example}\""
                );
                self.error_at(key, at, "type", message);
                return None;
            }
        };
        match result {
            Ok(bytes) => Some(bytes),
            Err(SizeError::NoUnit) => {
                let digits = written.trim_matches('"');
                let message = format!(
                    "{short} = {written}: a bare number has no unit; write \"{digits}GB\" or \"{digits}GiB\""
                );
                self.error_at(key, at, "unit", message);
                None
            }
            Err(e) => {
                let message =
                    format!("{short} = {written}: {e}; write a size such as \"{example}\"");
                self.error_at(key, at, "unit", message);
                None
            }
        }
    }

    fn event_size(&mut self, item: &Item<'_>) -> Option<u64> {
        let bytes = self.size("collect.max_event_size", item, "512KiB")?;
        if (MIN_EVENT_SIZE..=MAX_EVENT_SIZE).contains(&bytes) {
            return Some(bytes);
        }
        let message = format!(
            "max_event_size = {} is {bytes} bytes, outside \"1KiB\" to \"512KiB\" (1,024 to 524,288 bytes); a larger \
             event is rejected on every relay that serves it; write a size in that range",
            self.written(item)
        );
        self.error_at(
            "collect.max_event_size",
            item.span().start,
            "event-size",
            message,
        );
        None
    }

    fn memory(&mut self, item: &Item<'_>) -> Option<u64> {
        let bytes = self.size("resources.memory", item, "11GB")?;
        if bytes >= SMALLEST_MEMORY {
            return Some(bytes);
        }
        let message = format!(
            "memory = {} is below the smallest supported memory, \"6GB\"; write memory = \"6GB\" or more",
            self.written(item)
        );
        self.error_at(
            "resources.memory",
            item.span().start,
            "smallest-memory",
            message,
        );
        None
    }

    fn connections(&mut self, item: &Item<'_>) -> Option<Connections> {
        let at = item.span().start;
        match item.get_ref() {
            DeValue::String(s) if s == "auto" => return Some(Connections::Auto),
            DeValue::Integer(i) => {
                if let Some(n) = i64::from_str_radix(i.as_str(), i.radix())
                    .ok()
                    .and_then(|n| u64::try_from(n).ok())
                    .filter(|n| *n > 0)
                {
                    return Some(Connections::Fixed(n));
                }
            }
            _ => {}
        }
        let message = format!(
            "connections = {}: write \"auto\" or a whole number of sockets above 0",
            self.written(item)
        );
        self.error_at("resources.connections", at, "type", message);
        None
    }

    /// `since`: `"all"`, `"none"`, a past day `"YYYY-MM-DD"`, or a duration in its long form.
    fn since(&mut self, item: &Item<'_>) -> Option<Since> {
        let key = "collect.since";
        let at = item.span().start;
        let written = self.written(item);
        let DeValue::String(text) = item.get_ref() else {
            let message = format!(
                "since = {written}: wrong type; write \"all\", a date such as \"2025-01-01\", a duration such as \
                 \"180 days\", or \"none\""
            );
            self.error_at(key, at, "type", message);
            return None;
        };
        let refuse = |file: &mut File, rule: &str, why: String| {
            file.error_at(key, at, rule, format!("since = {written}: {why}"));
            None
        };
        match text.as_ref() {
            "all" => return Some(Since::All),
            "none" => return Some(Since::None),
            _ => {}
        }
        if let Some(day) = Date::parse_day(text) {
            if day > self.today {
                let why = format!(
                    "{day} is in the future (today is {}); write a past date, a duration such as \"12 months\", or \
                     \"all\"",
                    self.today
                );
                return refuse(self, "since-future", why);
            }
            return Some(Since::Day(day));
        }
        if let Some(month) = Date::parse_month(text) {
            let why = format!("a month is written as its first day; write \"{month}\"");
            return refuse(self, "time-window", why);
        }
        match duration(text) {
            Ok(since) => Some(since),
            Err(Some(long)) => {
                let rule = if text.contains(' ') {
                    "time-window"
                } else {
                    "short-duration"
                };
                refuse(self, rule, format!("write the long form, \"{long}\""))
            }
            Err(None) => {
                let why = "write \"all\", a date such as \"2025-01-01\", a duration such as \"180 days\", \
                           \"12 months\" or \"2 years\", or \"none\" for live only"
                    .to_owned();
                refuse(self, "time-window", why)
            }
        }
    }

    /// `disk_free_min`: `"auto"`, a size, or a percent from `"10%"` to `"50%"`.
    fn disk_free_min(&mut self, item: &Item<'_>) -> Option<DiskFreeMin> {
        let key = "resources.disk_free_min";
        let at = item.span().start;
        let written = self.written(item);
        let fix = "write \"auto\", a size such as \"200GB\" or a percent such as \"15%\"";
        let text = match item.get_ref() {
            DeValue::String(s) => s.as_ref(),
            DeValue::Integer(_) | DeValue::Float(_) => {
                let message = format!(
                    "disk_free_min = {written}: a bare number has no unit; write \"{written}GB\" or \"{written}%\""
                );
                self.error_at(key, at, "unit", message);
                return None;
            }
            _ => {
                let message = format!("disk_free_min = {written}: wrong type; {fix}");
                self.error_at(key, at, "type", message);
                return None;
            }
        };
        if text == "auto" {
            return Some(DiskFreeMin::Auto);
        }
        if let Some(digits) = text.strip_suffix('%') {
            let percent = digits
                .bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| digits.parse::<u8>().ok())
                .flatten()
                .filter(|p| DISK_PERCENT.contains(p));
            if let Some(p) = percent {
                return Some(DiskFreeMin::Percent(p));
            }
            let message = format!(
                "disk_free_min = {written}: a percent is a whole number from \"10%\" to \"50%\"; {fix}"
            );
            self.error_at(key, at, "disk-free-min", message);
            return None;
        }
        match size::parse(text) {
            Ok(bytes) => Some(DiskFreeMin::Bytes(bytes)),
            Err(SizeError::NoUnit) => {
                let message = format!(
                    "disk_free_min = {written}: a bare number has no unit; write \"{text}GB\" or \"{text}%\""
                );
                self.error_at(key, at, "unit", message);
                None
            }
            Err(e) => {
                self.error_at(
                    key,
                    at,
                    "unit",
                    format!("disk_free_min = {written}: {e}; {fix}"),
                );
                None
            }
        }
    }

    /// `bandwidth` (a rate) or `transfer_per_month` (a size); `"0"` is no limit, `None` inside.
    fn limit(&mut self, key: &str, item: &Item<'_>, quantity: Quantity) -> Option<Option<u64>> {
        let at = item.span().start;
        let written = self.written(item);
        let short = key.rsplit('.').next().unwrap_or(key);
        let (example, unit) = match quantity {
            Quantity::Rate => ("5MB/s", "MB/s"),
            Quantity::Size => ("500GB", "GB"),
        };
        let bare = |file: &mut File, digits: &str| {
            let message = format!(
                "{short} = {written}: a bare number has no unit; write \"{digits}{unit}\", or \"0\" for no limit"
            );
            file.error_at(key, at, "unit", message);
            None
        };
        let text = match item.get_ref() {
            DeValue::String(s) if s == "0" => return Some(None),
            DeValue::String(s) => s.as_ref(),
            DeValue::Integer(_) | DeValue::Float(_) => return bare(self, &written),
            _ => {
                let message = format!(
                    "{short} = {written}: wrong type; write a value in quotes, such as \"{example}\", or \"0\" for \
                     no limit"
                );
                self.error_at(key, at, "type", message);
                return None;
            }
        };
        let size = match quantity {
            Quantity::Size => text,
            Quantity::Rate => match text.strip_suffix("/s") {
                Some(t) => t,
                None if text.bytes().all(|b| b.is_ascii_digit()) => return bare(self, text),
                None => {
                    let message = format!(
                        "{short} = {written}: a rate is a size a second; write a rate such as \"{example}\""
                    );
                    self.error_at(key, at, "unit", message);
                    return None;
                }
            },
        };
        match size::parse(size) {
            Ok(0) => Some(None),
            Ok(bytes) => Some(Some(bytes)),
            Err(SizeError::NoUnit) => bare(self, size),
            Err(e) => {
                let message =
                    format!("{short} = {written}: {e}; write a value such as \"{example}\"");
                self.error_at(key, at, "unit", message);
                None
            }
        }
    }

    fn phase_two(&mut self, config: &Config, derived: &Derived, seeds: &Seeds) {
        self.collect_share(config, derived, seeds);
        if !self.errors.is_empty() {
            return;
        }
        self.levels(config);
        let c = &derived.collect;
        let relays = derived.load.relays;
        if c.live < relays {
            let what = match config.relays {
                Relays::Discovered => "active relays",
                Relays::Listed(_) => "listed relays",
            };
            let why = match config.connections {
                Connections::Fixed(n) if n < c.socket_room => format!(
                    "connections = {n} gives {} live sockets and a history pool of {}",
                    c.live, c.history_pool
                ),
                _ => format!(
                    "the collect share of memory {} GB holds {} sockets: {} live and the history floor of \
                     {HISTORY_FLOOR}",
                    gb(config.memory),
                    c.socket_room,
                    c.live
                ),
            };
            let message = format!(
                "{} of {} {what} get no live socket, only the daily req revisit: {why}; the computed need is {} \
                 GB: write memory = \"{}GB\" for every relay live, or list fewer relays",
                thousands(relays - c.live),
                thousands(relays),
                gb1(derived.need),
                derived.need.div_ceil(GB),
            );
            self.warn("resources.connections", "out-of-live", message);
        }
        let live_month = derived.load.live_month();
        if let Some(cap) = derived.transfer_per_month
            && live_month > cap
        {
            let message = format!(
                "expected live traffic is about {} GB a month (estimate: {} copies a day, 2,500 B a copy, 30.4 days; \
                 seed list {}), above transfer_per_month = {} GB; live is never limited, so history gets no quota. \
                 Raise transfer_per_month or list fewer relays",
                gb(live_month),
                thousands(derived.load.copies_per_day),
                derived.seeds_date,
                gb(cap),
            );
            self.warn("resources.transfer_per_month", "transfer", message);
        }
        if !config.provenance {
            self.warn(
                "collect.provenance",
                "provenance",
                "provenance = \"off\": no per-relay NIP-77 sets; each full audit round downloads the ids of every \
                 relay again (about 3.1 TB per round at 1.4 G events, estimate); relay presence, overlap and arrival \
                 spread will show \"not recorded\""
                    .into(),
            );
        }
    }

    /// The sockets: the collect share holds the fixed parts and the history floor, and `connections` fits in it
    /// (docs/spec/config.md#shares).
    fn collect_share(&mut self, config: &Config, derived: &Derived, seeds: &Seeds) {
        let at = |key: &str| self.origins.get(key).copied();
        let load = derived.load;
        let relays = load.relays;
        let c = &derived.collect;
        let share = derived.split.collect;
        let floor_held = c.socket_room >= HISTORY_FLOOR;
        if let (Relays::Discovered, false) = (&config.relays, floor_held) {
            let message = self.discovered_too_small(config, derived, seeds);
            let f = self.finding(
                "resources.memory",
                at("resources.memory"),
                "collect-share",
                message,
            );
            self.errors.push(f);
            return;
        }
        let parts = format!(
            "{} GB of message pool, {} GB of dedupe map ({} events a day, seed list {}), {} GB of working memory \
             and the {} GB pool floor",
            gb(MESSAGE_POOL),
            gb(c.map_bytes),
            thousands(c.events_per_day),
            derived.seeds_date,
            gb(WORKING_MEMORY),
            gb(POOL_FLOOR),
        );
        // The share must hold the fixed parts and the history floor; `n` must fit in the room as well. `asked` is what
        // a fix must hold: every listed relay live with the full history pool ("auto"), or `n`, never below the
        // floor, so every fix that the error names passes once applied.
        let (asked, refused) = match config.connections {
            Connections::Auto => (
                derived::sockets_needed(relays, config.bandwidth),
                !floor_held,
            ),
            Connections::Fixed(n) => (n.max(HISTORY_FLOOR), !floor_held || n > c.socket_room),
        };
        if !refused {
            return;
        }
        // What to write in the file; "List at most" comes first when a shorter list holds the sockets asked for.
        let mut writes = Vec::new();
        if let Connections::Fixed(_) = config.connections
            && floor_held
        {
            writes.push(format!("connections <= {}, \"auto\"", c.socket_room));
        }
        // No `memory` holds `n` sockets when their need is above `u64::MAX` bytes: then only a smaller `connections`
        // passes, and with the floor not held it needs the memory of "auto" as well.
        match derived::memory_for(asked, load.events_per_day) {
            Some(gb) => writes.push(format!("memory >= \"{gb}GB\"")),
            None if !floor_held => {
                let auto = derived::sockets_needed(relays, config.bandwidth);
                if let Some(gb) = derived::memory_for(auto, load.events_per_day) {
                    writes.push(format!("connections = \"auto\" and memory >= \"{gb}GB\""));
                }
            }
            None => {}
        }
        let writes = writes.join(", or ");
        // The largest list that holds the sockets asked for: the map grows with the relays, so count down.
        let listed: Vec<&str> = match &config.relays {
            Relays::Listed(l) => l.iter().map(RelayUrl::as_str).collect(),
            Relays::Discovered => Vec::new(),
        };
        let fits = (1..listed.len()).rev().find(|&k| {
            let shorter = Load::listed(seeds, listed[..k].iter().copied());
            let room = derived::room_for(share, shorter.events_per_day);
            match config.connections {
                Connections::Auto => {
                    room >= derived::sockets_needed(shorter.relays, config.bandwidth)
                }
                Connections::Fixed(_) => room >= asked,
            }
        });
        let fixes = match fits {
            Some(k) => format!("List at most {k} relays, or write {writes}"),
            None => format!("Write {writes}"),
        };
        let what = match config.connections {
            Connections::Auto => format!(
                "{relays} listed relays need {asked} sockets (one live socket each, the history pool and at \
                 least the history floor of {HISTORY_FLOOR}):"
            ),
            Connections::Fixed(n) if n >= HISTORY_FLOOR => format!("connections = {n} needs"),
            Connections::Fixed(n) => {
                format!("connections = {n} needs the history floor of {HISTORY_FLOOR} sockets:")
            }
        };
        let reserve = u128::from(asked) * u128::from(SOCKET);
        let message = format!(
            "{what} {} GB of socket reserve ({asked} × 576 KiB), plus {parts}: {} GB; the collect share of memory \
             {} GB is {} GB. {fixes}",
            gb(reserve),
            gb(reserve + u128::from(derived::fixed_parts(c.map_bytes))),
            gb(config.memory),
            gb(share),
        );
        let key = match config.connections {
            Connections::Fixed(_) if floor_held => "resources.connections",
            _ => "resources.memory",
        };
        let f = self.finding(key, at(key), "collect-share", message);
        self.errors.push(f);
    }

    /// `relays = "discovered"` with a collect share below its fixed parts: the smallest memory that holds them, the
    /// memory of every relay live, and the largest `seeds:N` whose computed need fits (docs/spec/config.md#errors).
    fn discovered_too_small(&self, config: &Config, derived: &Derived, seeds: &Seeds) -> String {
        let load = derived.load;
        let c = &derived.collect;
        let fixed = derived::fixed_parts(c.map_bytes) + HISTORY_FLOOR * SOCKET;
        // The floor of 20 sockets fits far below `u64::MAX` bytes; the largest memory is the bound all the same.
        let smallest =
            derived::memory_for(HISTORY_FLOOR, load.events_per_day).unwrap_or(u64::MAX / GB);
        let live_then = Collect::of(
            Split::of(smallest * GB).collect,
            load.relays,
            load.events_per_day,
            config.bandwidth,
            config.connections,
        )
        .live;
        let fits = (1..=seeds.lines.len()).rev().find_map(|n| {
            let l = Load::first_lines(seeds, n);
            let need = derived::need(
                derived::sockets_of_need(l.relays, config.bandwidth),
                l.events_per_day,
            );
            (need <= config.memory).then_some((n, need))
        });
        let mut fixes = vec![
            format!(
                "memory >= \"{smallest}GB\" ({} of {} relays live)",
                thousands(live_then),
                thousands(load.relays)
            ),
            format!(
                "memory >= \"{}GB\" (every relay live)",
                derived.need.div_ceil(GB)
            ),
        ];
        if let Some((n, need)) = fits {
            fixes.push(format!(
                "relays = the first {n} URLs of config/seeds.txt (seeds:{n}, need {} GB)",
                gb1(need)
            ));
        }
        let last = fixes.pop().unwrap_or_default();
        format!(
            "memory = \"{}GB\" gives collect {} GB; with relays = \"discovered\" ({} active relays, {} events a day, \
             seed list {}) its fixed parts need {} GB: message pool {}, dedupe map {}, work {}, pool floor {}, \
             history floor {HISTORY_FLOOR} × 576 KiB = {}. Write {}, or {last}",
            gb_short(config.memory),
            gb(derived.split.collect),
            thousands(load.relays),
            millions(load.events_per_day),
            derived.seeds_date,
            gb(fixed),
            gb(MESSAGE_POOL),
            gb(c.map_bytes),
            gb(WORKING_MEMORY),
            gb(POOL_FLOOR),
            gb(HISTORY_FLOOR * SOCKET),
            fixes.join(", "),
        )
    }

    /// The warnings and the note of the levels (docs/spec/config.md#filters, #errors).
    fn levels(&mut self, config: &Config) {
        let kinds = &config.kinds;
        // `skip` inside an open default: relays keep those kinds, so each audit fetches them again to drop them.
        if kinds.default.level != Level::Skip {
            let skipped: Vec<Rule> = kinds
                .rules
                .iter()
                .chain([&kinds.encrypted])
                .filter(|r| r.level == Level::Skip && r.line.is_some())
                .filter(|r| r.left.span().is_none_or(|(a, b)| a < 20000 || b > 29999))
                .copied()
                .collect();
            for r in skipped {
                let key = format!("collect.kinds.{}", r.left.key());
                let what = match r.left {
                    Left::Encrypted => {
                        format!("the encrypted kinds {}", kinds::runs(kinds::ENCRYPTED))
                    }
                    Left::Class(c) => format!("the {} kinds", kinds::class_name(Some(c))),
                    Left::Kind(k) => format!("kind {k}"),
                    Left::Range(a, b) => format!("kinds {a}-{b}"),
                    Left::Default => "these kinds".into(),
                };
                let message = format!(
                    "kinds.{} = \"skip\" with {}: relays keep {what}, so every audit downloads those bodies again to \
                     drop them; consider \"meta\" (about 42 B per event)",
                    r.left.key(),
                    kinds::text(&kinds.default),
                );
                self.warn(&key, "skip-refetch", message);
            }
        }
        // Kinds 5 and 62 carry the deletion and vanish requests of the replaceable and addressable kinds kept.
        let current: Vec<u16> = kinds
            .kept()
            .filter(|&k| {
                matches!(
                    bigbrotr_core::Kind(k).class(),
                    Some(KindClass::Replaceable | KindClass::Addressable)
                )
            })
            .take(9)
            .collect();
        let low: Vec<u16> = [5, 62]
            .into_iter()
            .filter(|&k| kinds::rank(kinds.level(k)) < kinds::rank(Level::Lean))
            .collect();
        if !current.is_empty() && !low.is_empty() {
            let decides = kinds.decide(low[0]);
            let kept = if current.len() <= 8 {
                let list: Vec<String> = current.iter().map(u16::to_string).collect();
                format!("replaceable or addressable kinds {}", list.join(", "))
            } else {
                "replaceable or addressable kinds".to_owned()
            };
            let low_text: Vec<String> = low.iter().map(u16::to_string).collect();
            let add: Vec<String> = low.iter().map(|k| format!("\"{k}\" = \"lean\"")).collect();
            let message = format!(
                "{} keeps {kept} but not kind {} at lean or richer: deleted and vanished events show as live in \
                 bb.current_*; add {}",
                decides.rule,
                low_text.join(" and "),
                add.join(" and "),
            );
            let f = Finding {
                key: "collect.kinds".into(),
                line: decides.line,
                column: decides.line.map(|_| 1),
                rule: "deletions".into(),
                message,
            };
            self.warnings.push(f);
        }
        let encrypted = json!(kinds::level_name(kinds.encrypted.level));
        if kinds.encrypted.level != Level::Full
            && build::not_applied("collect.kinds.encrypted", &encrypted).is_none()
        {
            self.notes.push(
                "encrypted content is not stored; to keep it: encrypted = \"full\" in [collect.kinds]".into(),
            );
        }
    }

    /// Every value used, with its origin (docs/spec/config.md#config-check).
    fn values(&self, config: &Config, derived: &Derived) -> Vec<Setting> {
        let origin = |key: &str| match self.origins.get(key) {
            Some(&o) => format!("{}:{}", self.name, self.position(o).0),
            None => "default".to_owned(),
        };
        let setting = |key: &str, value: Value, origin: String| Setting {
            key: key.to_owned(),
            not_applied: build::not_applied(key, &value).map(str::to_owned),
            value,
            origin,
        };
        let (relays, inputs) = match &config.relays {
            Relays::Discovered => (json!("discovered"), "active relays"),
            Relays::Listed(l) => (
                json!(l.iter().map(RelayUrl::as_str).collect::<Vec<_>>()),
                "listed relays",
            ),
        };
        let networks: Vec<&str> = config.networks.iter().map(|n| n.as_str()).collect();
        let since = match derived.since {
            Window::All => "all".to_owned(),
            Window::LiveOnly => "none".to_owned(),
            Window::From(d) => d.to_string(),
        };
        let kinds = &config.kinds;
        let mut values = vec![
            setting("collect.relays", relays, origin("collect.relays")),
            setting(
                "collect.networks",
                json!(networks),
                origin("collect.networks"),
            ),
            setting("collect.since", json!(since), origin("collect.since")),
            setting(
                "collect.provenance",
                json!(if config.provenance { "all" } else { "off" }),
                origin("collect.provenance"),
            ),
            setting(
                "collect.default",
                json!(kinds::level_name(kinds.default.level)),
                origin("collect.default"),
            ),
            setting(
                "collect.kinds.encrypted",
                json!(kinds::level_name(kinds.encrypted.level)),
                origin("collect.kinds.encrypted"),
            ),
        ];
        for r in &kinds.rules {
            let key = format!("collect.kinds.{}", r.left.key());
            let value = json!(kinds::level_name(r.level));
            values.push(Setting {
                not_applied: build::rule_not_applied(r, &key, &value).map(str::to_owned),
                origin: origin(&key),
                key,
                value,
            });
        }
        let c = &derived.collect;
        let disk = match config.disk_free_min {
            DiskFreeMin::Auto => (
                json!(AUTO_FLOOR),
                format!(
                    "computed: auto, the {} GB floor (no partition yet)",
                    gb_short(AUTO_FLOOR)
                ),
            ),
            DiskFreeMin::Bytes(b) => (json!(b), origin("resources.disk_free_min")),
            DiskFreeMin::Percent(p) => (json!(format!("{p}%")), origin("resources.disk_free_min")),
        };
        let connections = match config.connections {
            Connections::Auto => format!("computed: {inputs}, bandwidth"),
            Connections::Fixed(_) => origin("resources.connections"),
        };
        values.extend([
            setting("ephemeral kinds", json!("skip"), "default".into()),
            setting(
                "collect.max_event_size",
                json!(config.max_event_size),
                origin("collect.max_event_size"),
            ),
            setting(
                "census.canary",
                json!(
                    config
                        .canary
                        .iter()
                        .map(RelayUrl::as_str)
                        .collect::<Vec<_>>()
                ),
                origin("census.canary"),
            ),
            setting(
                "resources.memory",
                json!(config.memory),
                origin("resources.memory"),
            ),
            setting(
                "resources.connections",
                json!({"sockets": c.sockets(), "live": c.live, "history": c.history_pool}),
                connections,
            ),
            setting("resources.disk_free_min", disk.0, disk.1),
            setting(
                "resources.bandwidth",
                json!(config.bandwidth.unwrap_or(0)),
                origin("resources.bandwidth"),
            ),
            setting(
                "resources.transfer_per_month",
                json!(config.transfer_per_month.unwrap_or(0)),
                origin("resources.transfer_per_month"),
            ),
        ]);
        values
    }
}

/// `true` for a table with no key: a header that sets nothing.
fn is_empty_table(item: &Item<'_>) -> bool {
    matches!(item.get_ref(), DeValue::Table(t) if t.is_empty())
}

/// A key of `[collect.kinds]` as a path writes it: `"7"` in quotes, `encrypted` bare.
fn quoted(name: &str) -> String {
    if name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !name.starts_with(|c: char| c.is_ascii_digit())
    {
        name.to_owned()
    } else {
        format!("\"{name}\"")
    }
}

/// `"7"` or `"30000-30099"`: whole numbers from 0 to 65535, no leading zero, a range low to high.
fn kind_left(name: &str) -> Result<Left, String> {
    let number = |s: &str| -> Result<u16, String> {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!(
                "\"{s}\" is not a kind; write a number such as \"7\" or a range such as \"30000-30099\""
            ));
        }
        if s.len() > 1 && s.starts_with('0') {
            return Err(format!(
                "a kind has no leading zeros; write \"{}\"",
                s.trim_start_matches('0').max("0")
            ));
        }
        s.parse::<u16>()
            .map_err(|_| format!("kind {s} is out of 0 to 65535, the kinds an event can have; write a kind in that range"))
    };
    match name.split_once('-') {
        None => number(name).map(Left::Kind),
        Some((a, b)) => {
            let (a, b) = (number(a)?, number(b)?);
            if a > b {
                return Err(format!("the range starts above its end; write \"{b}-{a}\""));
            }
            Ok(Left::Range(a, b))
        }
    }
}

/// GB with one decimal: the computed need.
pub(crate) fn gb1(bytes: u64) -> String {
    let tenths = (bytes + GB / 20) / (GB / 10);
    format!("{}.{}", tenths / 10, tenths % 10)
}

/// GB with no decimals when whole: `"6GB"`, `10 GB`.
fn gb_short(bytes: u64) -> String {
    if bytes.is_multiple_of(GB) {
        (bytes / GB).to_string()
    } else {
        gb(bytes)
    }
}

/// `3.0 M`.
fn millions(n: u64) -> String {
    let tenths = (n + 50_000) / 100_000;
    format!("{}.{} M", tenths / 10, tenths % 10)
}

#[derive(Clone, Copy)]
enum Quantity {
    Size,
    Rate,
}

/// A duration in the long form of the file: `"180 days"`, `"1 month"`, `"2 years"`. On a short or a misspelt form,
/// `Err` with the long form to propose, when one is clear.
fn duration(text: &str) -> Result<Since, Option<String>> {
    let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    let n: u32 = digits.parse().map_err(|_| None)?;
    let word = text[digits.len()..].trim_start();
    let unit = match word {
        "d" | "day" | "days" => Unit::Days,
        "m" | "mo" | "month" | "months" => Unit::Months,
        "y" | "year" | "years" => Unit::Years,
        "w" | "week" | "weeks" => return Err(Some(format!("{} days", n.saturating_mul(7)))),
        _ => return Err(None),
    };
    let name = match unit {
        Unit::Days => "day",
        Unit::Months => "month",
        Unit::Years => "year",
    };
    let long = if n == 1 {
        format!("1 {name}")
    } else {
        format!("{n} {name}s")
    };
    // The singular is accepted for 1 only; one space, no other form.
    if text == long || text == format!("{n} {name}s") {
        Ok(Since::Back(n, unit))
    } else {
        Err(Some(long))
    }
}

/// The edit distance of two short keys, for "did you mean".
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let next = (prev + usize::from(ca != *cb))
                .min(row[j] + 1)
                .min(row[j + 1] + 1);
            prev = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::as_conversions)]

    use super::*;

    fn spec(file: &str) -> String {
        std::fs::read_to_string(format!(
            "{}/../../docs/spec/{file}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    /// The table rows after `anchor`, as trimmed cells without the empty edges.
    fn rows(text: &str, anchor: &str) -> Vec<Vec<String>> {
        let part = text
            .split(&format!("<a id=\"{anchor}\"></a>"))
            .nth(1)
            .unwrap();
        part.lines()
            .filter(|l| l.starts_with("| "))
            .map(|l| {
                let cells: Vec<String> = l.split('|').map(|c| c.trim().to_owned()).collect();
                cells[1..cells.len() - 1].to_vec()
            })
            .collect()
    }

    /// The first number of a cell, without thousands commas.
    fn first(cell: &str) -> f64 {
        let n: String = cell
            .trim_start_matches(|c: char| !c.is_ascii_digit())
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == ',')
            .filter(|c| *c != ',')
            .collect();
        n.trim_end_matches('.')
            .parse()
            .unwrap_or_else(|_| panic!("no number in {cell:?}"))
    }

    fn near(got: u64, cell: &str, unit: f64, what: &str) {
        let want = first(cell);
        let got = got as f64 / unit;
        // The table rounds to its last digit.
        let digits = cell.split_once('.').map_or(0, |(_, f)| {
            f.chars().take_while(char::is_ascii_digit).count()
        });
        let half = 0.5 / 10f64.powi(i32::try_from(digits).unwrap()) + 1e-9;
        assert!(
            (got - want).abs() <= half,
            "{what}: {got} against the table's {cell}"
        );
    }

    /// Property: the derived sockets and pools equal the columns of the collector share table, the load test machine
    /// included (10 M events a day, which no file can name before the seed list), and the live + history split of
    /// the worked cases. Source of truth: the tables of docs/spec/flow.md#permits and docs/spec/config.md#shares,
    /// read from the spec text.
    #[test]
    fn derived_matches_spec() {
        let flow = rows(&spec("flow.md"), "permits");
        let row = |label: &str| -> &Vec<String> {
            flow.iter()
                .find(|r| r[0].starts_with(label))
                .unwrap_or_else(|| panic!("no row {label:?} in flow.md#permits"))
        };
        let columns = row("").len() - 1;
        assert_eq!(columns, 3, "{:?}", row(""));
        for col in 1..=columns {
            let inputs: Vec<&str> = row("memory · active relays")[col].split('·').collect();
            let memory = (first(inputs[0]) * 1e9) as u64;
            let relays = first(inputs[1]) as u64;
            let bandwidth = (first(inputs[2]) * 1e6) as u64;
            let events = (first(inputs[3]) * 1e6) as u64;
            let split = Split::of(memory);
            let c = Collect::of(
                split.collect,
                relays,
                events,
                Some(bandwidth),
                Connections::Auto,
            );
            let what = |w: &str| format!("{} {w}", row("")[col]);
            let sockets = &row("sockets: live + history pool")[col];
            assert_eq!(
                sockets.replace(',', ""),
                format!("{} + {} = {}", c.live, c.history_pool, c.sockets()),
                "{}",
                what("sockets")
            );
            near(
                split.collect,
                &row("collector share")[col],
                1e9,
                &what("share"),
            );
            near(
                c.sockets() * SOCKET,
                &row("socket reserve")[col],
                1e9,
                &what("reserve"),
            );
            near(c.map_bytes, &row("dedupe map")[col], 1e9, &what("map"));
            near(c.rest, &row("rest: pools")[col], 1e9, &what("rest"));
            near(
                c.live_bytes,
                &row("live pool")[col],
                1e6,
                &what("live pool"),
            );
            near(
                c.history_cap,
                &row("history cap")[col],
                1e6,
                &what("history cap"),
            );
            near(c.cold_total, &row("cold buffers")[col], 1e6, &what("cold"));
            let left = c.rest - c.live_bytes - c.history_cap - c.cold_total;
            near(left, &row("left for open windows")[col], 1e9, &what("left"));
        }

        // The worked cases: memory, relays and events a day give the socket room and live + history.
        let cases = rows(&spec("config.md"), "shares");
        let mut checked = 0;
        for case in cases
            .iter()
            .filter(|r| r.len() == 6 && r[1].starts_with("`\""))
        {
            let memory = (first(&case[1]) * 1e9) as u64;
            let relays = first(&case[2]) as u64;
            let rate = case[2].split('·').nth(1).unwrap();
            // A seed-list case gives its coverage share of the network rate of 3 M a day.
            let events = match rate
                .split_once('(')
                .map(|(_, p)| p)
                .filter(|p| p.contains('%'))
            {
                Some(share) => (first(share) * 30_000.0).round() as u64,
                None => (first(rate) * 1e6) as u64,
            };
            let split = Split::of(memory);
            let c = Collect::of(
                split.collect,
                relays,
                events,
                Some(BANDWIDTH),
                Connections::Auto,
            );
            if case[3].starts_with("none") {
                assert!(
                    c.socket_room < HISTORY_FLOOR,
                    "{}: room {}",
                    case[0],
                    c.socket_room
                );
            } else {
                assert_eq!(c.socket_room, first(&case[3]) as u64, "{}", case[0]);
                let split_cell = case[4].replace(',', "");
                let want = split_cell.split(';').next().unwrap();
                assert_eq!(
                    want,
                    format!("{} + {} = {}", c.live, c.history_pool, c.sockets()),
                    "{}",
                    case[0]
                );
            }
            checked += 1;
        }
        assert_eq!(checked, 8, "the worked cases of config.md#shares");

        // A cap takes from the history pool first, down to the floor, then from live.
        let split = Split::of(24 * GB);
        let cap = |n| {
            let c = Collect::of(
                split.collect,
                2000,
                10_000_000,
                Some(20 * 1_000_000),
                Connections::Fixed(n),
            );
            (c.live, c.history_pool)
        };
        assert_eq!(cap(5000), (2000, 1600));
        assert_eq!(cap(3000), (2000, 1000));
        assert_eq!(cap(2020), (2000, 20));
        assert_eq!(cap(1000), (980, 20));
        assert_eq!(cap(10), (0, 10));
    }

    /// Property: `disk_free_min` gives the four thresholds × 1, × 4/3, × 5/3, × 2. Source of truth: the columns
    /// of the table of docs/spec/flow.md#disk (180 GB and "15%"), and 200 GB computed by hand.
    #[test]
    fn disk_thresholds_match_spec() {
        let table = rows(&spec("flow.md"), "disk");
        let column = |col: usize| -> Vec<f64> {
            ["ClickHouse", "collection guard", "history guard", "alert"]
                .iter()
                .map(|label| {
                    let r = table.iter().find(|r| r[0].starts_with(label)).unwrap();
                    // The alert cell names the growth rule first; its free-space value is the last number.
                    let cell = r[col]
                        .rsplit(['<', ' '])
                        .find(|w| w.starts_with(|c: char| c.is_ascii_digit()));
                    first(cell.unwrap_or(&r[col]))
                })
                .collect()
        };
        let all = |d: Disk| [d.refuse, d.collection_stop, d.history_stop, d.alert];
        let bytes = all(Disk::of(DiskFreeMin::Bytes(180 * GB))).map(|f| match f {
            Free::Bytes(b) => b as f64 / 1e9,
            Free::BasisPoints(_) => panic!("bytes"),
        });
        assert_eq!(bytes.to_vec(), column(1));
        let percent = all(Disk::of(DiskFreeMin::Percent(15))).map(|f| match f {
            Free::BasisPoints(bp) => bp as f64 / 100.0,
            Free::Bytes(_) => panic!("percent"),
        });
        assert_eq!(percent.to_vec(), column(2));
        assert_eq!(
            all(Disk::of(DiskFreeMin::Bytes(200 * GB))),
            [
                Free::Bytes(200_000_000_000),
                Free::Bytes(266_666_666_666),
                Free::Bytes(333_333_333_333),
                Free::Bytes(400_000_000_000),
            ]
        );
    }
}
