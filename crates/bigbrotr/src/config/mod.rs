//! `bigbrotr.toml` (docs/spec/config.md): the v0.3 keys read into `Config` (phase one: syntax, keys, types, units),
//! then `Derived`, the limits that `memory`, the relays, `bandwidth` and `disk_free_min` give and the filters that the
//! levels give (phase two: checks across keys). `config check` and the commands read every key; a role and `migrate`
//! run the same code on the keys of their rows of the one table (`keys`, `role`).

pub(crate) mod build;
mod census;
mod changes;
mod derived;
pub(crate) mod edit;
pub(crate) mod estimate;
pub(crate) mod exposed;
pub(crate) mod filters;
mod here;
mod identity;
mod keys;
pub(crate) mod kinds;
pub(crate) mod live_cap;
mod loaded;
mod phase_two;
pub(crate) mod rank;
mod reference;
mod role;
pub(crate) mod seeds;
pub(crate) mod serve;
pub(crate) mod size;

use std::collections::HashMap;
use std::fmt;
use std::net::IpAddr;
use std::ops::{Deref, RangeInclusive};
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use bigbrotr_core::doc::SetupGap;
use bigbrotr_core::keep::{self, Events, Stored};
use bigbrotr_core::pace::OwnHosts;
use bigbrotr_core::path::{census_gap, collect_gap};
use bigbrotr_core::policy::{EPHEMERAL, Selector};
use bigbrotr_core::time::quantity;
use bigbrotr_core::url::{self, Network, RelayUrl, UrlError};
use bigbrotr_core::{Kind, Level, PubKey};
use bigbrotr_jobs::io::in_cli_service;
use bigbrotr_net::dial::Guard;
use bigbrotr_net::socks::Proxy;
use bigbrotr_query::status::Limits;
use bigbrotr_serve::settings::{Settings, Surface};
use bigbrotr_store::lookup;
use bigbrotr_store::ops::backup::manifest::KEEP_DAYS;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use toml::Spanned;
use toml::de::{DeTable, DeValue};

use crate::alerts;
use crate::cli::{COPY_FILE, out_of_sight};
use crate::date::Date;
use crate::key::{KeyFile, Needs};
use crate::render::form::thousands;
pub(crate) use bigbrotr_core::service::Service;
pub(crate) use census::Vantage;
pub(crate) use census::{Census, Directory, Publish};
pub(crate) use changes::{Changes, RemovedKey, changes};
use derived::Load;
pub(crate) use derived::{
    AS_THE_LARGEST, Collect, CollectShare, Connections, Cores, Cpus, Demand, DiskFreeMin,
    HISTORY_FLOOR, Layout, MESSAGE_POOL, POOL_FLOOR, Part, Parts, QuietHour, SOCKET, Split,
    WORKING_MEMORY, best_list, sockets_of_need, whole_gb,
};
#[cfg(test)]
pub(crate) use derived::{COLD_PER_RELAY, part_for};
use estimate::Estimate;
pub(crate) use estimate::{Cause, HistoryDownload, IndexRow, Text, index_bytes};
use filters::Filters;
pub(crate) use here::{FILE_OF_ROLE, answers_without, left_out, of_status};
pub(crate) use identity::{IDENTITY_NPUB, Identity, alone, needs, source};
pub(crate) use keys::INSTALLED;
use kinds::{Kinds, Left, Rule, Search, SearchKinds};
use live_cap::LiveTraffic;
pub(crate) use loaded::{loaded, shown, why};
pub(crate) use phase_two::{OF_THE_RELAYS, connections_short, live_above_the_cap, sized_value};
pub(crate) use rank::Rank;
pub(crate) use reference::{ConfigKey, ConfigKeysDoc};
#[cfg(test)]
pub(crate) use role::for_role;
pub(crate) use role::{
    BACKUP_URL, Given, INSTANCE, Start, refused, role_file, role_hash, shown_file, start,
};
use seeds::Seeds;
pub(crate) use size::GB;
use size::{KIB, SizeError};

const MIN_EVENT_SIZE: u64 = KIB;
const MAX_EVENT_SIZE: u64 = 512 * KIB;
/// The days that the walk by arrival goes back by default: as long as the backups stay (start value).
pub(crate) const ARRIVALS: u32 = 35;
/// The WebSocket message limit is `max_event_size` plus this (docs/spec/config.md#event-size).
const MESSAGE_MARGIN: u64 = KIB;
const DISK_PERCENT: std::ops::RangeInclusive<u8> = 10..=50;
/// `bandwidth = "5MB/s"`.
const BANDWIDTH: u64 = 5_000_000;

// docs/spec/config.md#which-relays.
/// `relays`: every relay that the registry holds, or a list.
#[derive(Clone, Debug)]
pub(crate) enum Relays {
    /// At v0.3 and v0.4 the relays of the seed list plus the relays the user adds.
    Discovered,
    /// Canonical, first occurrence kept.
    Listed(Vec<RelayUrl>),
}

/// The keys of the file, each with its value or its default. Every field is the value of a row of `keys::KEYS`.
#[derive(Clone, Debug)]
pub(crate) struct Config {
    pub(crate) relays: Relays,
    pub(crate) networks: Vec<Network>,
    pub(crate) since: Since,
    pub(crate) keep: Kept,
    /// `default` and `[collect.kinds]`.
    pub(crate) kinds: Kinds,
    pub(crate) max_event_size: u64,
    /// `auth = "on"`: a relay that refuses a read gets the identity key (docs/spec/config.md#auth).
    pub(crate) auth: bool,
    pub(crate) identity: Identity,
    pub(crate) census: Census,
    pub(crate) publish: Publish,
    pub(crate) rank: Rank,
    /// `[serve]`.
    pub(crate) serve: Settings,
    /// The one key with no default: `None` only for a service whose rows do not name it (`Derived` needs it).
    pub(crate) memory: Option<u64>,
    pub(crate) memory_parts: Parts,
    pub(crate) cores: Cores,
    pub(crate) disk_free_min: DiskFreeMin,
    /// Bytes a second; `None`: no limit (`"0"`).
    pub(crate) bandwidth: Option<u64>,
    /// Bytes a calendar month; `None`: no limit (`"0"`).
    pub(crate) transfer_per_month: Option<u64>,
    pub(crate) connections: Connections,
    /// New connections a second over every address: the global pace of `Table::pace`.
    pub(crate) new_connections_per_second: u32,
    /// The questions of history that wait for an answer at one server.
    pub(crate) questions_at_once: usize,
    /// The part of the time and of the connections of history that goes into reading again what was read, in percent; 0: none.
    pub(crate) read_again_percent: u64,
    /// The hosts of the user, where no limit of a host or of its address holds.
    pub(crate) own_hosts: OwnHosts,
    pub(crate) search: Search,
    /// When the daily jobs of maintain start.
    pub(crate) quiet_hour: QuietHour,
    /// The days that the walk by arrival goes back (docs/spec/data.md#arrival-window).
    pub(crate) arrivals: u32,
    /// `backups`: the days that a backup is kept at the target.
    pub(crate) backups: u32,
    pub(crate) notify: Notify,
}

/// Which alerts are messages to `notify_url` (docs/spec/config.md#alerts).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Notify {
    /// Those on which a person must act (`alerts::Rule::sends`).
    #[default]
    Action,
    /// Every alert and every warning.
    All,
}

impl Notify {
    pub(crate) fn word(self) -> &'static str {
        match self {
            Notify::Action => "action",
            Notify::All => "all",
        }
    }
}

impl Default for Config {
    fn default() -> Config {
        Config {
            relays: Relays::Discovered,
            networks: vec![Network::Clearnet],
            since: Since::All,
            keep: Kept::default(),
            kinds: Kinds::default(),
            max_event_size: MAX_EVENT_SIZE,
            auth: false,
            identity: Identity::default(),
            census: Census::default(),
            publish: Publish::default(),
            rank: Rank::default(),
            serve: Settings::default(),
            memory: None,
            memory_parts: Parts::default(),
            cores: Cores::Auto,
            disk_free_min: DiskFreeMin::Auto,
            bandwidth: Some(BANDWIDTH),
            transfer_per_month: None,
            connections: Connections::Auto,
            new_connections_per_second: bigbrotr_net::addr::NEW_CONNECTIONS_PER_SECOND,
            questions_at_once: bigbrotr_net::addr::QUESTIONS_AT_ONCE,
            read_again_percent: READ_AGAIN,
            own_hosts: OwnHosts::default(),
            search: Search::default(),
            quiet_hour: QuietHour::default(),
            arrivals: ARRIVALS,
            backups: KEEP_DAYS,
            notify: Notify::default(),
        }
    }
}

/// The defaults, made once: the policy in them resolves the level of all 65,536 kinds, and a file is written and checked
/// with one look at them for each key.
pub(crate) fn defaults() -> &'static Config {
    static DEFAULTS: LazyLock<Config> = LazyLock::new(Config::default);
    &DEFAULTS
}

impl Config {
    /// The dial guard of the installation (`Identity::guard`), which reaches Tor relays through `tor`.
    pub(crate) fn guard(&self, engines: Vec<IpAddr>, tor: Option<Proxy>) -> Guard {
        let own = self.serve.url.clone();
        let guard = self.identity.guard(engines).with_own(own);
        match tor {
            Some(proxy) => guard.with_tor(proxy),
            None => guard,
        }
    }

    /// The rule that the file asks for on the day `today`. A `since` of days is a date, which moves at each start.
    pub(crate) fn rule(&self, today: Date) -> keep::Keep {
        let kinds = self.kinds.policy().runs().map(|(run, level)| {
            let stored = match level {
                Level::Skip => Stored::Nothing,
                Level::Meta | Level::Lean => Stored::WithoutText,
                Level::Full => Stored::Whole,
            };
            (
                Selector::Range(Kind(*run.start()), Kind(*run.end())),
                stored,
            )
        });
        let of_since = || {
            let since = match (self.since, self.since.resolve(today)) {
                (Since::Back(n, Unit::Months), _) => keep::Since::Months(n),
                (Since::Back(n, Unit::Years), _) => keep::Since::Months(n.saturating_mul(12)),
                (_, Window::All) => keep::Since::All,
                (_, Window::LiveOnly) => return Events::New,
                (_, Window::From(day)) => keep::Since::Day(day),
            };
            Events::Since(since)
        };
        keep::Keep {
            events: self.keep.limit.unwrap_or_else(of_since),
            text: keep::Since::All,
            text_max: self.kinds.content_max,
            kinds: kinds.collect(),
            others: Stored::Whole,
        }
    }

    /// What history asks for the numbers of `config check`: from `since`, and no month that `keep` does not keep.
    pub(crate) fn asks(&self, today: Date) -> Window {
        let window = self.since.resolve(today);
        let Some(since) = window.first_s() else {
            return window;
        };
        let oldest = match self.keep.limit {
            Some(Events::Since(months)) => months.oldest(today),
            _ => 0,
        };
        match since.max(oldest) {
            0 => Window::All,
            s => i64::try_from(s / 86_400).map_or(window, |day| Window::From(Date::from_days(day))),
        }
    }

    /// The Tor proxy runs: `"tor"` is in `networks`.
    pub(crate) fn tor(&self) -> bool {
        self.networks.contains(&Network::Tor)
    }

    /// What the split of `memory` follows.
    pub(crate) fn layout(&self) -> Layout {
        Layout {
            tor: self.tor(),
            rank: !self.rank.seeds.is_empty(),
            relay: self.serve.surfaces.contains(&Surface::Relay),
            places: self.census.geo_database.is_some() || self.census.asn_database.is_some(),
            collects: self.collects(),
            most: derived::most(match &self.relays {
                Relays::Discovered => derived::DISCOVERED,
                Relays::Listed(list) => u64::try_from(list.len()).unwrap_or(u64::MAX),
            }),
            parts: self.memory_parts,
        }
    }

    /// `relays` names a relay and some kind is stored. With every kind `skip` the census measures the relays alone
    /// (docs/spec/config.md#questions); with `relays = []` no role asks a relay, and the installation holds what it
    /// imports (docs/spec/config.md#which-relays).
    pub(crate) fn collects(&self) -> bool {
        self.names_relays() && self.kinds.policy().kept().next().is_some()
    }

    /// The census has a relay to check, or the events of the ranking to send to one. Those of `[census.publish]` say
    /// what it measured, so with `relays = []` there is none, and assertions that this installation serves alone need
    /// no census (docs/spec/census.md#scope).
    pub(crate) fn runs_census(&self) -> bool {
        let ranks = &self.rank.publish;
        self.names_relays() || ranks.enabled && !ranks.relays.is_empty()
    }

    pub(crate) fn names_relays(&self) -> bool {
        !matches!(&self.relays, Relays::Listed(list) if list.is_empty())
    }

    /// The relays that the census measures, and collect reads.
    pub(crate) fn measured(&self) -> lookup::Relays {
        match &self.relays {
            Relays::Discovered => lookup::Relays::Discovered,
            Relays::Listed(list) => lookup::Relays::List(list.clone()),
        }
    }
}

/// The shortest time in `keep`, in months.
const NEWEST: u32 = 3;

/// `keep` of `[collect]`: as the file has it, and what it means; `None`: `"off"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Kept {
    pub(crate) written: String,
    pub(crate) limit: Option<Events>,
}

impl Default for Kept {
    fn default() -> Kept {
        Kept {
            written: "off".to_owned(),
            limit: None,
        }
    }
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

impl Unit {
    /// As a flag takes it: `180d`, `12mo`, `2y`.
    pub(crate) fn short(self) -> &'static str {
        match self {
            Unit::Days => "d",
            Unit::Months => "mo",
            Unit::Years => "y",
        }
    }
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

impl Window {
    /// The oldest `created_at` that history asks for; `None`: it asks nothing.
    pub(crate) fn first_s(self) -> Option<u64> {
        match self {
            Window::All => Some(0),
            Window::LiveOnly => None,
            Window::From(d) => Some(u64::try_from(d.days()).unwrap_or(0) * 86_400),
        }
    }
}

impl fmt::Display for Window {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Window::All => f.write_str("all"),
            Window::LiveOnly => f.write_str("none"),
            Window::From(day) => write!(f, "{day}"),
        }
    }
}

/// As the file writes it: `all`, `none`, a day, or a duration in its long form, singular for 1.
impl fmt::Display for Since {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Since::All => f.write_str("all"),
            Since::None => f.write_str("none"),
            Since::Day(day) => write!(f, "{day}"),
            Since::Back(n, unit) => {
                let unit = match unit {
                    Unit::Days => "day",
                    Unit::Months => "month",
                    Unit::Years => "year",
                };
                write!(f, "{n} {unit}{}", if *n == 1 { "" } else { "s" })
            }
        }
    }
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

/// What the keys give by themselves, in bytes: a build with no seed list has it too.
#[derive(Debug)]
pub(crate) struct FromKeys {
    pub(crate) memory: u64,
    pub(crate) layout: Layout,
    pub(crate) split: Split,
    pub(crate) share: CollectShare,
    pub(crate) message_limit: u64,
    /// `Config::collects`.
    pub(crate) collects: bool,
    /// `Config::runs_census`.
    pub(crate) runs_census: bool,
    /// `[collect] relays`: the relays that collect reads and the census measures.
    pub(crate) relays: lookup::Relays,
    /// `[collect] networks`: the networks that they dial.
    pub(crate) networks: Vec<Network>,
    pub(crate) bandwidth: Option<u64>,
    pub(crate) transfer_per_month: Option<u64>,
    pub(crate) new_connections_per_second: u32,
    /// The gaps between two opens of collect and of the census (`core::path`): the
    /// one place of their parts of `new_connections_per_second`.
    pub(crate) collect_gap: Duration,
    pub(crate) census_gap: Duration,
    pub(crate) since: Window,
    /// `Config::asks`.
    pub(crate) asks: Window,
    pub(crate) filters: Filters,
}

/// What the keys give with the rates of the seed list, in bytes and sockets.
#[derive(Debug)]
pub(crate) struct Derived {
    pub(crate) keys: FromKeys,
    /// What the relays bring, from the seed list.
    pub(crate) load: Load,
    /// The relays that `collect` and `need` are for: those of the list, or those that the registry has (`for_relays`);
    /// 0 where collect does not run.
    pub(crate) reads: u64,
    /// Those of them that refuse what live asks (docs/spec/collect.md#no-live); 0 where no registry says it.
    pub(crate) refuse: u64,
    /// About how many of them `transfer_per_month` leaves live; `None`: every one.
    pub(crate) live_relays: Option<u64>,
    traffic: LiveTraffic,
    pub(crate) collect: Collect,
    // docs/spec/config.md#shares.
    /// The computed need (`every_relay`), or the fixed part where collect does not run.
    pub(crate) need: u64,
    /// The text that the index of the search reads; `None` with search off, and where collect does not run.
    pub(crate) text: Option<Result<Text, String>>,
    /// What the record takes on the disk; `Err` names the line of the seed list that does not give it.
    pub(crate) estimate: Result<Estimate, String>,
    /// `None`: no history, or a listed relay is not on the seed list.
    pub(crate) history_download: Option<HistoryDownload>,
    /// The `# date:` of the seed list the estimates read.
    pub(crate) seeds_date: Option<String>,
}

impl Deref for Derived {
    type Target = FromKeys;

    fn deref(&self) -> &FromKeys {
        &self.keys
    }
}

impl FromKeys {
    fn of(config: &Config, memory: u64, today: Date) -> FromKeys {
        let layout = config.layout();
        let split = Split::of(memory, &layout);
        FromKeys {
            memory,
            layout,
            split,
            share: CollectShare {
                bytes: split.collect,
                bandwidth: config.bandwidth,
                connections: config.connections,
            },
            message_limit: config.max_event_size + MESSAGE_MARGIN,
            collects: config.collects(),
            runs_census: config.runs_census(),
            relays: config.measured(),
            networks: config.networks.clone(),
            bandwidth: config.bandwidth,
            transfer_per_month: config.transfer_per_month,
            new_connections_per_second: config.new_connections_per_second,
            collect_gap: collect_gap(config.new_connections_per_second),
            census_gap: census_gap(config.new_connections_per_second),
            since: config.since.resolve(today),
            asks: config.asks(today),
            filters: Filters::of(&config.kinds),
        }
    }

    /// The computed need for `relays`: every one that can be live, live, and the full history pool.
    fn need(&self, relays: Demand) -> u64 {
        let sockets = derived::sockets_of_need(relays, self.bandwidth);
        derived::need(sockets, &self.layout).unwrap_or_else(|| self.layout.least())
    }

    /// What `status` takes from the file.
    pub(crate) fn limits(&self) -> Limits {
        Limits {
            bandwidth: self.bandwidth.filter(|b| *b > 0),
            transfer_per_month: self.transfer_per_month.filter(|b| *b > 0),
            new_connections_per_second: self.new_connections_per_second,
            collect_memory: self.split.collect,
            clickhouse_memory: self.split.clickhouse,
            postgres_memory: self.split.postgres,
            collects: self.collects,
            runs_census: self.runs_census,
            asks_history: self
                .filters
                .history
                .as_ref()
                .is_none_or(|kinds| !kinds.is_empty()),
            relays: self.relays.clone(),
            networks: self.networks.clone(),
            disk: crate::machine::data_volume,
            rules: alerts::said(),
        }
    }
}

impl Derived {
    /// The new events that the relays bring in a second: live, and from history at `bandwidth`. Collect checks one
    /// signature for each (docs/spec/deploy.md#host-probe).
    pub(crate) fn new_events_per_s(&self) -> u64 {
        let live = self.load.events_per_day.div_ceil(86_400);
        let history = match self.since {
            Window::LiveOnly => 0,
            _ if !self.collects => 0,
            _ => self.bandwidth.unwrap_or(0) / estimate::COPY,
        };
        live + history
    }

    pub(crate) fn of(config: &Config, memory: u64, today: Date, seeds: &Seeds) -> Derived {
        let keys = FromKeys::of(config, memory, today);
        let collects = keys.collects;
        let on_networks = seeds.on(&config.networks);
        let load = match &config.relays {
            Relays::Discovered => Load::discovered(&on_networks),
            Relays::Listed(list) => Load::listed(&on_networks, list.iter().map(RelayUrl::as_str)),
        };
        let load = if collects { load } else { load.unread() };
        let traffic = LiveTraffic::of(config.transfer_per_month, Some(&on_networks));
        let live_relays = match &config.relays {
            _ if !collects => load.relays,
            Relays::Discovered => traffic.live((1..=on_networks.lines.len()).map(Some)),
            Relays::Listed(list) => {
                traffic.live(list.iter().map(|url| on_networks.line_of(url.as_str())))
            }
        };
        let reads = if collects { load.relays } else { 0 };
        let text = (config.search.enabled && collects)
            .then(|| estimate::text(config, &load, today, seeds));
        let of_text = text.as_ref().and_then(|text| text.as_ref().ok());
        Derived {
            collect: keys.share.split(Demand {
                live: live_relays.min(reads),
                ..Demand::of(reads)
            }),
            live_relays: (live_relays < load.relays).then_some(live_relays),
            traffic,
            load,
            reads,
            refuse: 0,
            need: keys.need(Demand::of(reads)),
            estimate: estimate::estimate(config, &load, today, seeds, of_text),
            history_download: estimate::history_download(config, &load, today, seeds),
            text,
            seeds_date: seeds.date.clone(),
            keys,
        }
    }

    /// The connections and the computed need for `relays` in place of those of the list, `refuse` of which refuse what
    /// live asks: collect sizes itself by the registry.
    pub(crate) fn for_relays(&mut self, relays: u64, refuse: u64) {
        let can_be_live = relays.saturating_sub(refuse);
        let live = if relays > self.load.relays {
            // Those past the list count as relays outside it.
            let lines = 1..=usize::try_from(relays).unwrap_or(usize::MAX);
            self.traffic.live(lines.map(Some))
        } else {
            self.live_relays.unwrap_or(relays)
        };
        let live = live.min(can_be_live);
        (self.reads, self.refuse) = (relays, refuse);
        self.live_relays = (live < can_be_live).then_some(live);
        self.collect = self.share.split(Demand {
            live,
            ..Demand::of(relays)
        });
        self.need = self.keys.need(self.every_relay());
    }

    /// What the computed need is for: every relay that can be live, live, and the history of all.
    pub(crate) fn every_relay(&self) -> Demand {
        Demand {
            live: self.reads.saturating_sub(self.refuse),
            ..Demand::of(self.reads)
        }
    }

    /// The text of a received event that the index reads; 0 with search off, or where the seed list does not say.
    pub(crate) fn text_per_event(&self) -> u64 {
        match &self.text {
            Some(Ok(text)) => text.per_event,
            _ => 0,
        }
    }

    /// The memory that holds the relays of the computed need and the text index (docs/spec/config.md#search-cost).
    pub(crate) fn memory_need(&self) -> u64 {
        let of_index = estimate::index_need(
            self.load.events_per_day,
            self.text_per_event(),
            &self.layout,
        );
        self.need.max(of_index)
    }
}

/// One error or warning: where, which key, which rule, and the sentence with its fix.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub(crate) struct Finding {
    /// The key path (`collect.relays[2]`); empty for a TOML syntax error.
    pub(crate) key: String,
    /// 1-based; `null` for a key that is missing.
    pub(crate) line: Option<u32>,
    /// The column in the line, counted from 1; null when the finding has no place in the file.
    pub(crate) column: Option<u32>,
    /// A stable name of the rule: `unknown-key`, `later-release`, `type`, `unit`, `event-size`, `smallest-memory`,
    /// `url-rules`, `credentials`, `required`, `alert-target`, `time-window`, `since-future`,
    /// `disk-free-min`, `level`, `kind`, `ephemeral-class`, `ephemeral-lean`, `overlap`, `seeds`, `collect-share`,
    /// `duplicate-relay`, `out-of-live`, `history-pool`, `transfer`, `skip-refetch`, `deletions`, `identity-name`,
    /// `licence`, `toml`, `file`, `no-file`, `secret-file`, `install-folder`, `bind-folder`, `generated-files`,
    /// `relay-state`, `machine-memory`, `keep-floor`, `keep-size`, `secret-key`, `contact`, `nip05`,
    /// `directory`, `geohash`, `geo-places`, `network`, `publish-relays`, `key-file`, `key-separation`, `vantage`,
    /// `rank-seeds`, `service-key`, `not-own-relay`, `access`, `origin`, `proxy-address`, `surface`,
    /// `relay-url`, `own-host`, `tor-proxy`.
    pub(crate) rule: String,
    /// What is wrong and how to repair it.
    pub(crate) message: String,
}

/// A value used, with its origin: `<file>:<line>`, `default` or `computed: <inputs>`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub(crate) struct Setting {
    /// The path of the key, as `collect.kinds`.
    pub(crate) key: String,
    /// The value that is used.
    pub(crate) value: Value,
    /// Where the value comes from: the file and its line, `default`, or `computed` with its inputs.
    pub(crate) origin: String,
    /// Why collect of this build does not apply the value yet; `null` when it does.
    pub(crate) not_applied: Option<String>,
    /// The value as the file writes it, or as it would write the default: the text for people keeps its unit. Empty for
    /// a list and a table.
    #[serde(skip)]
    pub(crate) written: String,
    /// The file has a line of the key, also one that says `"auto"` or the default.
    #[serde(skip)]
    pub(crate) set: bool,
}

/// What `check` found. `valid` is set when there is no error.
pub(crate) struct Checked {
    pub(crate) values: Vec<Setting>,
    pub(crate) errors: Vec<Finding>,
    pub(crate) warnings: Vec<Finding>,
    /// Facts that never change the exit code (encrypted content not stored).
    pub(crate) notes: Vec<String>,
    /// The keys that the values need.
    pub(crate) needs: Needs,
    /// The service key of the view of `[rank] seeds`, when `[rank.publish]` is on and `key_files` read its secret.
    pub(crate) service_key: Option<PubKey>,
    /// The key that signs NIP-66, when `[census.publish]` is on and `key_files` read it.
    pub(crate) publish_key: Option<PubKey>,
    pub(crate) valid: Option<(Config, Derived)>,
    /// The file when its one error is a seed list that cannot be read (`sound`).
    no_seeds: Option<(Config, FromKeys)>,
    /// The keys of a file with an error when each of them could be read: what is wrong is what they give together.
    refused: Option<Config>,
    /// The first 8 hex digits of the SHA-256 of the file; `None` when it was not read.
    pub(crate) hash: Option<String>,
    /// The file as it was read; empty when it was not.
    pub(crate) text: String,
}

impl Checked {
    /// The keys of the file, when `sound` gives them.
    pub(crate) fn config(&self) -> Option<&Config> {
        let valid = self.valid.as_ref().map(|(config, _)| config);
        valid.or_else(|| self.no_seeds.as_ref().map(|(config, _)| config))
    }

    /// The file for a reader that takes nothing of the seed list: a build that ships none is no fault of the file.
    pub(crate) fn sound(self) -> Option<(Config, FromKeys)> {
        let valid = self.valid.map(|(config, derived)| (config, derived.keys));
        valid.or(self.no_seeds)
    }

    /// The keys for a command that only reads the databases, with the error that stops the roles and does not stop it: a
    /// build that ships no seed list is none. `None`: a key could not be read.
    pub(crate) fn readable(&mut self) -> Option<Config> {
        let valid = self.valid.take().map(|(config, _)| config);
        let no_seeds = self.no_seeds.take().map(|(config, _)| config);
        valid.or(no_seeds).or_else(|| self.refused.take())
    }

    /// The first error that is not a seed list that cannot be read.
    pub(crate) fn error(&self) -> Option<&Finding> {
        self.errors.iter().find(|e| e.rule != NO_SEEDS)
    }

    /// Reads the key files of this installation as its roles do: a value whose key cannot be used and two files with
    /// one key are errors (docs/spec/config.md#errors). `env` reads a variable.
    pub(crate) fn key_files(&mut self, env: impl Fn(&str) -> Option<String>) {
        match self.needs.load(env) {
            Ok(mut keys) => {
                let service = keys.take(KeyFile::Nip85);
                self.service_key = service.map(|signer| signer.public_key());
                let publish = self.valid.as_ref().map(|(config, _)| &config.publish);
                self.publish_key = publish.filter(|p| p.enabled).and_then(|p| {
                    let signer = keys.take(match p.key_file {
                        Some(_) => KeyFile::Publish,
                        None => KeyFile::Identity,
                    });
                    Some(signer?.public_key())
                });
            }
            Err(errors) => {
                self.errors.extend(errors);
                self.valid = None;
                self.values.clear();
            }
        }
        self.errors = File::sorted(std::mem::take(&mut self.errors));
    }
}

/// The rule of the error of a seed list that is missing or cannot be read.
const NO_SEEDS: &str = "seeds";
/// The rule of the error of a file with no `memory`, the one required key.
pub(crate) const NO_MEMORY: &str = "required";
/// The rule of the error of a path with no file.
pub(crate) const NO_FILE: &str = "no-file";

/// The value of the key at `path` as the file writes it, in `config`; `None` for a text that is not set.
pub(crate) fn written_value(path: &str, config: &Config) -> Option<String> {
    keys::value(path, config)
}

/// Reads and checks the file at `path` on the day `today` (UTC), with the seed list `seeds` (`Seeds::load`): phase
/// two runs only when phase one found no error, and all errors of a phase come out together
/// (docs/spec/config.md#errors).
pub(crate) fn check(path: &Path, today: Date, seeds: Option<Result<Seeds, String>>) -> Checked {
    checked(File::read(path, today, None), seeds)
}

/// `check` of the `bigbrotr.toml` that `init` writes with `text`.
pub(crate) fn check_text(text: String, today: Date, seeds: &Seeds) -> Checked {
    let mut file = File::new("bigbrotr.toml".into(), today, None);
    file.hash = Some(hash(text.as_bytes()));
    file.text = text;
    checked(file, Some(Ok(seeds.clone())))
}

fn checked(mut file: File, seeds: Option<Result<Seeds, String>>) -> Checked {
    let Some(config) = file.config() else {
        return file.finish(None);
    };
    let derived = file.derived(&config, seeds);
    if let Some(derived) = derived.filter(|_| file.errors.is_empty()) {
        return file.finish(Some((config, derived)));
    }
    let but_seeds = file.errors.iter().all(|e| e.rule == NO_SEEDS);
    match config.memory.filter(|_| but_seeds) {
        Some(memory) => {
            let keys = FromKeys::of(&config, memory, file.today);
            Checked {
                no_seeds: Some((config, keys)),
                ..file.finish(None)
            }
        }
        None => Checked {
            refused: Some(config),
            ..file.finish(None)
        },
    }
}

/// Every setup gap of docs/spec/deploy.md#setup-gaps that is open: no backup target, no `notify_url`, no
/// `heartbeat_url`, and no ranking, when the file does not give one (`ranking`). `env` reads a variable; an alert
/// target counts when its variable names a file that holds a line, and a missing file is a target that is off (maintain
/// reads each "only when its file exists", docs/spec/deploy.md#secrets). A file that is there and breaks a file rule of
/// docs/spec/security.md#secrets is an error (rule `secret-file`), as it stops the role that reads it with exit 2. The
/// error names the file and the rule, never a byte of it.
pub(crate) fn setup_gaps(
    env: impl Fn(&str) -> Option<String>,
    ranking: bool,
) -> (Vec<SetupGap>, Vec<Finding>) {
    let set = |name: &str| env(name).filter(|v| !v.trim().is_empty());
    let mut errors = Vec::new();
    // The one read of maintain (`alerts::notify::read_url`): a file that maintain refuses is an error here too.
    let mut on = |variable: &str| match set(variable)
        .map(|path| (crate::alerts::notify::read_url(Path::new(&path)), path))
    {
        None => false,
        Some((Ok(url), _)) => url.is_some(),
        Some((Err(why), path)) => {
            errors.push(Finding {
                    key: String::new(),
                    line: None,
                    column: None,
                    rule: "secret-file".into(),
                    message: format!(
                        "the secret file {path} of {variable}: {why}; the role that reads it stops with exit 2"
                    ),
                });
            false
        }
    };
    let gaps = crate::status::setup_gaps(
        set(BACKUP_URL).is_some(),
        on(crate::alerts::notify::NOTIFY_FILE),
        on(crate::alerts::notify::HEARTBEAT_FILE),
        ranking,
    );
    (gaps, errors)
}

/// The hash that names the content of a file to a person: the first 8 hex digits of its SHA-256.
pub(crate) fn hash(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().take(4).map(|b| format!("{b:02x}")).collect()
}

struct File {
    /// The file name, as an origin names it (`bigbrotr.toml:9`).
    name: String,
    text: String,
    hash: Option<String>,
    errors: Vec<Finding>,
    warnings: Vec<Finding>,
    notes: Vec<String>,
    needs: Needs,
    /// The byte offset of the value of each key written in the file: an origin names its line, a finding about
    /// the value its line and column.
    origins: HashMap<String, Origin>,
    /// The keys and tables that this build does not read, each with its byte offset.
    unread: Vec<(usize, RemovedKey)>,
    /// A `since` after it is an error.
    today: Date,
    /// The service that starts from the file: it takes the keys of its rows and no other, and runs the checks whose
    /// keys it all reads (docs/spec/config.md#reload). `None`: every key, for `config check` and the commands.
    service: Option<Service>,
}

/// Where the file gives a value, and the value as written: the text of a string, the digits of a number, `true` or
/// `false`; empty for a list, a table and a text that holds a secret key.
struct Origin {
    at: usize,
    written: String,
}

impl Origin {
    fn of(item: &Item<'_>, text: &str) -> Origin {
        let at = item.span();
        let written = match item.get_ref() {
            DeValue::String(s) if !holds_secret_key(item.get_ref()) => s.to_string(),
            DeValue::Integer(_) | DeValue::Boolean(_) => {
                text.get(at.clone()).unwrap_or_default().to_owned()
            }
            _ => String::new(),
        };
        Origin {
            at: at.start,
            written,
        }
    }
}

/// The place of a key that stands in no table.
const TOP_LEVEL: &str = "the top level";
/// The most of `new_connections_per_second`: at it collect opens the 2,212 sockets of the example file in about 6 s,
/// so a larger value paces nothing.
const NEW_CONNECTIONS_MAX: u32 = 1000;
/// The most of `questions_at_once`: a server that takes more gives no more for it.
const QUESTIONS_MAX: usize = 16;
/// The default of `read_again_percent`: a quarter.
const READ_AGAIN: u64 = 25;
/// The most of `cores`: above every machine.
const CORES_MAX: u64 = 1024;
/// Alert targets are credentials: secret files, never keys (docs/spec/deploy.md#monitoring).
const ALERT_KEYS: &[&str] = &["notify_url", "heartbeat_url"];
/// The table of the one key on alerts, where a person can also look for the place of a target.
const ALERTS: &str = "alerts";

type Table<'i> = DeTable<'i>;
type Item<'i> = Spanned<DeValue<'i>>;

/// Where the host of the first URL in `text` begins: after its scheme and any slashes, for a parser takes `https:host` and
/// `https:\\host` too. `None`: no URL.
fn host_in(text: &str) -> Option<usize> {
    let lower = text.to_ascii_lowercase();
    let schemes = ["://", "http:", "https:", "ws:", "wss:"].into_iter();
    let at = schemes.filter_map(|s| lower.find(s).map(|at| at + s.len()));
    let rest = text.get(at.min()?..)?;
    Some(text.len() - rest.trim_start_matches(['/', '\\']).len())
}

/// `text` up to the first of `hidden` after `from`, with `rest` in the place of the rest.
fn up_to(text: &str, from: usize, hidden: &[char], rest: &str) -> String {
    match text[from..].find(hidden) {
        Some(at) => format!("{}{rest}", text[..from + at].trim_end_matches('/')),
        None => text.to_owned(),
    }
}

/// The name of a key as a message writes it: one that is a URL, a line that was turned round, up to its host.
fn key_name(key: &str) -> String {
    match host_in(key) {
        Some(host) => up_to(key, host, &['/', '\\', '?', '#'], "/…"),
        None => key.to_owned(),
    }
}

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

/// Whether a text of the value is or holds a secret key in its `nsec1…` form, at any depth.
fn holds_secret_key(value: &DeValue<'_>) -> bool {
    match value {
        DeValue::String(s) => s.to_ascii_lowercase().contains("nsec1"),
        DeValue::Array(a) => a.iter().any(|v| holds_secret_key(v.get_ref())),
        DeValue::Table(t) => t.iter().any(|(_, v)| holds_secret_key(v.get_ref())),
        _ => false,
    }
}

impl File {
    /// An empty file.
    fn new(name: String, today: Date, service: Option<Service>) -> File {
        File {
            name,
            text: String::new(),
            hash: None,
            errors: Vec::new(),
            warnings: Vec::new(),
            notes: Vec::new(),
            needs: Needs::default(),
            origins: HashMap::new(),
            unread: Vec::new(),
            today,
            service,
        }
    }

    /// The file at `path` for `service`. One that cannot be read is its one error.
    fn read(path: &Path, today: Date, service: Option<Service>) -> File {
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let mut file = File::new(name, today, service);
        match std::fs::read_to_string(path) {
            Ok(text) => {
                file.hash = Some(hash(text.as_bytes()));
                file.text = text;
            }
            Err(e) => {
                let (rule, message) = if e.kind() == std::io::ErrorKind::NotFound {
                    let message = format!("no configuration file at {}", path.display());
                    let why = out_of_sight(in_cli_service(), path, COPY_FILE);
                    (
                        NO_FILE,
                        why.map_or(message.clone(), |why| format!("{message}; {why}")),
                    )
                } else {
                    ("file", format!("cannot read {}: {e}", path.display()))
                };
                let f = file.finding("", None, rule, message);
                file.errors.push(f);
            }
        }
        file
    }

    /// Phase one: the keys of the file; `None` when it has an error.
    fn config(&mut self) -> Option<Config> {
        if !self.errors.is_empty() {
            return None;
        }
        let text = self.text.clone();
        match DeTable::parse(&text) {
            Ok(root) => self.phase_one(root.get_ref()),
            Err(e) => {
                let at = e.span().map_or(0, |s| s.start);
                self.error_at("", at, "toml", e.message().trim_end().to_owned());
                None
            }
        }
    }

    /// Phase two: what the keys give with the seed list, checked across keys. `None` when the list cannot be read, and
    /// for a service that takes nothing of it. The whole file, collect and the census do not go on without the list;
    /// serve only shows what it gives. A file with no `memory` has its error already, and no second phase.
    fn derived(
        &mut self,
        config: &Config,
        seeds: Option<Result<Seeds, String>>,
    ) -> Option<Derived> {
        if !self.errors.is_empty() {
            return None;
        }
        self.outward(config);
        self.ranking(config);
        self.memory_parts(config);
        if let Some(Service::Maintain | Service::Serve) = self.service {
            return None;
        }
        let seeds = seeds.unwrap_or_else(|| match config.relays {
            Relays::Listed(_) => Ok(Seeds::none()),
            Relays::Discovered => Err(format!(
                "this build ships no seed list (config/seeds.txt) and {} names none, and \"discovered\" starts from it",
                seeds::ENV
            )),
        });
        match seeds {
            Ok(seeds) => {
                let derived = Derived::of(config, config.memory?, self.today, &seeds);
                self.phase_two(config, &derived);
                Some(derived)
            }
            Err(why) => {
                self.no_seeds(why);
                None
            }
        }
    }

    /// Whether every key of `paths` is read here: a check across keys runs only then.
    fn reads(&self, paths: &[&str]) -> bool {
        paths.iter().all(|path| keys::reads(self.service, path))
    }

    /// The byte offset of the value of `key`; `None` when the file does not hold it.
    fn at(&self, key: &str) -> Option<usize> {
        self.origins.get(key).map(|o| o.at)
    }

    /// The errors in the order of the file; a missing key (no line) last.
    fn sorted(mut findings: Vec<Finding>) -> Vec<Finding> {
        findings.sort_by_key(|f| (f.line.is_none(), f.line, f.column));
        findings
    }

    fn finish(self, valid: Option<(Config, Derived)>) -> Checked {
        let values = valid
            .as_ref()
            .map(|(c, d)| self.values(c, d))
            .unwrap_or_default();
        Checked {
            hash: self.hash,
            text: self.text,
            values,
            errors: File::sorted(self.errors),
            warnings: File::sorted(self.warnings),
            notes: self.notes,
            needs: self.needs,
            service_key: None,
            publish_key: None,
            valid,
            no_seeds: None,
            refused: None,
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
        let at = self.at(key);
        let f = self.finding(key, at, rule, message);
        self.warnings.push(f);
    }

    /// The seed list cannot be read: nothing can be estimated, so the file is refused.
    fn no_seeds(&mut self, why: String) {
        let f = self.finding(
            "collect.relays",
            self.at("collect.relays"),
            NO_SEEDS,
            format!(
                "{why}: set {} to a seed list file, or name your own relays",
                seeds::ENV
            ),
        );
        self.errors.push(f);
    }

    /// The value as written in the file, for a message, which a role also logs. A value that holds an alert target is
    /// never shown: its `alert-target` error names the key (docs/spec/config.md#errors). A URL can stand in any key by
    /// mistake, and its path, its query and its fragment can hold a token: it is shown up to its host, and nothing after it.
    fn written(&self, item: &Item<'_>) -> String {
        let raw = self.raw(item);
        match host_in(&raw) {
            Some(host) => up_to(&raw, host, &['/', '\\', '?', '#'], "/…\""),
            None => up_to(&raw, 0, &['?', '#'], "…\""),
        }
    }

    /// `written` with the path and the query of a URL. Of a value with an `@`, all from the first `//` to the last `@` is
    /// left out: the user and the password of a URL, also of one that no rule can split.
    fn raw(&self, item: &Item<'_>) -> String {
        if holds_alert_target(item.get_ref()) {
            return "(a value with an alert target, not shown)".to_owned();
        }
        if holds_secret_key(item.get_ref()) {
            return "(a value with a secret key, not shown)".to_owned();
        }
        let whole = self.text.get(item.span()).unwrap_or("");
        if whole.contains(bigbrotr_serve::tokens::PREFIX) {
            return "(a value with a token of serve, not shown)".to_owned();
        }
        let text = whole.trim();
        let Some((login, host)) = text.rsplit_once('@') else {
            return text.to_owned();
        };
        let scheme = login.split_once("//").map_or("", |(scheme, _)| scheme);
        let slashes = if login.contains("//") { "//" } else { "" };
        format!("{scheme}{slashes}…@{host}")
    }

    /// A value where a relay URL can stand, also by mistake, as a message shows it: with its path, unless that is a secret
    /// one, `/…`. A path of a URL that the URL rules refuse is hidden, because those rules find the secret.
    fn written_relay(&self, item: &Item<'_>) -> String {
        let text = match item.get_ref() {
            DeValue::String(text) => text,
            DeValue::Array(_) => return "[…]".to_owned(),
            DeValue::Table(_) => return "{…}".to_owned(),
            _ => return self.written(item),
        };
        let hidden: &[char] = match url::reference(text) {
            Ok(url) if url.secret_path() => return format!("\"{}\"", url.shown()),
            Ok(_) => &['?', '#'],
            Err(_) => &['/', '\\', '?', '#'],
        };
        let raw = self.raw(item);
        up_to(&raw, host_in(&raw).unwrap_or(0), hidden, "/…\"")
    }

    fn line_of(&self, at: usize) -> u32 {
        self.position(at).0
    }

    fn phase_one(&mut self, root: &Table<'_>) -> Option<Config> {
        self.alert_targets(root, "");
        let mut config = defaults().clone();
        let tables = keys::tables();
        for (key, item) in root.iter() {
            match key.get_ref().as_ref() {
                // alert_targets reported it
                ALERTS if !matches!(item.get_ref(), DeValue::Table(_)) => {}
                name if tables.contains(&name) && !name.contains('.') => {
                    if let Some(table) = self.table(name, item) {
                        self.keys(name, table, &mut config);
                    }
                }
                name => self.other_key("", name, key.span().start, &tables),
            }
        }
        // before the error of no `memory`, with which the other keys can still be read
        let kinds = self.kinds(config.kinds.clone());
        if config.memory.is_none()
            && self.reads(&[keys::REQUIRED])
            && self.at(keys::REQUIRED).is_none()
        {
            let f = self.finding(
                keys::REQUIRED,
                None,
                NO_MEMORY,
                format!(
                    "memory in [resources] is the one required key; write memory = \"{}\" or more (bigbrotr init \
                     writes the computed need)",
                    size::text(config.layout().smallest())
                ),
            );
            self.errors.push(f);
        }
        config.kinds = kinds?;
        Some(config)
    }

    /// Takes each key of `table`, a table of `keys::KEYS`. The value of a key that the service does not read is not
    /// looked at.
    fn keys(&mut self, table: &str, values: &Table<'_>, config: &mut Config) {
        for (key, item) in values.iter() {
            let name = key.get_ref().as_ref();
            let path = format!("{table}.{name}");
            if keys::tables().contains(&path.as_str()) {
                if let Some(inner) = self.table(&path, item) {
                    self.keys(&path, inner, config);
                }
                continue;
            }
            let Some(row) = keys::find(table, name) else {
                self.other_key(table, name, key.span().start, &keys::names(table));
                continue;
            };
            if self.reads(&[&path]) {
                let origin = Origin::of(item, &self.text);
                self.origins.insert(path.clone(), origin);
                if holds_secret_key(item.get_ref()) {
                    self.secret_key(&path, item);
                    continue;
                }
                (row.read)(self, item, config);
            }
        }
    }

    fn table<'a, 'i>(&mut self, name: &str, item: &'a Item<'i>) -> Option<&'a Table<'i>> {
        match item.get_ref() {
            DeValue::Table(t) => Some(t),
            _ => {
                let message = format!(
                    "{name} = {} must be a table: [{name}]",
                    self.written_relay(item)
                );
                self.error_at(name, item.span().start, "type", message);
                None
            }
        }
    }

    /// A key or, with `table` empty, a table that this build does not read.
    fn other_key(&mut self, table: &str, name: &str, at: usize, candidates: &[&str]) {
        if ALERT_KEYS.contains(&name) || table == ALERTS {
            return; // alert_targets reported it
        }
        match table {
            "" => self.unknown(name, TOP_LEVEL, candidates, at),
            _ => self.unknown(name, &format!("[{table}]"), candidates, at),
        }
    }

    /// An error at `at` of what this build does not read; `name` is what `migrate --dry-run` calls it.
    fn unread(&mut self, name: String, key: &str, at: usize, rule: &str, message: String) {
        let removed = RemovedKey {
            key: name,
            message: message.clone(),
        };
        self.unread.push((at, removed));
        self.error_at(key, at, rule, message);
    }

    fn unknown(&mut self, key: &str, place: &str, candidates: &[&str], at: usize) {
        let key = &key_name(key);
        let near = candidates
            .iter()
            .map(|c| (distance(key, c), *c))
            .filter(|(d, _)| *d <= 2)
            .min();
        let message = match (near, table_of(key)) {
            (Some((_, c)), _) => format!("unknown key `{key}` in {place}; did you mean `{c}`?"),
            (None, Some(table)) => {
                format!("unknown key `{key}` in {place}; write it in [{table}]")
            }
            (None, None) => format!("unknown key `{key}` in {place}; remove it"),
        };
        let name = if place == TOP_LEVEL {
            key.to_owned()
        } else {
            format!("{place} {key}")
        };
        self.unread(name, key, at, "unknown-key", message);
    }

    /// A key `notify_url` or `heartbeat_url` in any table, and in `[alerts]` everything but its one key: the message
    /// names the secret file and never prints the value.
    fn alert_targets(&mut self, table: &Table<'_>, path: &str) {
        for (key, item) in table.iter() {
            let name = key.get_ref().as_ref();
            let at = key.span().start;
            let is_alerts = path.is_empty() && name == ALERTS;
            let is_other =
                path.strip_suffix('.') == Some(ALERTS) && keys::find(ALERTS, name).is_none();
            // A name in quotes can be the URL itself.
            let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
            let is_shown = !is_other || name.bytes().all(is_word);
            let name = if is_shown { name } else { "…" };
            if is_alerts && !matches!(item.get_ref(), DeValue::Table(_)) {
                self.unread(
                    ALERTS.to_owned(),
                    ALERTS,
                    at,
                    "alert-target",
                    "alerts is a table with one key, notify = \"action\" or \"all\"; remove the line, and write the \
                     URL of an alert target into its secret file, notify_url or heartbeat_url"
                        .into(),
                );
            } else if is_other && !ALERT_KEYS.contains(&name) {
                self.unread(
                    format!("[{ALERTS}] {name}"),
                    &format!("{path}{name}"),
                    at,
                    "alert-target",
                    format!(
                        "[{ALERTS}] has one key, notify, and `{name}` is another; remove the line, and write the URL of \
                         an alert target into its secret file, notify_url or heartbeat_url"
                    ),
                );
            } else if ALERT_KEYS.contains(&name) {
                let message = format!(
                    "{name} is an alert target, a credential that never goes in this file; remove the line and \
                     write the URL into the secret file {name}"
                );
                let key = format!("{path}{name}");
                let shown = path
                    .strip_suffix('.')
                    .map_or_else(|| name.to_owned(), |table| format!("[{table}] {name}"));
                self.unread(shown, &key, at, "alert-target", message);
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
                    self.written_relay(item)
                );
                self.error_at(key, at, "type", message);
                return None;
            }
        };
        let mut out: Vec<RelayUrl> = Vec::new();
        let mut first: HashMap<RelayUrl, usize> = HashMap::new();
        let mut failed = false;
        for (i, entry) in list.iter().enumerate() {
            let entry_key = format!("{key}[{i}]");
            let at = entry.span().start;
            let written = self.written_relay(entry);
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
            match url::reference(text) {
                Ok(u) if !matches!(u.network(), Network::Clearnet | Network::Tor) => {
                    let message = format!(
                        "{short}[{i}] = {written}: network {} comes with a later release; the networks are \
                         clearnet and tor; remove it",
                        u.network()
                    );
                    self.error_at(&entry_key, at, "later-release", message);
                    failed = true;
                }
                Ok(u) => match first.get(&u) {
                    Some(j) => {
                        let message = format!(
                            "{short}[{i}] = {written} is {short}[{j}] after normalization ({}); the second is \
                             ignored",
                            u.shown()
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
                        "{short}[{i}] = {written}: the URL rules refuse it: {e}; remove it \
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
                self.written_relay(item)
            );
            self.error_at("collect.networks", at, "type", message);
            return None;
        };
        let mut out = Vec::new();
        for (i, entry) in list.iter().enumerate() {
            let key = format!("collect.networks[{i}]");
            let at = entry.span().start;
            match entry.get_ref() {
                // A network written twice is one network, so it does not change the file of a role.
                DeValue::String(s) if s == "clearnet" || s == "tor" => {
                    let network = if s == "tor" {
                        Network::Tor
                    } else {
                        Network::Clearnet
                    };
                    if !out.contains(&network) {
                        out.push(network);
                    }
                }
                DeValue::String(s) if s == "i2p" || s == "loki" => {
                    let message = format!(
                        "networks[{i}] = {}: this network comes with a later release; write \"clearnet\", \"tor\" \
                         or both",
                        self.written(entry)
                    );
                    self.error_at(&key, at, "later-release", message);
                }
                _ => {
                    let message = format!(
                        "networks[{i}] = {}: unknown network; the networks are \"clearnet\" and \"tor\"",
                        self.written_relay(entry)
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

    /// `[search] kinds`: `"text"`, `"all"`, or a list of numbers and of ranges in quotes.
    fn search_kinds(&mut self, item: &Item<'_>) -> Option<SearchKinds> {
        const KEY: &str = "search.kinds";
        const FORMS: &str = "write \"text\", \"all\", or a list of kinds and ranges such as [1, 30023, \"30000-30009\"]";
        let at = item.span().start;
        let list = match item.get_ref() {
            DeValue::String(s) if s == "text" => return Some(SearchKinds::Text),
            DeValue::String(s) if s == "all" => return Some(SearchKinds::All),
            DeValue::Array(list) if !list.is_empty() => list,
            DeValue::Array(_) => {
                let message = "kinds = []: a search over no kind; write at least one kind, or enabled = false";
                self.error_at(KEY, at, "type", message.to_owned());
                return None;
            }
            _ => {
                let message = format!("{}: {FORMS}", self.said(KEY, item));
                self.error_at(KEY, at, "type", message);
                return None;
            }
        };
        let mut kinds = Vec::new();
        for (i, entry) in list.iter().enumerate() {
            let kind = match entry.get_ref() {
                DeValue::String(s) => kind_left(s),
                DeValue::Integer(_) => kind_left(&self.written(entry)),
                _ => Err(FORMS.to_owned()),
            };
            match kind {
                Ok(kind) => kinds.push(kind),
                Err(why) => {
                    let message = format!("kinds[{i}] = {}: {why}", self.written(entry));
                    let at = entry.span().start;
                    self.error_at(&format!("{KEY}[{i}]"), at, "kind", message);
                }
            }
        }
        (kinds.len() == list.len()).then_some(SearchKinds::List(kinds))
    }

    /// A level: `"full"`, `"lean"`, `"meta"` or `"skip"`. `shown` is the key as the message writes it.
    fn level(&mut self, key: &str, shown: &str, item: &Item<'_>) -> Option<Level> {
        let level = match item.get_ref() {
            DeValue::String(s) => Level::named(s),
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
    fn kind_rules(&mut self, table: &Table<'_>, kinds: &mut Kinds) {
        for (key, item) in table.iter() {
            let at = key.span().start;
            let name = key.get_ref().as_ref();
            let path = format!("collect.kinds.{}", quoted(name));
            let shown = format!("kinds.{}", quoted(name));
            let left = match name {
                _ if let Some(left) = kinds::NAMED.iter().find(|l| l.key() == name) => *left,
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
                    let names = kinds::NAMED.map(Left::key);
                    let names = names.each_ref().map(String::as_str);
                    self.unknown(k, "[collect.kinds]", &names, at);
                    continue;
                }
            };
            let origin = Origin::of(item, &self.text);
            self.origins.insert(path.clone(), origin);
            let Some(level) = self.level(&path, &shown, item) else {
                continue;
            };
            if let Some((a, b)) = left.span()
                && level == Level::Lean
                && a <= *EPHEMERAL.end()
                && *EPHEMERAL.start() <= b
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
                kinds.encrypted = rule;
            } else {
                kinds.rules.push(rule);
            }
        }
        let ranges: Vec<(u16, u16, u32)> = kinds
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

    /// The levels of every kind, once every rule of `read` is there and valid; every kind `skip` is refused before
    /// v0.5.
    fn kinds(&mut self, read: Kinds) -> Option<Kinds> {
        if !self.errors.is_empty() {
            return None;
        }
        let kinds = match Kinds::new(read.default, read.encrypted, read.rules, read.content_max) {
            Ok(k) => k,
            Err(e) => {
                let f = self.finding(
                    "collect.kinds",
                    self.at("collect.kinds"),
                    "kind",
                    format!("the rules of [collect.kinds] give no single level to some kind ({e}); remove the rule"),
                );
                self.errors.push(f);
                return None;
            }
        };
        Some(kinds)
    }

    /// The text of a value that is written in quotes with its unit: a size, a percent or a rate. A bare number and a
    /// value of another type are errors of `key`, worded by `fixes`.
    fn unit_text<'i>(
        &mut self,
        key: &str,
        item: &'i Item<'_>,
        fixes: &Fixes<'_>,
    ) -> Option<&'i str> {
        match item.get_ref() {
            DeValue::String(s) => Some(s.as_ref()),
            DeValue::Integer(_) | DeValue::Float(_) => {
                let digits = self.written(item);
                self.bare(key, item, fixes, &digits)
            }
            _ => {
                let message = format!("{}: wrong type; {}", self.said(key, item), fixes.wrong);
                self.error_at(key, item.span().start, "type", message);
                None
            }
        }
    }

    /// `text` as a size of `key`: with no unit the bare-number error of `digits`, another error worded by `fixes`.
    fn unit_size(
        &mut self,
        key: &str,
        item: &Item<'_>,
        (text, digits): (&str, &str),
        fixes: &Fixes<'_>,
    ) -> Option<u64> {
        match size::parse(text) {
            Ok(bytes) => Some(bytes),
            Err(SizeError::NoUnit) => self.bare(key, item, fixes, digits),
            Err(e) => {
                let message = format!("{}: {e}; {}", self.said(key, item), fixes.other);
                self.error_at(key, item.span().start, "unit", message);
                None
            }
        }
    }

    /// The error of the bare number `digits` as the value of `key`.
    fn bare<T>(
        &mut self,
        key: &str,
        item: &Item<'_>,
        fixes: &Fixes<'_>,
        digits: &str,
    ) -> Option<T> {
        let message = format!(
            "{}: a bare number has no unit; write {}",
            self.said(key, item),
            (fixes.bare)(digits)
        );
        self.error_at(key, item.span().start, "unit", message);
        None
    }

    /// `<short key> = <the value as written>`, the start of an error of a value.
    fn said(&self, key: &str, item: &Item<'_>) -> String {
        let short = key.rsplit('.').next().unwrap_or(key);
        format!("{short} = {}", self.written(item))
    }

    /// A size string; `example` is the form a fix proposes.
    fn size(&mut self, key: &str, item: &Item<'_>, example: &str) -> Option<u64> {
        let fixes = Fixes {
            bare: &|d| format!("\"{d}GB\" or \"{d}GiB\""),
            wrong: format!("write a size in quotes, such as \"{example}\""),
            other: format!("write a size such as \"{example}\""),
        };
        let text = self.unit_text(key, item, &fixes)?;
        // The digits of the fix are those of the file: the value as written, without its double quotes.
        let written = self.written(item);
        self.unit_size(key, item, (text, written.trim_matches('"')), &fixes)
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

    /// `Some(None)` for `"none"`.
    fn content_max(&mut self, item: &Item<'_>) -> Option<Option<u32>> {
        const KEY: &str = "collect.content_max";
        if matches!(item.get_ref(), DeValue::String(s) if s == "none") {
            return Some(None);
        }
        let bytes = self.size(KEY, item, "16KiB")?;
        if (MIN_EVENT_SIZE..=MAX_EVENT_SIZE).contains(&bytes) {
            return Some(u32::try_from(bytes).ok());
        }
        let message = format!(
            "content_max = {} is {bytes} bytes, outside \"1KiB\" to \"512KiB\" (1,024 to 524,288 bytes); a larger \
             content of a kind that people do not read is not stored; write a size in that range, or \"none\"",
            self.written(item)
        );
        self.error_at(KEY, item.span().start, "content-max", message);
        None
    }

    /// A key of `[resources.memory_parts]`: `Some(None)` for `"auto"`.
    fn memory_part(&mut self, part: Part, item: &Item<'_>) -> Option<Option<u64>> {
        if matches!(item.get_ref(), DeValue::String(s) if s == "auto") {
            return Some(None);
        }
        let key = format!("resources.memory_parts.{}", part.name());
        let bytes = self.size(&key, item, "1GB")?;
        if bytes >= part.least() {
            return Some(Some(bytes));
        }
        let message = format!(
            "{} = {} is below what the service needs to work, {}; write \"auto\" or a size from \"{}\"",
            part.name(),
            self.written(item),
            size::text(part.least()),
            size::text(part.least()),
        );
        self.error_at(&key, item.span().start, "memory-part", message);
        None
    }

    /// `cores`: `"auto"` or a whole number from 1 to `CORES_MAX`. Whether the machine has them is known where Compose
    /// starts the services: `config env` compares.
    fn cores(&mut self, item: &Item<'_>) -> Option<Cores> {
        match item.get_ref() {
            DeValue::String(s) if s == "auto" => return Some(Cores::Auto),
            DeValue::Integer(i) => {
                if let Some(n) = i64::from_str_radix(i.as_str(), i.radix())
                    .ok()
                    .and_then(|n| u64::try_from(n).ok())
                    .filter(|n| (1..=CORES_MAX).contains(n))
                {
                    return Some(Cores::Fixed(n));
                }
            }
            _ => {}
        }
        let message = format!(
            "cores = {}: write \"auto\", which leaves one core of the machine free, or a whole number of cores from 1",
            self.written(item)
        );
        self.error_at("resources.cores", item.span().start, "type", message);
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

    /// The key `key`: a whole number of `what` in `range`.
    fn count<N>(
        &mut self,
        key: &str,
        item: &Item<'_>,
        what: &str,
        range: RangeInclusive<N>,
    ) -> Option<N>
    where
        N: Copy + PartialOrd + TryFrom<i64> + TryInto<u64>,
    {
        if let DeValue::Integer(i) = item.get_ref()
            && let Some(n) = i64::from_str_radix(i.as_str(), i.radix())
                .ok()
                .and_then(|n| N::try_from(n).ok())
                .filter(|n| range.contains(n))
        {
            return Some(n);
        }
        let name = key.rsplit('.').next().unwrap_or(key);
        let n = |n: N| thousands(n.try_into().unwrap_or(u64::MAX));
        let message = format!(
            "{name} = {}: write a whole number of {what} from {} to {}",
            self.written(item),
            n(*range.start()),
            n(*range.end())
        );
        self.error_at(key, item.span().start, "type", message);
        None
    }

    /// `own_hosts`: each entry the host of a relay URL as `RelayUrl::host` gives it, whatever its case.
    fn own_hosts(&mut self, item: &Item<'_>) -> Option<OwnHosts> {
        const KEY: &str = "resources.own_hosts";
        const FORM: &str = "write the name alone, own_hosts = [\"relay.example.com\"]";
        let DeValue::Array(list) = item.get_ref() else {
            let message = format!(
                "own_hosts = {}: wrong type; {FORM}",
                self.written_relay(item)
            );
            self.error_at(KEY, item.span().start, "type", message);
            return None;
        };
        let mut hosts = Vec::with_capacity(list.len());
        for (i, entry) in list.iter().enumerate() {
            let host = match entry.get_ref() {
                DeValue::String(text) => url::reference(&format!("wss://{text}"))
                    .ok()
                    .map(|u| u.host().to_owned())
                    // A port, a path or a login is more than a host, and the URL rules take a `*`.
                    .filter(|host| host.eq_ignore_ascii_case(text) && !host.contains('*')),
                _ => None,
            };
            match host {
                Some(host) => hosts.push(host),
                None => {
                    let message = format!(
                        "own_hosts[{i}] = {}: not the host of a relay; {FORM}",
                        self.written_relay(entry)
                    );
                    let at = entry.span().start;
                    self.error_at(&format!("{KEY}[{i}]"), at, "own-host", message);
                }
            }
        }
        (hosts.len() == list.len()).then(|| OwnHosts::new(hosts))
    }

    /// The value of another word is not shown: it can be the URL of a target.
    fn notify(&mut self, item: &Item<'_>) -> Option<Notify> {
        let word = match item.get_ref() {
            DeValue::String(word) => word.as_ref(),
            _ => "",
        };
        let notify = [Notify::Action, Notify::All];
        let notify = notify.into_iter().find(|n| n.word() == word);
        if notify.is_none() {
            let message = "notify in [alerts]: write \"action\" (the alerts on which a person must act) or \"all\" \
                           (every alert); the URL of the target goes into the secret file notify_url";
            self.error_at(
                "alerts.notify",
                item.span().start,
                "type",
                message.to_owned(),
            );
        }
        notify
    }

    fn quiet_hour(&mut self, item: &Item<'_>) -> Option<QuietHour> {
        if let DeValue::String(text) = item.get_ref()
            && let Some(hour) = QuietHour::parse(text)
        {
            return Some(hour);
        }
        let message = format!(
            "quiet_hour = {}: write a time of the day in UTC, \"03:00\", or with your offset from UTC, \"03:00+09:00\"",
            self.written(item)
        );
        self.error_at("resources.quiet_hour", item.span().start, "type", message);
        None
    }

    /// The whole days of `name` in `[resources]`, from `least` to ten years; `what`: what they count.
    fn days(&mut self, item: &Item<'_>, name: &str, least: u32, what: &str) -> Option<u32> {
        if let DeValue::String(text) = item.get_ref()
            && let Some(Since::Back(days, Unit::Days)) = duration(text)
            && (least..=3_650).contains(&days)
        {
            return Some(days);
        }
        let message = format!(
            "{name} = {}: write how many days {what}, from \"{least} days\" to \"3650 days\"",
            self.written(item)
        );
        let key = format!("resources.{name}");
        self.error_at(&key, item.span().start, "type", message);
        None
    }

    /// `since`: `"all"`, `"none"`, a past day `"YYYY-MM-DD"`, or a duration.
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
        duration(text).or_else(|| {
            let why =
                "write \"all\", a date such as \"2025-01-01\", a duration such as \"180 days\", \
                       \"12 months\" or \"2 years\", or \"none\" for live only"
                    .to_owned();
            refuse(self, "time-window", why)
        })
    }

    /// `keep`: `"off"`, a duration in months or years from 3 months on, or a size.
    fn keep(&mut self, item: &Item<'_>) -> Option<Kept> {
        let key = "collect.keep";
        let fix = "write \"off\", a duration such as \"18 months\" or a size such as \"400GB\"";
        let fixes = Fixes {
            bare: &|d| format!("\"{d} months\" or \"{d}GB\""),
            wrong: fix.to_owned(),
            other: fix.to_owned(),
        };
        let text = self.unit_text(key, item, &fixes)?;
        if text == "off" {
            return Some(Kept::default());
        }
        let Some(back) = duration(text) else {
            let bytes = self.unit_size(key, item, (text, text), &fixes)?;
            return Some(Kept {
                written: size::text(bytes),
                limit: Some(Events::Size(bytes)),
            });
        };
        let months = match back {
            Since::Back(n, Unit::Months) => Ok(n),
            Since::Back(n, Unit::Years) => Ok(n.saturating_mul(12)),
            _ => Err((
                "time-window",
                "keep removes whole months; write months or years, such as \"18 months\""
                    .to_owned(),
            )),
        };
        let checked = match months {
            Ok(n) if n < NEWEST => Err((
                "keep-floor",
                format!(
                    "the {NEWEST} newest months are never removed; write \"{NEWEST} months\" or longer, or \"off\""
                ),
            )),
            other => other,
        };
        match checked {
            Ok(n) => Some(Kept {
                written: back.to_string(),
                limit: Some(Events::Since(keep::Since::Months(n))),
            }),
            Err((rule, why)) => {
                let message = format!("{}: {why}", self.said(key, item));
                self.error_at(key, item.span().start, rule, message);
                None
            }
        }
    }

    /// `disk_free_min`: `"auto"`, a size, or a percent from `"10%"` to `"50%"`.
    fn disk_free_min(&mut self, item: &Item<'_>) -> Option<DiskFreeMin> {
        let key = "resources.disk_free_min";
        let at = item.span().start;
        let written = self.written(item);
        let fix = "write \"auto\", a size such as \"200GB\" or a percent such as \"15%\"";
        let fixes = Fixes {
            bare: &|d| format!("\"{d}GB\" or \"{d}%\""),
            wrong: fix.to_owned(),
            other: fix.to_owned(),
        };
        let text = self.unit_text(key, item, &fixes)?;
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
        self.unit_size(key, item, (text, text), &fixes)
            .map(DiskFreeMin::Bytes)
    }

    /// `bandwidth` (a rate) or `transfer_per_month` (a size); `"0"` is no limit, `None` inside.
    fn limit(&mut self, key: &str, item: &Item<'_>, quantity: Quantity) -> Option<Option<u64>> {
        let (example, per) = match quantity {
            Quantity::Rate => ("5MB/s", "MB/s"),
            Quantity::Size => ("500GB", "GB"),
        };
        let fixes = Fixes {
            bare: &|d| format!("\"{d}{per}\", or \"0\" for no limit"),
            wrong: format!("write a value in quotes, such as \"{example}\", or \"0\" for no limit"),
            other: format!("write a value such as \"{example}\""),
        };
        let text = self.unit_text(key, item, &fixes)?;
        if text == "0" {
            return Some(None);
        }
        let size = match quantity {
            Quantity::Size => text,
            Quantity::Rate => match text.strip_suffix("/s") {
                Some(t) => t,
                None if text.bytes().all(|b| b.is_ascii_digit()) => {
                    return self.bare(key, item, &fixes, text);
                }
                None => {
                    let message = format!(
                        "{}: a rate is a size a second; write a rate such as \"{example}\"",
                        self.said(key, item)
                    );
                    self.error_at(key, item.span().start, "unit", message);
                    return None;
                }
            },
        };
        self.unit_size(key, item, (size, size), &fixes)
            .map(|bytes| (bytes > 0).then_some(bytes))
    }
}

/// A key of `[collect.kinds]` as a path writes it: `"7"` in quotes, `encrypted` bare.
fn quoted(name: &str) -> String {
    let name = key_name(name);
    if name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !name.starts_with(|c: char| c.is_ascii_digit())
    {
        name
    } else {
        format!("\"{name}\"")
    }
}

/// `"7"` or `"30000-30099"`: whole numbers from 0 to 65535, no leading zero, a range low to high. An error repeats a
/// text only when it is a number: a wrong one can be a URL with a token, and the caller knows how to show it.
pub(crate) fn kind_left(name: &str) -> Result<Left, String> {
    let number = |s: &str| -> Result<u16, String> {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(
                "not a kind; write a number such as \"7\" or a range such as \"30000-30099\""
                    .into(),
            );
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

/// How a key of a size, a percent or a rate words the fix of each error of its value (docs/spec/config.md#errors).
struct Fixes<'a> {
    /// The fix of a bare number: the forms with a unit of its digits.
    bare: &'a dyn Fn(&str) -> String,
    /// The fix of a value of another type.
    wrong: String,
    /// The fix of any other error of the size.
    other: String,
}

#[derive(Clone, Copy)]
enum Quantity {
    Size,
    Rate,
}

/// A duration, as the file and `init --since` take it: `180 days`, `180d`, `1 month`, `2 years`.
pub(crate) fn duration(text: &str) -> Option<Since> {
    let (n, unit) = quantity(text)?;
    let unit = match unit {
        "d" | "day" | "days" => Unit::Days,
        "m" | "mo" | "month" | "months" => Unit::Months,
        "y" | "year" | "years" => Unit::Years,
        _ => return None,
    };
    Some(Since::Back(n, unit))
}

/// The table that has the key `name`, when it is one.
fn table_of(name: &str) -> Option<&'static str> {
    let key = keys::KEYS.iter().find(|key| key.name == name)?;
    Some(key.table)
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

// `config check` on files, in process: a file of `tests/` beside the process tests of the command line.
#[cfg(test)]
#[path = "../../tests/config/check.rs"]
pub(crate) mod check_tests;

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::as_conversions)]

    use super::loaded::disk_plan;
    use super::*;
    use bigbrotr_query::config::Threshold;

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

    /// Property: `since` prints in the long form of the file, singular for 1, and that text gives the same value.
    /// Source of truth: docs/spec/config.md#time-window (`"all"`, `"none"`, a date, `"180 days"`), by hand.
    #[test]
    fn since_as_the_file_writes_it() {
        for (text, short, since) in [
            ("180 days", "180d", Since::Back(180, Unit::Days)),
            ("1 month", "1m", Since::Back(1, Unit::Months)),
            ("2 years", "2y", Since::Back(2, Unit::Years)),
        ] {
            assert_eq!(since.to_string(), text);
            assert_eq!(duration(text), Some(since));
            assert_eq!(duration(short), Some(since));
        }
        assert_eq!(Since::All.to_string(), "all");
        assert_eq!(Since::None.to_string(), "none");
        let day = Date::parse_day("2025-01-01").unwrap();
        assert_eq!(Since::Day(day).to_string(), "2025-01-01");
    }

    /// The split of `bytes` with `connections = "auto"`.
    fn auto(bytes: u64, relays: u64, bandwidth: u64) -> Collect {
        let share = CollectShare {
            bytes,
            bandwidth: Some(bandwidth),
            connections: Connections::Auto,
        };
        share.split(Demand::of(relays))
    }

    /// Property (#1828): the cold quota of one relay in a lane is 1/8 of the half of the cold total that the lane has,
    /// so at a small memory one relay with old months stops below it, never fills it alone; it is at most 32 MB on a
    /// large machine and at least 2 MiB, four events of the largest size, with a rest of nothing. Source of truth: the
    /// row "cold per relay" of docs/spec/flow.md#permits and the per-relay quota of docs/spec/flow.md#cold-quota.
    #[test]
    fn cold_per_relay_is_a_part_of_the_total() {
        let of = |share: u64| auto(share, 20, BANDWIDTH);
        let at = |memory: u64| of(Split::of(memory, &Layout::default()).collect);
        for memory in [3, 5, 7] {
            let c = at(memory * GB);
            let of_lane = c.cold_total / 2;
            assert_eq!(
                c.cold_per_relay,
                (of_lane / 8).max(4 * 512 * KIB),
                "{memory} GB"
            );
            assert!(c.cold_per_relay < of_lane / 4, "{memory} GB");
        }
        let large = at(64 * GB);
        assert_eq!(large.cold_total, large.rest / 8);
        assert_eq!(large.cold_per_relay, 32_000_000);
        assert_eq!(large.cold_per_relay, COLD_PER_RELAY);
        let nothing = of(0);
        assert_eq!(nothing.cold_total, 0);
        assert_eq!(nothing.cold_per_relay, 4 * 512 * KIB);
    }

    /// Property: `connections = "auto"` never fails for the memory: at the smallest `memory`, beside each helper that
    /// takes a part of it, the collect share holds its fixed parts and the history floor. Source of truth:
    /// docs/spec/config.md#shares.
    #[test]
    fn smallest_memory_holds_the_floor() {
        for (tor, rank) in [(false, false), (true, false), (false, true), (true, true)] {
            let layout = Layout {
                tor,
                rank,
                ..Layout::default()
            };
            let split = Split::of(layout.least(), &layout);
            let c = auto(split.collect, 100_000, BANDWIDTH);
            assert!(c.socket_room > HISTORY_FLOOR, "{tor} {rank}: {c:?}");
            assert_eq!(c.history_pool, HISTORY_FLOOR, "{tor} {rank}");
        }
    }

    /// Property: the derived sockets and pools equal the columns of the collector share table, the load test machine
    /// included, and the live + history split of the worked cases. Source of truth: the tables of
    /// docs/spec/flow.md#permits and docs/spec/config.md#shares, read from the spec text.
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
            let layout = Layout {
                most: derived::most(relays),
                ..Layout::default()
            };
            let split = Split::of(memory, &layout);
            let c = auto(split.collect, relays, bandwidth);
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
            near(c.rest, &row("**rest, in eighths")[col], 1e9, &what("rest"));
            let parts = [
                ("dedupe map", c.map_bytes),
                ("live pool", c.live_bytes),
                ("history cap", c.history_cap),
                ("cold buffers", c.cold_total),
                ("cold per relay", c.cold_per_relay),
                ("lists of the history sessions", c.lists),
            ];
            for (label, bytes) in parts {
                near(bytes, &row(label)[col], 1e6, &what(label));
            }
            let lists = &row("lists of the running reconciliations")[col];
            near(c.rest / 8, lists, 1e6, &what("lists"));
            let of_parts = c.map_bytes + c.live_bytes + c.history_cap + c.cold_total + c.lists;
            assert!(of_parts + c.rest / 8 <= c.rest, "{}", what("parts"));
        }

        // The worked cases: memory and relays give the socket room and live + history.
        let cases = rows(&spec("config.md"), "shares");
        let mut checked = 0;
        for case in cases
            .iter()
            .filter(|r| r.len() == 6 && r[1].starts_with("`\""))
        {
            let memory = (first(&case[1]) * 1e9) as u64;
            let relays = first(&case[2]) as u64;
            let split = Split::of(memory, &Layout::default());
            let c = auto(split.collect, relays, BANDWIDTH);
            assert_eq!(c.socket_room, first(&case[3]) as u64, "{}", case[0]);
            let split_cell = case[4].replace(',', "");
            let want = split_cell.split(';').next().unwrap();
            assert_eq!(
                want,
                format!("{} + {} = {}", c.live, c.history_pool, c.sockets()),
                "{}",
                case[0]
            );
            checked += 1;
        }
        assert_eq!(checked, 6, "the worked cases of config.md#shares");

        // A cap takes from the history pool first, down to the floor, then from live.
        let split = Split::of(24 * GB, &Layout::default());
        let cap = |n| {
            let share = CollectShare {
                bytes: split.collect,
                bandwidth: Some(20 * 1_000_000),
                connections: Connections::Fixed(n),
            };
            let c = share.split(Demand::of(2_000));
            (c.live, c.history_pool)
        };
        assert_eq!(cap(5000), (2000, 1600));
        assert_eq!(cap(3000), (2000, 1000));
        assert_eq!(cap(2020), (2000, 20));
        assert_eq!(cap(1000), (980, 20));
        assert_eq!(cap(10), (0, 10));
    }

    /// The free space of column `col` of the table of docs/spec/flow.md#disk (1: GB with `disk_free_min` = 180 GB, 2: a
    /// percent with "15%"): the engine refusal, the collection guard, the history guard and the alert.
    pub(crate) fn disk_column(col: usize) -> [f64; 4] {
        let table = rows(&spec("flow.md"), "disk");
        ["ClickHouse", "collection guard", "history guard", "alert"].map(|label| {
            let r = table.iter().find(|r| r[0].starts_with(label)).unwrap();
            // The alert cell names the growth rule first; its free-space value is the last number.
            let cell = r[col]
                .rsplit(['<', ' '])
                .find(|w| w.starts_with(|c: char| c.is_ascii_digit()));
            first(cell.unwrap_or(&r[col]))
        })
    }

    /// Property: `disk_free_min` gives the four thresholds × 1, × 4/3, × 5/3, × 2, and "auto" those of its 10 GB floor
    /// before the first partition. Source of truth: the columns of the table of docs/spec/flow.md#disk (180 GB and
    /// "15%"), and 200 GB and 10 GB computed by hand.
    #[test]
    fn disk_thresholds_match_spec() {
        let bytes = |min| {
            let d = disk_plan(min);
            [d.refuse, d.collection_stop, d.history_stop, d.alert].map(|t| match t {
                Threshold::Bytes(b) => b,
                Threshold::Percent(p) => panic!("{p}% is no size"),
            })
        };
        assert_eq!(
            bytes(DiskFreeMin::Bytes(180 * GB)).map(|b| b as f64 / 1e9),
            disk_column(1)
        );
        let d = disk_plan(DiskFreeMin::Percent(15));
        let percent = [d.refuse, d.collection_stop, d.history_stop, d.alert].map(|t| match t {
            Threshold::Percent(p) => p,
            Threshold::Bytes(b) => panic!("{b} B is no percent"),
        });
        assert_eq!(percent, disk_column(2));
        assert_eq!(
            bytes(DiskFreeMin::Bytes(200 * GB)),
            [
                200_000_000_000,
                266_666_666_666,
                333_333_333_333,
                400_000_000_000
            ]
        );
        assert_eq!(
            bytes(DiskFreeMin::Auto),
            [
                10_000_000_000,
                13_333_333_333,
                16_666_666_666,
                20_000_000_000
            ]
        );
    }
}
