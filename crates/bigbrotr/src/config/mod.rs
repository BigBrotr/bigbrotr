//! `bigbrotr.toml` (docs/spec/config.md): the v0.1 keys read into `Config` (phase one: syntax, keys, types, units),
//! then `Derived`, the limits that `memory` and the relays give (phase two: checks across keys). `config check` and
//! every role run this one code, so a role never starts with a file that `config check` refuses.

mod size;

use std::collections::HashMap;
use std::path::Path;

use bigbrotr_core::url::{self, Network, RelayUrl, UrlError};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Value, json};
use toml::Spanned;
use toml::de::{DeTable, DeValue};

use crate::render::thousands;
pub(crate) use size::gb;
use size::{GB, GIB, KIB, MIB, SizeError};

/// The release whose keys this binary reads.
const RELEASE: &str = "v0.1";

// The constants of docs/spec/config.md#shares and #constants (start values).
const CENSUS: u64 = GIB;
const MAINTAIN: u64 = GIB;
/// Shares of what the helper roles leave, in percent: ClickHouse, collect, serve, PostgreSQL.
const SHARES: [u64; 4] = [62, 28, 7, 3];
/// R: 2 × SO_RCVBUF 128 KiB + 128 KiB read + 128 KiB message + 64 KiB.
pub(crate) const SOCKET: u64 = 576 * KIB;
pub(crate) const MESSAGE_POOL: u64 = 64 * MIB;
pub(crate) const WORKING_MEMORY: u64 = GB / 2;
pub(crate) const POOL_FLOOR: u64 = GB / 5;
/// The dedupe map: 64 B per event id over a window of 2 days.
const MAP_ENTRY: u64 = 64;
const MAP_DAYS: u64 = 2;
/// The events a day of the map before the seed list ships (v0.3) has a header to read: each listed URL at the rate
/// of the first line (17.8% of the network rate), all of them at most the network rate of 3 M a day, the values of
/// the worked cases (docs/spec/config.md#shares, "Before the seed list").
const FIRST_LINE_RATE: u64 = 534_000;
const NETWORK_RATE: u64 = 3_000_000;
const SMALLEST_MEMORY: u64 = 6 * GB;
const MIN_EVENT_SIZE: u64 = KIB;
const MAX_EVENT_SIZE: u64 = 512 * KIB;
/// The WebSocket message limit is `max_event_size` plus this (docs/spec/config.md#event-size).
const MESSAGE_MARGIN: u64 = KIB;

/// The v0.1 keys, each as the file holds it or as its default.
#[derive(Debug)]
pub(crate) struct Config {
    /// Canonical, first occurrence kept (docs/spec/config.md#which-relays).
    pub(crate) relays: Vec<RelayUrl>,
    pub(crate) networks: Vec<Network>,
    pub(crate) max_event_size: u64,
    pub(crate) memory: u64,
    pub(crate) connections: Connections,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Connections {
    /// One live socket per listed relay, as many as the collect share holds.
    Auto,
    Fixed(u64),
}

/// The limits of docs/spec/config.md#shares, in bytes.
#[derive(Debug)]
pub(crate) struct Derived {
    pub(crate) fixed: u64,
    pub(crate) clickhouse: u64,
    pub(crate) collect: u64,
    pub(crate) serve: u64,
    pub(crate) postgres: u64,
    pub(crate) message_limit: u64,
    /// The events a day that the dedupe map is sized for (an upper bound, see `FIRST_LINE_RATE`).
    pub(crate) events_per_day: u64,
    pub(crate) dedupe_map: u64,
    /// The sockets that the collect share holds after the message pool, the dedupe map, working memory and the pool
    /// floor.
    pub(crate) socket_room: u64,
    pub(crate) sockets: u64,
}

impl Derived {
    fn of(config: &Config) -> Derived {
        let fixed = CENSUS + MAINTAIN;
        let rest = config.memory.saturating_sub(fixed);
        let [clickhouse, collect, serve, postgres] = SHARES.map(|p| share(rest, p));
        let relays = len(&config.relays);
        let events_per_day = events_per_day(relays);
        let dedupe_map = dedupe_map(events_per_day);
        let socket_room = socket_room(collect, relays);
        let wanted = match config.connections {
            Connections::Auto => relays,
            Connections::Fixed(n) => n.min(relays),
        };
        Derived {
            fixed,
            clickhouse,
            collect,
            serve,
            postgres,
            message_limit: config.max_event_size + MESSAGE_MARGIN,
            events_per_day,
            dedupe_map,
            socket_room,
            sockets: wanted.min(socket_room),
        }
    }
}

fn events_per_day(relays: u64) -> u64 {
    relays.saturating_mul(FIRST_LINE_RATE).min(NETWORK_RATE)
}

fn dedupe_map(events_per_day: u64) -> u64 {
    MAP_DAYS * events_per_day * MAP_ENTRY
}

/// What the collect share holds besides the sockets.
fn fixed_parts(relays: u64) -> u64 {
    MESSAGE_POOL + dedupe_map(events_per_day(relays)) + WORKING_MEMORY + POOL_FLOOR
}

/// docs/spec/config.md#shares: (collect share − message pool − dedupe map − working memory − pool floor) ÷ R.
fn socket_room(collect: u64, relays: u64) -> u64 {
    collect.saturating_sub(fixed_parts(relays)) / SOCKET
}

/// The memory whose collect share holds `sockets` and the fixed parts of `relays`, rounded up to a whole GB: the
/// share is 28% of what the helper roles leave.
fn memory_for(sockets: u64, relays: u64, fixed: u64) -> u64 {
    let needs = sockets
        .saturating_mul(SOCKET)
        .saturating_add(fixed_parts(relays));
    needs
        .saturating_mul(100)
        .div_ceil(SHARES[1])
        .saturating_add(fixed)
        .div_ceil(GB)
}

fn share(rest: u64, percent: u64) -> u64 {
    // At most u64::MAX × 62 / 100: u128 holds the product.
    u64::try_from(u128::from(rest) * u128::from(percent) / 100).unwrap_or(u64::MAX)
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
    /// `url-rules`, `credentials`, `empty-relays`, `required`, `alert-target`, `collect-share`, `duplicate-relay`,
    /// `out-of-live`, `toml`, `file`.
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

/// Reads and checks the file at `path`: phase two runs only when phase one found no error, and all errors of a
/// phase come out together (docs/spec/config.md#errors).
pub(crate) fn check(path: &Path) -> Checked {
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
        let derived = Derived::of(&c);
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
}

/// Keys of later releases: an error that names the release, not an unknown key (docs/spec/config.md#errors).
const LATER_TABLES: &[(&str, &str)] = &[
    ("identity", "v0.5"),
    ("census", "v0.3"),
    ("rank", "v0.10"),
    ("serve", "v0.6"),
    ("search", "v0.9"),
];
const COLLECT_KEYS: &[&str] = &["relays", "networks", "max_event_size"];
const COLLECT_LATER: &[(&str, &str)] = &[
    ("since", "v0.2"),
    ("keep", "v0.4"),
    ("provenance", "v0.3"),
    ("default", "v0.3"),
    ("auth", "v0.5"),
    ("kinds", "v0.3"),
];
const RESOURCES_KEYS: &[&str] = &["memory", "connections"];
const RESOURCES_LATER: &[(&str, &str)] = &[
    ("disk_free_min", "v0.2"),
    ("bandwidth", "v0.2"),
    ("transfer_per_month", "v0.2"),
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
                    "max_event_size" => {
                        self.origins.insert("collect.max_event_size", at);
                        max_event_size = self.event_size(item).unwrap_or(max_event_size);
                    }
                    k => self.other_key(k, "collect", COLLECT_KEYS, COLLECT_LATER, at),
                }
            }
        }
        let mut memory = None;
        let mut connections = Connections::Auto;
        if let Some(table) = resources {
            for (key, item) in table.iter() {
                let at = key.span().start;
                match key.get_ref().as_ref() {
                    "memory" => {
                        self.origins.insert("resources.memory", at);
                        memory = self.memory(item);
                    }
                    "connections" => {
                        self.origins.insert("resources.connections", at);
                        connections = self.connections(item).unwrap_or(connections);
                    }
                    k => self.other_key(k, "resources", RESOURCES_KEYS, RESOURCES_LATER, at),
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
            max_event_size,
            memory: memory?,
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

    fn phase_two(&mut self, config: &Config, derived: &Derived) {
        let at = |key| self.origins.get(key).copied();
        let relays = len(&config.relays);
        let parts = format!(
            "{} GB of message pool, {} GB of dedupe map ({} events a day × {MAP_DAYS} days × {MAP_ENTRY} B, an upper \
             bound before the seed list: {} a day per relay, at most {} in all), {} GB of working memory and the {} \
             GB pool floor",
            gb(MESSAGE_POOL),
            gb(derived.dedupe_map),
            thousands(derived.events_per_day),
            thousands(FIRST_LINE_RATE),
            thousands(NETWORK_RATE),
            gb(WORKING_MEMORY),
            gb(POOL_FLOOR),
        );
        // One rule for both values of `connections`: the sockets asked for are the listed relays ("auto", which
        // fails only when no socket is left) or `n`; every fix that the error names passes once applied.
        let (asked, refused) = match config.connections {
            Connections::Auto => (relays, derived.socket_room == 0),
            Connections::Fixed(n) => (n, n > derived.socket_room),
        };
        if refused {
            // What to write in the file; "List at most" comes first when a shorter list holds the sockets asked for.
            let mut writes = Vec::new();
            if let Connections::Fixed(_) = config.connections
                && derived.socket_room > 0
            {
                writes.push(format!("connections <= {}, \"auto\"", derived.socket_room));
            }
            writes.push(format!(
                "memory >= \"{}GB\"",
                memory_for(asked, relays, derived.fixed)
            ));
            let writes = writes.join(", or ");
            // The largest list that holds the sockets asked for: the map grows with the relays, so count down.
            let fits = (1..=relays).rev().find(|&k| {
                let room = socket_room(derived.collect, k);
                match config.connections {
                    Connections::Auto => room >= k,
                    Connections::Fixed(n) => room >= n,
                }
            });
            let fixes = match fits {
                Some(k) => format!("List at most {k} relays, or write {writes}"),
                None => format!("Write {writes}"),
            };
            let what = match config.connections {
                Connections::Auto => format!("{relays} listed relays need"),
                Connections::Fixed(n) => format!("connections = {n} needs"),
            };
            let message = format!(
                "{what} {} GB of socket reserve ({asked} × 576 KiB), plus {parts}: {} GB; the collect share of memory \
                 {} GB is {} GB. {fixes}",
                gb(asked.saturating_mul(SOCKET)),
                gb(asked
                    .saturating_mul(SOCKET)
                    .saturating_add(fixed_parts(relays))),
                gb(config.memory),
                gb(derived.collect),
            );
            let key = match config.connections {
                Connections::Fixed(_) if derived.socket_room > 0 => "resources.connections",
                _ => "resources.memory",
            };
            let f = self.finding(key, at(key), "collect-share", message);
            self.errors.push(f);
            return;
        }
        if derived.sockets < relays {
            let why = match config.connections {
                Connections::Fixed(n) if n < derived.socket_room => format!("connections = {n}"),
                _ => format!(
                    "the collect share of memory {} GB holds {} sockets",
                    gb(config.memory),
                    derived.socket_room
                ),
            };
            let message = format!(
                "{} of {relays} listed relays get no socket: {why}; list fewer relays or raise memory",
                relays - derived.sockets
            );
            let f = self.finding(
                "resources.connections",
                at("resources.connections"),
                "out-of-live",
                message,
            );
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
        let connections = match config.connections {
            Connections::Auto => "computed: listed relays, memory".to_owned(),
            Connections::Fixed(_) => origin("resources.connections"),
        };
        vec![
            Setting {
                key: "collect.relays".into(),
                value: json!(relays),
                origin: origin("collect.relays"),
            },
            Setting {
                key: "collect.networks".into(),
                value: json!(networks),
                origin: origin("collect.networks"),
            },
            Setting {
                key: "collect.max_event_size".into(),
                value: json!(config.max_event_size),
                origin: origin("collect.max_event_size"),
            },
            Setting {
                key: "resources.memory".into(),
                value: json!(config.memory),
                origin: origin("resources.memory"),
            },
            Setting {
                key: "resources.connections".into(),
                value: json!(derived.sockets),
                origin: connections,
            },
        ]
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
