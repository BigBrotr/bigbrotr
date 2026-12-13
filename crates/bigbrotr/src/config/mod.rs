//! `bigbrotr.toml` (docs/spec/config.md): the v0.2 keys read into `Config` (phase one: syntax, keys, types, units),
//! then `Derived`, the limits that `memory`, the relays, `bandwidth` and `disk_free_min` give (phase two: checks across
//! keys). `config check` and every role run this one code, so a role never starts with a file that `config check`
//! refuses.

mod derived;
mod size;

use std::collections::HashMap;
use std::path::Path;

use bigbrotr_core::url::{self, Network, RelayUrl, UrlError};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Value, json};
use toml::Spanned;
use toml::de::{DeTable, DeValue};

use crate::date::Date;
use crate::render::thousands;
pub(crate) use derived::{
    COLD_PER_RELAY, Collect, Connections, Disk, DiskFreeMin, Free, HISTORY_FLOOR, MAP_DAYS,
    MAP_ENTRY, MESSAGE_POOL, POOL_FLOOR, SOCKET, Split, WORKING_MEMORY,
};
use derived::{FIRST_LINE_RATE, NETWORK_RATE};
pub(crate) use size::gb;
use size::{GB, KIB, SizeError};

/// The release whose keys this binary reads.
const RELEASE: &str = "v0.2";

const SMALLEST_MEMORY: u64 = 6 * GB;
const MIN_EVENT_SIZE: u64 = KIB;
const MAX_EVENT_SIZE: u64 = 512 * KIB;
/// The WebSocket message limit is `max_event_size` plus this (docs/spec/config.md#event-size).
const MESSAGE_MARGIN: u64 = KIB;
/// `disk_free_min` before v0.3, where `"auto"` is not read: the floor of `"auto"` on a new installation.
const DISK_FREE_MIN: u64 = 10 * GB;
const DISK_PERCENT: std::ops::RangeInclusive<u8> = 10..=50;
/// `bandwidth = "5MB/s"`.
const BANDWIDTH: u64 = 5_000_000;

/// The v0.2 keys, each as the file holds it or as its default.
#[derive(Debug)]
pub(crate) struct Config {
    /// Canonical, first occurrence kept (docs/spec/config.md#which-relays).
    pub(crate) relays: Vec<RelayUrl>,
    pub(crate) networks: Vec<Network>,
    pub(crate) since: Since,
    pub(crate) max_event_size: u64,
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
    pub(crate) collect: Collect,
    pub(crate) disk: Disk,
    pub(crate) bandwidth: Option<u64>,
    pub(crate) transfer_per_month: Option<u64>,
    /// Expected live bytes of a month (estimate, docs/spec/config.md#resources).
    pub(crate) live_month: u64,
    pub(crate) since: Window,
}

impl Derived {
    fn of(config: &Config, today: Date) -> Derived {
        let split = Split::of(config.memory);
        let relays = len(&config.relays);
        Derived {
            split,
            message_limit: config.max_event_size + MESSAGE_MARGIN,
            collect: Collect::of(
                split.collect,
                relays,
                derived::events_per_day(relays),
                config.bandwidth,
                config.connections,
            ),
            disk: Disk::of(config.disk_free_min),
            bandwidth: config.bandwidth,
            transfer_per_month: config.transfer_per_month,
            live_month: derived::live_month(relays),
            since: config.since.resolve(today),
        }
    }
}

fn len<T>(v: &[T]) -> u64 {
    u64::try_from(v.len()).unwrap_or(u64::MAX)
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
    /// `since-future`, `disk-free-min`, `collect-share`, `duplicate-relay`, `out-of-live`, `transfer`, `toml`,
    /// `file`.
    pub(crate) rule: String,
    pub(crate) message: String,
}

/// A value used, with its origin: `<file>:<line>`, `default` or `computed: <inputs>`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub(crate) struct Setting {
    pub(crate) key: String,
    pub(crate) value: Value,
    pub(crate) origin: String,
}

/// What `check` found. `valid` is set when there is no error.
pub(crate) struct Checked {
    pub(crate) values: Vec<Setting>,
    pub(crate) errors: Vec<Finding>,
    pub(crate) warnings: Vec<Finding>,
    pub(crate) valid: Option<(Config, Derived)>,
}

/// Reads and checks the file at `path` on the day `today` (UTC): phase two runs only when phase one found no error, and
/// all errors of a phase come out together (docs/spec/config.md#errors).
pub(crate) fn check(path: &Path, today: Date) -> Checked {
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let mut file = File {
        name,
        text: String::new(),
        errors: Vec::new(),
        warnings: Vec::new(),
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
            return file.finish(None);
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
    let valid = config.filter(|_| file.errors.is_empty()).and_then(|c| {
        let derived = Derived::of(&c, today);
        file.phase_two(&c, &derived);
        file.errors.is_empty().then_some((c, derived))
    });
    file.finish(valid)
}

struct File {
    /// The file name, as an origin names it (`bigbrotr.toml:9`).
    name: String,
    text: String,
    errors: Vec<Finding>,
    warnings: Vec<Finding>,
    /// The byte offset of each key written in the file.
    origins: HashMap<&'static str, usize>,
    /// A `since` after it is an error.
    today: Date,
}

/// Keys of later releases: an error that names the release, not an unknown key (docs/spec/config.md#errors).
const LATER_TABLES: &[(&str, &str)] = &[
    ("identity", "v0.5"),
    ("census", "v0.3"),
    ("rank", "v0.10"),
    ("serve", "v0.6"),
    ("search", "v0.9"),
];
const COLLECT_KEYS: &[&str] = &["relays", "networks", "since", "max_event_size"];
const COLLECT_LATER: &[(&str, &str)] = &[
    ("keep", "v0.4"),
    ("provenance", "v0.3"),
    ("default", "v0.3"),
    ("auth", "v0.5"),
    ("kinds", "v0.3"),
];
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

impl File {
    fn finish(mut self, valid: Option<(Config, Derived)>) -> Checked {
        // In the order of the file; a missing key (no line) last.
        let order = |f: &Finding| (f.line.is_none(), f.line, f.column);
        self.errors.sort_by_key(order);
        self.warnings.sort_by_key(order);
        let values = valid
            .as_ref()
            .map(|(c, d)| self.values(c, d))
            .unwrap_or_default();
        Checked {
            values,
            errors: self.errors,
            warnings: self.warnings,
            valid,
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

    /// The value as written in the file, for a message.
    fn written(&self, item: &Item<'_>) -> String {
        let span = item.span();
        self.text.get(span).unwrap_or("").trim().to_owned()
    }

    fn phase_one(&mut self, root: &Table<'_>) -> Option<Config> {
        self.alert_targets(root, "");
        let mut collect = None;
        let mut resources = None;
        for (key, item) in root.iter() {
            let at = key.span().start;
            match key.get_ref().as_ref() {
                "collect" => collect = self.table("collect", item),
                "resources" => resources = self.table("resources", item),
                "alerts" => {} // alert_targets reported it
                k => match LATER_TABLES.iter().find(|(t, _)| *t == k) {
                    Some((t, release)) => self.later(&format!("[{t}]"), at, release),
                    None => self.unknown(k, "the top level", &["collect", "resources"], at),
                },
            }
        }

        let mut relays = None;
        let mut networks = vec![Network::Clearnet];
        let mut since = Since::All;
        let mut max_event_size = MAX_EVENT_SIZE;
        if let Some(table) = collect {
            for (key, item) in table.iter() {
                let at = key.span().start;
                match key.get_ref().as_ref() {
                    "relays" => {
                        self.origins.insert("collect.relays", at);
                        relays = self.relays(item);
                    }
                    "networks" => {
                        self.origins.insert("collect.networks", at);
                        networks = self.networks(item).unwrap_or(networks);
                    }
                    "since" => {
                        self.origins.insert("collect.since", at);
                        since = self.since(item).unwrap_or(since);
                    }
                    "max_event_size" => {
                        self.origins.insert("collect.max_event_size", at);
                        max_event_size = self.event_size(item).unwrap_or(max_event_size);
                    }
                    k => self.other_key(k, "collect", COLLECT_KEYS, COLLECT_LATER, at),
                }
            }
        }
        let mut memory = None;
        let mut disk_free_min = DiskFreeMin::Bytes(DISK_FREE_MIN);
        let mut bandwidth = Some(BANDWIDTH);
        let mut transfer_per_month = None;
        let mut connections = Connections::Auto;
        if let Some(table) = resources {
            for (key, item) in table.iter() {
                let at = key.span().start;
                match key.get_ref().as_ref() {
                    "memory" => {
                        self.origins.insert("resources.memory", at);
                        memory = self.memory(item);
                    }
                    "disk_free_min" => {
                        self.origins.insert("resources.disk_free_min", at);
                        disk_free_min = self.disk_free_min(item).unwrap_or(disk_free_min);
                    }
                    "bandwidth" => {
                        self.origins.insert("resources.bandwidth", at);
                        bandwidth = self
                            .limit("resources.bandwidth", item, Quantity::Rate)
                            .unwrap_or(bandwidth);
                    }
                    "transfer_per_month" => {
                        self.origins.insert("resources.transfer_per_month", at);
                        transfer_per_month = self
                            .limit("resources.transfer_per_month", item, Quantity::Size)
                            .unwrap_or(transfer_per_month);
                    }
                    "connections" => {
                        self.origins.insert("resources.connections", at);
                        connections = self.connections(item).unwrap_or(connections);
                    }
                    k => self.other_key(k, "resources", RESOURCES_KEYS, &[], at),
                }
            }
        }
        if !self.origins.contains_key("collect.relays") {
            let f = self.finding(
                "collect.relays",
                None,
                "required",
                format!(
                    "relays in [collect] is required in {RELEASE}; write the relays to collect, for example \
                     relays = [\"wss://relay.example.com\"]"
                ),
            );
            self.errors.push(f);
        }
        if !self.origins.contains_key("resources.memory") {
            let f = self.finding(
                "resources.memory",
                None,
                "required",
                "memory in [resources] is required; write memory = \"6GB\" or more".into(),
            );
            self.errors.push(f);
        }
        Some(Config {
            relays: relays?,
            networks,
            since,
            max_event_size,
            memory: memory?,
            disk_free_min,
            bandwidth,
            transfer_per_month,
            connections,
        })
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
            if let DeValue::Table(t) = item.get_ref() {
                self.alert_targets(t, &format!("{path}{name}."));
            }
        }
    }

    fn relays(&mut self, item: &Item<'_>) -> Option<Vec<RelayUrl>> {
        let at = item.span().start;
        let list = match item.get_ref() {
            DeValue::Array(a) => a,
            DeValue::String(s) if s == "discovered" => {
                self.error_at(
                    "collect.relays",
                    at,
                    "later-release",
                    format!(
                        "relays = \"discovered\" is read from v0.3; this binary ({RELEASE}) collects only listed relays: \
                         write relays = [\"wss://…\", …]"
                    ),
                );
                return None;
            }
            _ => {
                let message = format!(
                    "relays = {}: wrong type; write a list of relay URLs, relays = [\"wss://…\"]",
                    self.written(item)
                );
                self.error_at("collect.relays", at, "type", message);
                return None;
            }
        };
        if list.is_empty() {
            self.error_at(
                "collect.relays",
                at,
                "empty-relays",
                "relays = []: the list is empty, so nothing is collected; write at least one relay URL".into(),
            );
            return None;
        }
        let mut out: Vec<RelayUrl> = Vec::new();
        let mut first: HashMap<RelayUrl, usize> = HashMap::new();
        let mut failed = false;
        for (i, entry) in list.iter().enumerate() {
            let key = format!("collect.relays[{i}]");
            let at = entry.span().start;
            let written = self.written(entry);
            let DeValue::String(text) = entry.get_ref() else {
                self.error_at(
                    &key,
                    at,
                    "type",
                    format!("relays[{i}] = {written}: wrong type; write a URL in quotes"),
                );
                failed = true;
                continue;
            };
            match url::canonical(text) {
                Ok(u) if u.network() != Network::Clearnet => {
                    let message = format!(
                        "relays[{i}] = {written}: network {} is read from v0.5; this binary ({RELEASE}) contacts only \
                         clearnet relays; remove it",
                        u.network()
                    );
                    self.error_at(&key, at, "later-release", message);
                    failed = true;
                }
                Ok(u) => match first.get(&u) {
                    Some(j) => {
                        let message = format!(
                            "relays[{i}] = {written} is relays[{j}] after normalization ({u}); the second is ignored"
                        );
                        let f = self.finding(&key, Some(at), "duplicate-relay", message);
                        self.warnings.push(f);
                    }
                    None => {
                        first.insert(u.clone(), i);
                        out.push(u);
                    }
                },
                Err(UrlError::Userinfo) => {
                    let message = format!(
                        "relays[{i}] = {written}: credentials in a relay URL are refused; remove the part up to \"@\""
                    );
                    self.error_at(&key, at, "credentials", message);
                    failed = true;
                }
                Err(e) => {
                    let message = format!(
                        "relays[{i}] = {written}: the URL rules refuse it: {e} (docs/spec/census.md#url-rules)"
                    );
                    self.error_at(&key, at, "url-rules", message);
                    failed = true;
                }
            }
        }
        (!failed).then_some(out)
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

    /// `disk_free_min`: a size or a percent from `"10%"` to `"50%"`; `"auto"` is read from v0.3.
    fn disk_free_min(&mut self, item: &Item<'_>) -> Option<DiskFreeMin> {
        let key = "resources.disk_free_min";
        let at = item.span().start;
        let written = self.written(item);
        let fix = "write a size such as \"200GB\" or a percent such as \"15%\"";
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
            let message = format!(
                "disk_free_min = \"auto\" is read from v0.3; this binary is bigbrotr {} ({RELEASE}); {fix}, or \
                 remove the line for 10 GB",
                env!("CARGO_PKG_VERSION")
            );
            self.error_at(key, at, "later-release", message);
            return None;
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

    fn phase_two(&mut self, config: &Config, derived: &Derived) {
        let at = |key| self.origins.get(key).copied();
        let relays = len(&config.relays);
        let c = &derived.collect;
        let share = derived.split.collect;
        let parts = format!(
            "{} GB of message pool, {} GB of dedupe map ({} events a day × {MAP_DAYS} days × {MAP_ENTRY} B, an upper \
             bound before the seed list: {} a day per relay, at most {} in all), {} GB of working memory and the {} \
             GB pool floor",
            gb(MESSAGE_POOL),
            gb(c.map_bytes),
            thousands(c.events_per_day),
            thousands(FIRST_LINE_RATE),
            thousands(NETWORK_RATE),
            gb(WORKING_MEMORY),
            gb(POOL_FLOOR),
        );
        // The share must hold the fixed parts and the history floor; `n` must fit in the room as well. `asked` is what
        // a fix must hold: every listed relay live with the full history pool ("auto"), or `n`, never below the
        // floor, so every fix that the error names passes once applied.
        let floor_held = c.socket_room >= HISTORY_FLOOR;
        let (asked, refused) = match config.connections {
            Connections::Auto => (
                derived::sockets_needed(relays, config.bandwidth),
                !floor_held,
            ),
            Connections::Fixed(n) => (n.max(HISTORY_FLOOR), !floor_held || n > c.socket_room),
        };
        if refused {
            // What to write in the file; "List at most" comes first when a shorter list holds the sockets asked for.
            let mut writes = Vec::new();
            if let Connections::Fixed(_) = config.connections
                && floor_held
            {
                writes.push(format!("connections <= {}, \"auto\"", c.socket_room));
            }
            writes.push(format!(
                "memory >= \"{}GB\"",
                derived::memory_for(asked, relays)
            ));
            let writes = writes.join(", or ");
            // The largest list that holds the sockets asked for: the map grows with the relays, so count down.
            let fits = (1..=relays).rev().find(|&k| {
                let room = derived::room_for(share, k);
                match config.connections {
                    Connections::Auto => room >= derived::sockets_needed(k, config.bandwidth),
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
            let message = format!(
                "{what} {} GB of socket reserve ({asked} × 576 KiB), plus {parts}: {} GB; the collect share of memory \
                 {} GB is {} GB. {fixes}",
                gb(asked.saturating_mul(SOCKET)),
                gb(asked
                    .saturating_mul(SOCKET)
                    .saturating_add(derived::fixed_parts(c.map_bytes))),
                gb(config.memory),
                gb(share),
            );
            let key = match config.connections {
                Connections::Fixed(_) if floor_held => "resources.connections",
                _ => "resources.memory",
            };
            let f = self.finding(key, at(key), "collect-share", message);
            self.errors.push(f);
            return;
        }
        if c.live < relays {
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
                "{} of {relays} listed relays get no live socket: {why}; list fewer relays or raise memory",
                relays - c.live
            );
            let f = self.finding(
                "resources.connections",
                at("resources.connections"),
                "out-of-live",
                message,
            );
            self.warnings.push(f);
        }
        if let Some(cap) = derived.transfer_per_month
            && derived.live_month > cap
        {
            let message = format!(
                "expected live traffic is about {} GB a month (estimate: {} copies a day per relay, at most 9.69 \
                 copies of each of {} events a day in all, 2,500 B a copy, 30.4 days), above transfer_per_month = {} \
                 GB; live is never limited, so history gets no quota. Raise transfer_per_month or list fewer relays",
                gb(derived.live_month),
                thousands(FIRST_LINE_RATE),
                thousands(NETWORK_RATE),
                gb(cap),
            );
            let key = "resources.transfer_per_month";
            let f = self.finding(key, at(key), "transfer", message);
            self.warnings.push(f);
        }
    }

    /// Every value used, with its origin (docs/spec/config.md#config-check).
    fn values(&self, config: &Config, derived: &Derived) -> Vec<Setting> {
        let origin = |key: &str| match self.origins.get(key) {
            Some(&o) => format!("{}:{}", self.name, self.position(o).0),
            None => "default".to_owned(),
        };
        let relays: Vec<&str> = config.relays.iter().map(RelayUrl::as_str).collect();
        let networks: Vec<&str> = config.networks.iter().map(|n| n.as_str()).collect();
        let since = match derived.since {
            Window::All => "all".to_owned(),
            Window::LiveOnly => "none".to_owned(),
            Window::From(d) => d.to_string(),
        };
        let disk = match config.disk_free_min {
            DiskFreeMin::Bytes(b) => json!(b),
            DiskFreeMin::Percent(p) => json!(format!("{p}%")),
        };
        let c = &derived.collect;
        let connections = match config.connections {
            Connections::Auto => "computed: listed relays, memory, bandwidth".to_owned(),
            Connections::Fixed(_) => origin("resources.connections"),
        };
        let setting = |key: &str, value: Value, origin: String| Setting {
            key: key.to_owned(),
            value,
            origin,
        };
        vec![
            setting("collect.relays", json!(relays), origin("collect.relays")),
            setting(
                "collect.networks",
                json!(networks),
                origin("collect.networks"),
            ),
            setting("collect.since", json!(since), origin("collect.since")),
            setting(
                "collect.max_event_size",
                json!(config.max_event_size),
                origin("collect.max_event_size"),
            ),
            setting(
                "resources.memory",
                json!(config.memory),
                origin("resources.memory"),
            ),
            setting(
                "resources.disk_free_min",
                disk,
                origin("resources.disk_free_min"),
            ),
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
            setting(
                "resources.connections",
                json!({"sockets": c.sockets(), "live": c.live, "history": c.history_pool}),
                connections,
            ),
        ]
    }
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
