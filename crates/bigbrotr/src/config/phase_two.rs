//! Phase two of `bigbrotr.toml` (docs/spec/config.md): the checks across keys on `Config` and `Derived`, and the
//! values in force that `config check` prints.

use bigbrotr_core::Level;
use bigbrotr_core::policy::EPHEMERAL;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_net::walk::page_max;
use bigbrotr_store::disk::AUTO_FLOOR;
use serde_json::{Value, json};

use crate::key::npub_text;
use crate::render::form::{gb, gb_short, gb1, thousands};

use super::kinds::{Left, Rule, SearchKinds};
use super::{
    AS_THE_LARGEST, Config, Connections, Cores, Derived, DiskFreeMin, File, Finding, GB,
    HISTORY_FLOOR, MESSAGE_POOL, POOL_FLOOR, Part, Relays, SOCKET, Seeds, Setting, Split,
    WORKING_MEMORY, build, census, derived, derived::history_wanted, keys, kinds, serve, size,
    sockets_of_need,
};

/// From so much memory that goes to no service a note says so.
const UNUSED: u64 = GB / 100;

/// A warning: its key, its rule and its text.
type Warning = (&'static str, &'static str, String);

/// The one warning about the connections of collect for the relays of `derived` (`Derived::reads`): some of them get no
/// live place, or history fewer connections than `bandwidth` feeds. What it says to write is enough for both, in a file
/// that this check takes.
pub(crate) fn connections_short(config: &Config, derived: &Derived) -> Option<Warning> {
    let (c, relays, every) = (&derived.collect, derived.reads, derived.every_relay());
    let what = match config.relays {
        Relays::Discovered => "active relays",
        Relays::Listed(_) => "listed relays",
    };
    let (live, what, whole) = match derived.live_relays {
        Some(n) => (
            n,
            format!("{what} that transfer_per_month leaves live"),
            "every relay that transfer_per_month leaves live",
        ),
        None if derived.refuse > 0 => (
            every.live,
            format!("{what} that can be live"),
            "every relay that can be live",
        ),
        None => (relays, what.to_owned(), "every relay"),
    };
    let fixed = match config.connections {
        Connections::Fixed(n) => Some(n),
        Connections::Auto => None,
    };
    let mut write: Vec<String> = Vec::new();
    write.extend(fixed.map(|_| "connections = \"auto\"".to_owned()));
    let mut memory = |least: u64| {
        if least > derived.memory {
            write.push(format!("memory = \"{}GB\"", least.div_ceil(GB)));
        }
    };
    let sockets = sockets_of_need(every, config.bandwidth);
    let need = derived::need(sockets, &derived.layout);
    if let Some(need) = need {
        memory(need);
    } else if let Some((part, least)) = derived::by_hand(sockets, &derived.layout) {
        // No `memory` makes the part as large: the file sets it, or it is above the most of collect.
        memory(least);
        write.push(format!(
            "collect = \"{}\" in [resources.memory_parts]",
            size::text(part)
        ));
    }
    let write = write.join(" and ");
    let part = gb(derived.split.collect);
    let part_needs = gb1(derived::part_for(sockets));
    if c.live < live {
        let ranking = derived.split.ranking();
        let (of_ranking, no_ranking) = if ranking > 0 && need.is_some() {
            let part = format!(" ({} GB of it for the ranking)", gb(ranking));
            (part, ", or set no [rank] seeds")
        } else {
            (String::new(), "")
        };
        let whose = match need {
            Some(_) => format!(
                "the collect part of memory {} GB{of_ranking}",
                gb(derived.memory)
            ),
            None => format!("the collect part {part} GB"),
        };
        let why = match fixed {
            Some(n) => format!(
                "connections = {n} gives {} live sockets and a history pool of {}",
                thousands(c.live),
                thousands(c.history_pool)
            ),
            None => format!(
                "{whose} holds {} sockets: {} live and the history floor of {HISTORY_FLOOR}",
                thousands(c.socket_room),
                thousands(c.live)
            ),
        };
        let needs = match need {
            Some(need) => format!("the computed need is {} GB", gb1(need)),
            None => format!("the collect part needs {part_needs} GB"),
        };
        let message = format!(
            "{} of {} {what} get no live socket, only the daily req revisit: {why}; {needs}: write {write} for every \
             relay live, or list fewer relays{no_ranking}",
            thousands(live - c.live),
            thousands(live),
        );
        return Some(("resources.connections", "out-of-live", message));
    }
    let wants = relays.min(history_wanted(config.bandwidth));
    (fixed.is_none() && c.history_pool < wants).then(|| {
        let below = match need {
            Some(need) => format!(
                "memory {} GB is below the computed need of {} GB",
                gb(derived.memory),
                gb1(need)
            ),
            None => format!("the collect part {part} GB is below the {part_needs} GB that it needs"),
        };
        let message = format!(
            "{whole} gets a live socket, and history {} of the {} sockets that it would use: {below}; write {write} for \
             the full speed of history, or list fewer relays",
            thousands(c.history_pool),
            thousands(wants),
        );
        ("resources.memory", "history-pool", message)
    })
}

/// The warning about a live traffic above `transfer_per_month`, with about how many of the relays of `derived` are live.
pub(crate) fn live_above_the_cap(derived: &Derived) -> Option<Warning> {
    let live_month = derived.load.live_month();
    let cap = derived.transfer_per_month.filter(|cap| live_month > *cap)?;
    let outside = match derived.load.known {
        true => String::new(),
        false => format!("{AS_THE_LARGEST}; "),
    };
    let others = match derived.live_relays {
        Some(live) => format!(
            ": about {} of the {} relays are live, and the others are read each hour or each day",
            thousands(live),
            thousands(derived.reads),
        ),
        // The traffic is that of the list, and the registry has fewer relays.
        None if derived.reads < derived.load.relays => return None,
        // One relay alone stays live above the cap.
        None if derived.reads == 1 => String::new(),
        // The traffic of `"discovered"` is that of every relay which the project's own registry has.
        None => format!(
            ": the {} relays of the seed list stay below it, and with those that collect finds beside them some relays are \
             read each hour or each day",
            thousands(derived.reads)
        ),
    };
    let message = format!(
        "expected live traffic is about {} GB a month (estimate: {} copies a day, 2,500 B a copy, 30.4 days; \
         {outside}{}), above transfer_per_month = {} GB{others}. Raise transfer_per_month or list fewer relays",
        gb(live_month),
        thousands(derived.load.copies_per_day),
        Seeds::name(derived.seeds_date.as_deref()),
        gb(cap),
    );
    Some(("resources.transfer_per_month", "transfer", message))
}

/// The rules of the two: their numbers follow the relays (`Derived::for_relays`).
pub(crate) const OF_THE_RELAYS: [&str; 3] = ["out-of-live", "history-pool", "transfer"];

/// The values in force that follow the relays: what `config check` prints of the connections and of the page.
pub(crate) fn sized_values(config: &Config, derived: &Derived) -> [(&'static str, Value); 2] {
    let c = &derived.collect;
    let page = page_max(c.history_cap, config.page_max);
    [
        (
            "resources.connections",
            json!({"sockets": c.sockets(), "live": c.live, "history": c.history_pool}),
        ),
        (
            "resources.page_max",
            json!({"events": config.page_max, "at_this_memory": page}),
        ),
    ]
}

impl File {
    pub(super) fn phase_two(&mut self, config: &Config, derived: &Derived) {
        let collects = config.collects();
        if !collects {
            let none = "relays = [] names no relay; the record holds what you import";
            let (who, why) = match (config.names_relays(), config.runs_census()) {
                (true, _) => (
                    "collect does",
                    "every kind is skip; census measures the relays of [collect] relays",
                ),
                (false, true) => ("collect does", none),
                (false, false) => ("collect and census do", none),
            };
            self.notes.push(format!("{who} not run: {why}"));
        }
        if derived.seeds_date.is_none() && config.names_relays() && config.census.canary.is_empty()
        {
            self.notes.push(
                "this build has no seed list: the census proves its own network with your relays; [census] canary names \
                 others"
                    .into(),
            );
        }
        let sized = collects
            && self.reads(&[
                "collect.relays",
                "resources.memory",
                "resources.connections",
                "resources.bandwidth",
            ]);
        if sized {
            self.collect_share(config, derived);
        }
        if !self.errors.is_empty() {
            return;
        }
        let unused = derived.split.unused;
        if unused >= UNUSED && self.reads(&["resources.memory"]) {
            self.notes.push(format!(
                "{} GB of memory go to no service: clickhouse is set by hand, and no other service takes more. Write \
                 clickhouse = \"auto\" or a larger one in [resources.memory_parts], or a lower memory",
                gb(unused)
            ));
        }
        if collects && self.reads(&["collect.default", "collect.kinds"]) {
            self.levels(config);
        }
        if let Some((key, rule, message)) = connections_short(config, derived).filter(|_| sized) {
            self.warn(key, rule, message);
        }
        if let Some((key, rule, message)) = live_above_the_cap(derived).filter(|_| collects) {
            self.warn(key, rule, message);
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

    /// The parts of `memory` fit in it together (docs/spec/config.md#shares).
    pub(super) fn memory_parts(&mut self, config: &Config) {
        const MEMORY: &str = "resources.memory";
        let (Some(memory), true) = (config.memory, self.reads(&[MEMORY])) else {
            return;
        };
        let layout = config.layout();
        let least = layout.least();
        if memory >= least {
            return;
        }
        let split = Split::of(memory, &layout);
        let (set, auto): (Vec<Part>, Vec<Part>) = Part::ALL
            .into_iter()
            .filter(|part| split.part(*part) > 0)
            .partition(|part| config.memory_parts[part.at()].is_some());
        let name = |part: &Part| format!("{} {}", part.name(), gb(split.part(*part)));
        let tor = (split.tor > 0).then(|| format!("tor {}", gb(split.tor)));
        let auto: Vec<String> = auto.iter().map(name).chain(tor).collect();
        let auto = auto.join(", ");
        let smallest = size::text(layout.smallest());
        let (key, rule, message) = match set.first() {
            None => (
                MEMORY.to_owned(),
                "smallest-memory",
                format!(
                    "memory = \"{}\" is below the {} GB that the services need together ({}); write memory = \
                     \"{smallest}\" or more",
                    size::text(memory),
                    gb(least),
                    auto,
                ),
            ),
            Some(first) => {
                let names: Vec<&str> = set.iter().map(|p| p.name()).collect();
                (
                    format!("resources.memory_parts.{}", first.name()),
                    "memory-parts",
                    format!(
                        "the parts take {} GB, more than memory = \"{}\": {} by hand, and {} that the other services \
                         need; lower {} in [resources.memory_parts], or write memory = \"{smallest}\" or more",
                        gb(least),
                        size::text(memory),
                        set.iter().map(name).collect::<Vec<_>>().join(", "),
                        auto,
                        names.join(" or "),
                    ),
                )
            }
        };
        let f = self.finding(&key, self.at(&key), rule, message);
        self.errors.push(f);
    }

    /// `connections` fits in the collect share beside its fixed parts (docs/spec/config.md#shares). With `"auto"` the
    /// sockets follow the share, which holds the history floor at the smallest `memory` (`Part::least`).
    fn collect_share(&mut self, config: &Config, derived: &Derived) {
        let room = derived.collect.socket_room;
        let Connections::Fixed(n) = config.connections else {
            return;
        };
        if n <= room {
            return;
        }
        let mut writes = format!("connections <= {room}, \"auto\"");
        let layout = config.layout();
        if let Some(gb) = derived::memory_for(n, &layout) {
            writes.push_str(&format!(", or memory >= \"{gb}GB\""));
        } else if let Some((part, memory)) = derived::by_hand(n, &layout) {
            writes.push_str(&format!(
                ", or collect = \"{}\" in [resources.memory_parts]",
                size::text(part)
            ));
            if memory > derived.memory {
                writes.push_str(&format!(" with memory >= \"{}\"", size::text(memory)));
            }
        }
        let reserve = u128::from(n) * u128::from(SOCKET);
        let message = format!(
            "connections = {n} needs {} GB of socket reserve ({n} × {} KiB), plus {} GB of message pool, {} GB of \
             working memory and the {} GB pool floor: {} GB; the collect part of memory {} GB is {} GB. Write {writes}",
            gb(reserve),
            SOCKET / 1024,
            gb(MESSAGE_POOL),
            gb(WORKING_MEMORY),
            gb(POOL_FLOOR),
            gb(reserve + u128::from(derived::FIXED_PARTS)),
            gb(derived.memory),
            gb(derived.split.collect),
        );
        let key = "resources.connections";
        let f = self.finding(key, self.at(key), "collect-share", message);
        self.errors.push(f);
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
                .filter(|r| {
                    r.left
                        .span()
                        .is_none_or(|(a, b)| !(EPHEMERAL.contains(&a) && EPHEMERAL.contains(&b)))
                })
                .copied()
                .collect();
            for r in skipped {
                let key = format!("collect.kinds.{}", r.left.key());
                let what = match r.left {
                    Left::Encrypted => {
                        format!("the encrypted kinds {}", kinds::encrypted())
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
        // Kinds 5 and 62 carry the deletion and vanish requests of the events that the file stores.
        let mut low: Vec<u16> = [5, 62]
            .into_iter()
            .filter(|&k| kinds.level(k) != Level::Full)
            .collect();
        low.sort_by_key(|&k| kinds::rank(kinds.level(k)));
        if let Some(&lowest) = low
            .first()
            .filter(|_| kinds.policy().kept().next().is_some())
        {
            let decides = kinds.decide(lowest);
            let why = if kinds.level(lowest) == Level::Lean {
                "a request without its content proves nothing in another installation"
            } else {
                "deleted and vanished events show as live"
            };
            low.sort_unstable();
            let add: Vec<String> = low.iter().map(|k| format!("\"{k}\" = \"full\"")).collect();
            let what = match low[..] {
                [5] => "deletion requests (kind 5)",
                [62] => "vanish requests (kind 62)",
                _ => "deletion and vanish requests (kinds 5 and 62)",
            };
            let message = format!(
                "{} does not keep the {what} whole: {why}; add {}",
                decides.rule,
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
        self.bare_search_kinds(config);
        if kinds.encrypted.level != Level::Full {
            self.notes.push(
                "encrypted content is not stored; to keep it: encrypted = \"full\" in [collect.kinds]".into(),
            );
        }
    }

    /// The listed kinds of `[search]` that the record holds with no content: a search finds nothing in them.
    fn bare_search_kinds(&mut self, config: &Config) {
        const NAMED: usize = 8;
        let SearchKinds::List(list) = &config.search.kinds else {
            return;
        };
        if !config.search.enabled {
            return;
        }
        for (a, b) in list.iter().filter_map(|left| left.span()) {
            let level = |k: &u16| config.kinds.level(*k);
            let bare: Vec<u16> = (a..=b).filter(|k| level(k) != Level::Full).collect();
            let Some(first) = bare.first() else {
                continue;
            };
            let what = match bare.len() {
                1 => format!("kind {first} is"),
                n if n <= NAMED => {
                    let list: Vec<String> = bare.iter().map(u16::to_string).collect();
                    format!("kinds {} are", list.join(", "))
                }
                n => format!(
                    "{} of the kinds {a}-{b} are",
                    thousands(u64::try_from(n).unwrap_or(u64::MAX))
                ),
            };
            let message = format!(
                "kinds = {}: {what} not stored with the content ({}), so a search finds nothing there; write level \
                 \"full\" in [collect.kinds], or leave them out",
                config.search.kinds,
                config.kinds.decide(*first).rule,
            );
            self.warn("search.kinds", "search-kinds", message);
        }
    }

    /// Every value used, with its origin (docs/spec/config.md#config-check): the keys of `keys::KEYS`, the tables of the
    /// file one after the other, and the rule that no key sets, `ephemeral`.
    pub(super) fn values(&self, config: &Config, derived: &Derived) -> Vec<Setting> {
        let origin = |key: &str| match self.at(key) {
            Some(at) => format!("{}:{}", self.name, self.position(at).0),
            None => "default".to_owned(),
        };
        let setting = |key: &str, value: Value, origin: String| {
            let default = keys::default_text(key);
            // A rule of `[collect.kinds]` is no key of the table: its level is a word, the same everywhere.
            let written = match self.origins.get(key) {
                Some(o) => o.written.clone(),
                None => default
                    .clone()
                    .or_else(|| value.as_str().map(str::to_owned))
                    .unwrap_or_default(),
            };
            Setting {
                key: key.to_owned(),
                // A build does what the default says, also for a key that it does not apply.
                not_applied: build::not_applied(key)
                    .filter(|_| default.as_ref() != Some(&written))
                    .map(str::to_owned),
                written,
                value,
                origin,
                set: self.at(key).is_some(),
            }
        };
        // A value that is the same in the file, in the document and in the text.
        let plain = |key: &str, value: Value| setting(key, value, origin(key));
        let urls = |list: &[RelayUrl]| json!(list.iter().map(RelayUrl::shown).collect::<Vec<_>>());
        let (relays, inputs) = match &config.relays {
            Relays::Discovered => (json!("discovered"), "active relays"),
            Relays::Listed(list) => (urls(list), "listed relays"),
        };
        let networks: Vec<&str> = config.networks.iter().map(|n| n.as_str()).collect();
        let kinds = &config.kinds;
        let level = |rule: &Rule| json!(kinds::level_name(rule.level));
        let mut values = vec![
            plain("collect.relays", relays),
            plain("collect.networks", json!(networks)),
            plain("collect.since", json!(derived.since.to_string())),
            plain("collect.keep", json!(config.keep.written)),
            plain(
                "collect.provenance",
                json!(if config.provenance { "all" } else { "off" }),
            ),
            plain("collect.default", level(&kinds.default)),
            plain(
                "collect.content_max",
                match kinds.content_max {
                    Some(most) => json!(most),
                    None => json!("none"),
                },
            ),
            plain("collect.max_event_size", json!(config.max_event_size)),
            plain(
                "collect.auth",
                json!(if config.auth { "on" } else { "off" }),
            ),
            plain("collect.kinds.encrypted", level(&kinds.encrypted)),
        ];
        for rule in &kinds.rules {
            values.push(plain(
                &format!("collect.kinds.{}", rule.left.key()),
                level(rule),
            ));
        }
        let [(of_connections, connections_value), (of_page, page)] = sized_values(config, derived);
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
        values.extend([setting("ephemeral kinds", json!("skip"), "default".into())]);
        // A key of `[identity]` has no default, so a file without it has no value to print.
        for (key, value) in [
            ("identity.name", &config.identity.name),
            ("identity.contact", &config.identity.contact),
            ("identity.nip05", &config.identity.nip05),
            ("identity.licence", &config.identity.licence),
        ] {
            if let Some(value) = value {
                values.push(plain(key, json!(value)));
            }
        }
        let (census, publish) = (&config.census, &config.publish);
        values.push(plain("census.canary", urls(&census.canary)));
        // What the file sets: a row for each default would say only that nothing is on.
        let set = |key: &str| self.at(key).is_some();
        let path = |path: &Option<String>| json!(path.as_deref().unwrap_or(""));
        for (key, value) in [
            ("census.directories", census::shown(&census.directories)),
            ("census.write_probe", json!(census.write_probe)),
            ("census.geo_database", path(&census.geo_database)),
            ("census.asn_database", path(&census.asn_database)),
        ] {
            if set(key) {
                values.push(plain(key, value));
            }
        }
        values.push(plain("census.publish.enabled", json!(publish.enabled)));
        for (key, value, shown) in [
            ("census.publish.relays", urls(&publish.relays), false),
            ("census.publish.key_file", path(&publish.key_file), false),
            ("census.publish.extended", json!(publish.extended), false),
            // With publication on, the vantage is a fact that goes out.
            (
                "census.publish.vantage",
                json!(publish.vantage.text()),
                publish.enabled,
            ),
        ] {
            if set(key) || shown {
                values.push(plain(key, value));
            }
        }
        let rank = &config.rank;
        let seeds: Vec<String> = rank.seeds.iter().map(|k| npub_text(*k)).collect();
        values.push(plain("rank.seeds", json!(seeds)));
        values.push(plain("rank.publish.enabled", json!(rank.publish.enabled)));
        if set("rank.publish.relays") {
            values.push(plain("rank.publish.relays", urls(&rank.publish.relays)));
        }
        values.extend([
            plain("search.enabled", json!(config.search.enabled)),
            plain("search.kinds", config.search.kinds.json()),
            plain("resources.memory", json!(derived.memory)),
            plain(
                "resources.cores",
                match config.cores {
                    Cores::Auto => json!("auto"),
                    Cores::Fixed(n) => json!(n),
                },
            ),
            setting(of_connections, connections_value, connections),
            setting("resources.disk_free_min", disk.0, disk.1),
            plain("resources.bandwidth", json!(config.bandwidth.unwrap_or(0))),
            plain(
                "resources.transfer_per_month",
                json!(config.transfer_per_month.unwrap_or(0)),
            ),
            plain(
                "resources.new_connections_per_second",
                json!({
                    "per_second": config.new_connections_per_second,
                    "collect_gap_ms": derived.collect_gap.as_millis(),
                    "census_gap_ms": derived.census_gap.as_millis(),
                }),
            ),
            plain(
                "resources.requests_per_minute",
                json!(config.requests_per_minute),
            ),
            plain(of_page, page),
            plain(
                "resources.own_hosts",
                json!(config.own_hosts.names().collect::<Vec<_>>()),
            ),
            plain("resources.quiet_hour", json!(config.quiet_hour.to_string())),
            plain(
                "resources.arrivals",
                json!(format!("{} days", config.arrivals)),
            ),
            plain(
                "resources.backups",
                json!(format!("{} days", config.backups)),
            ),
            plain("alerts.notify", json!(config.notify.word())),
        ]);
        for part in Part::ALL {
            if let Some(bytes) = config.memory_parts[part.at()] {
                let key = format!("resources.memory_parts.{}", part.name());
                values.push(plain(&key, json!(bytes)));
            }
        }
        // The defaults of `[serve]` open nothing without a token, so a file that leaves them has no row of it.
        for (key, value) in serve::shown(&config.serve) {
            if set(key) {
                values.push(plain(key, value));
            }
        }
        values
    }
}
