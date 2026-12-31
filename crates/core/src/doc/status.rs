//! `bigbrotr.status/1` as `bigbrotr status --json` prints it (docs/spec/api.md#res-status, docs/spec/cli.md#status):
//! the keys of v0.2, and the keys of v0.3 added to them (`verdict`, `setup`, the other roles, `seen`, `traffic`,
//! `backup`, `notify`, `heartbeat`, `alerts_ended`), and `maintain.keep` of v0.4. `maintain.text_index` (v0.9) and
//! `maintain.rank` (v0.10) are `null` until their source exists.
//!
//! A value that `status` did not read is `null` and its key stays, never 0, `false`, `""` or `[]`: each `Option`
//! below that has no other comment is that "not read" (docs/spec/api.md#res-status).

use schemars::{JsonSchema, Schema};
use serde::{Deserialize, Serialize};

use super::{FailedTable, Links, Missing, MissingWord, RankSurface, SearchSurface};
use crate::path::{Kept, Path};
use crate::policy::KindRuns;

/// Makes every key of an object schema required. schemars leaves a field of type `Option` out of `required`, and
/// `#[schemars(required)]` drops its `null`; the key of a value not read stays, so the schema requires it as `T` or
/// `null` (the `DECISIONS.md` row of "not read").
pub fn every_key_required(schema: &mut Schema) {
    let keys: Vec<serde_json::Value> = schema
        .get("properties")
        .and_then(serde_json::Value::as_object)
        .map(|p| p.keys().cloned().map(serde_json::Value::String).collect())
        .unwrap_or_default();
    // The order of the fields, as serde writes them, is the order that `required` lists first.
    let mut required: Vec<serde_json::Value> = schema
        .get("required")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    for key in keys {
        if !required.contains(&key) {
            required.push(key);
        }
    }
    schema.insert("required".to_owned(), serde_json::Value::Array(required));
}

// docs/spec/flow.md#status.
/// The installation's roles, lag, disk, memory and alerts, built from the status rows in PostgreSQL, so it works with
/// ClickHouse down.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct StatusDoc {
    // First key: serde writes the fields in this order.
    pub format: StatusFormat,
    /// The version of the binary that built the document.
    pub bigbrotr: String,
    pub as_of_ms: i64,
    pub verdict: Verdict,
    /// The parts of the installation that are not set up; they never set the verdict. `[]`: read, and none.
    pub setup: Option<Vec<SetupGap>>,
    /// The first 8 hex digits of the SHA-256 of `bigbrotr.toml`: its name, not what is compared. This key and the five
    /// after it are null outside an install folder.
    pub config_hash: Option<String>,
    /// The first error in `bigbrotr.toml`: the roles run on the file applied last; null with none.
    pub config_error: Option<String>,
    /// The files are applied to every service that is compared; null with none to compare.
    pub config_applied: Option<bool>,
    /// The services that run something else than the files say, the engines too, which `docker compose up -d` starts
    /// again; null when none was compared.
    pub not_applied: Option<Vec<String>>,
    /// No input of `config env` changed after its last run.
    pub generated_current: Option<bool>,
    // docs/spec/config.md#reload.
    /// The one way to apply the files; `[]`: nothing to do.
    pub config_fix: Option<Vec<String>>,
    pub schema: SchemaVersions,
    /// The configuration names a relay and stores some kind, so a collect is to run; `false`: none is to run, and
    /// `roles.collect` is null.
    pub collects: bool,
    /// The configuration names a relay to check, or one to send the ranking to, so a census is to run; `false`: none is
    /// to run, and `roles.census` is null.
    pub runs_census: bool,
    pub roles: Roles,
    /// The events that the record has got: what collect has written and what the imports brought. The count with no
    /// condition gives the same number. A later removal does not lower it. Null before the first of either.
    pub stored: Option<u64>,
    /// What collect has written since the first start; null before the first acknowledged epoch.
    pub seen: Option<Seen>,
    /// The one count of sightings, which every surface prints.
    pub sightings: Sightings,
    /// The import that started last; null with none.
    pub imported: Option<Imported>,
    /// The action of `bigbrotr prune` or `keep` that has not ended, of several the first; null with none, and while
    /// ClickHouse does not answer.
    pub prune: Option<OpenPrune>,
    /// The transfer of this calendar month; null with no `transfer_per_month`.
    pub traffic: Option<Traffic>,
    /// What the network carries of new connections, once it carried less than the configuration asks for; null while
    /// nothing broke it.
    pub network: Option<NetworkPace>,
    pub lag: Lag,
    /// Null until collect, or maintain where no collect is to run, has written its first row.
    pub disk: Option<Disk>,
    pub memory: Memory,
    pub backup: Option<BackupStatus>,
    pub notify: Option<Delivery>,
    pub heartbeat: Option<Delivery>,
    // docs/spec/flow.md#alerts.
    /// The firing alerts, evaluated by maintain. `[]`: read, and none.
    pub alerts: Option<Vec<Alert>>,
    /// The alerts that ended in the last 24 hours. `[]`: read, and none.
    pub alerts_ended: Option<Vec<EndedAlert>>,
    /// The firing warnings, with the fields of an alert; they wake nobody.
    pub warnings: Option<Vec<Alert>>,
    /// The conditions that hold and have not fired their rule yet. `[]`: read, and none.
    pub pending: Option<Vec<Pending>>,
    /// The values of the row of collect that no collect gives, each named with what is wrong: the document holds the
    /// nearest value that is possible. `[]`: none; null without a row of collect.
    pub wrong_values: Option<Vec<String>>,
    pub links: Links,
}

format_word!(StatusFormat, "bigbrotr.status/1");

// docs/spec/flow.md#alerts.
/// Whether all is well, and why not.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Verdict {
    pub state: VerdictState,
    /// The name of the first alert or warning (`RoleDown` for a stale role, `RoleLate` for a late one); null when the
    /// verdict is `ok`, `starting` or `unknown`.
    pub reason: Option<String>,
    /// What gave the verdict: the value of the reason, or why nothing is known. With `ok` it is the statistic that failed
    /// and that maintain tries again by itself; null when there is none.
    pub value: Option<String>,
    pub fix: Vec<String>,
}

impl Verdict {
    /// Nothing is wrong.
    pub fn ok() -> Verdict {
        Verdict {
            state: VerdictState::Ok,
            reason: None,
            value: None,
            fix: Vec::new(),
        }
    }
}

/// `fail`: a role is stale or a critical alert fires; `warn`: a role is late, or any other alert or warning fires;
/// `starting`: the roles started in the last 30 s and maintain has evaluated no rule yet, or the first row of collect
/// comes, for which it has 2 min; `unknown`: no rule was evaluated in the last 30 s, so nothing says that all is well. A
/// closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum VerdictState {
    Ok,
    Warn,
    Fail,
    Starting,
    Unknown,
}

/// A rule whose condition holds, and which fires when it has held for the hold time of the rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Pending {
    /// The name of the rule.
    pub name: String,
    pub since_ms: i64,
    /// When the rule fires, if the condition holds until then.
    pub fires_ms: i64,
}

/// One part of the installation that is not set up, with the steps that close it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetupGap {
    /// The part that is not set up.
    pub id: SetupId,
    /// How it stands: `none` for a part that was never set, `off` for one that is off.
    pub state: SetupState,
    pub fix: Vec<String>,
}

/// A part of the installation that can be set up. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SetupId {
    /// `none`: no backup target. `off`: a check refuses each backup before it starts, as after a restore.
    Backup,
    /// No `notify_url`.
    Notify,
    /// No `heartbeat_url`.
    Heartbeat,
    /// No `[rank] seeds`.
    Ranking,
}

/// How a part that is not set up stands. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SetupState {
    None,
    Off,
}

/// The last migration applied. The ledger of ClickHouse is in ClickHouse, which `status` does not ask: `doctor` reads
/// it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct SchemaVersions {
    /// The number of the last migration of PostgreSQL; null when it was not read.
    pub postgres: Option<u32>,
}

/// Keyed by role name; a role that does not run is absent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Roles {
    // Absent, never null: the schema is the role's, and the key is not required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "CollectStatus")]
    pub collect: Option<CollectStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "CensusStatus")]
    pub census: Option<CensusStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "ServeStatus")]
    pub serve: Option<ServeStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "MaintainStatus")]
    pub maintain: Option<MaintainStatus>,
}

// docs/spec/flow.md#disk, docs/spec/collect.md#prune-pause.
/// `late`: the heartbeat is older than 3 ticks and the process of the role lives, for as long as it lives. `stale`: the
/// role gives no sign of life. `paused`: collect with every live subscription closed, at the collection guard or while a
/// prune runs. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RoleState {
    Running,
    Idle,
    Paused,
    Stopped,
    Late,
    Stale,
}

impl RoleState {
    /// The process of the role lives.
    pub fn runs(self) -> bool {
        !matches!(self, RoleState::Stopped | RoleState::Stale)
    }
}

// docs/spec/flow.md#governor.
/// The `governor` row of collect.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct CollectStatus {
    pub state: RoleState,
    /// The role runs the files of the install folder; null when it is stopped, late or stale: it is not compared.
    pub config_applied: Option<bool>,
    pub since_ms: i64,
    pub heartbeat_age_s: u64,
    /// `chain`: an epoch waits for the engines for longer than 3 ticks; `prune`: collect stands still until a prune ends;
    /// null while nothing is known to hold collect.
    pub held_by: Option<String>,
    pub relays: CollectRelays,
    pub ingest: Ingest,
    pub governor: Governor,
    pub history: HistoryLeft,
    // docs/spec/flow.md#status.
    /// The stage that limits now: a name of the `STAGE` column of `status collect`, `bandwidth` for the history
    /// bandwidth, or `none`.
    pub bottleneck: String,
    // docs/spec/collect.md#auth.
    /// The offset of the clock of the host in seconds while it keeps collect from answering a relay that asks for AUTH;
    /// null: nothing does, or `[collect] auth` is off.
    pub auth_clock_off_s: Option<i64>,
}

impl CollectStatus {
    /// Whether the last minute is one that this collect worked in, at `as_of_ms`: then a time of the last minute that is null
    /// says that no event came. Before that, and of a collect that does not run, it says only that nothing is measured.
    pub fn is_measured(&self, as_of_ms: i64) -> bool {
        self.state.runs() && as_of_ms.saturating_sub(self.since_ms) >= 60_000
    }
}

// docs/spec/flow.md#history-progress.
/// What history received, what holds it now, and when it ends.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct HistoryLeft {
    /// The events that history received since the first start; an event counts once for each relay that sent it. Null
    /// before collect has read its sessions.
    pub received_events: Option<u64>,
    /// The bytes of its answers, without the events that a NIP-77 session asks by id; null with `received_events`.
    pub received_bytes: Option<u64>,
    /// The bytes that collect received in a second for anything but live, in the last hour.
    pub bytes_per_s_1h: f64,
    /// Half of the relays have given their history from now down to this day; null when half of them are done.
    pub reached: Option<String>,
    /// What holds history now: `disk`, `transfer`, `memory`, `database`, `processor`, `credit` or `bandwidth`, which hold
    /// all of it, else what most relays with history left wait for: `host_pace`, `hourly_connections`, `relay_wait`,
    /// `memory`, `sockets`, `own_fault`, or `answers` when most of them are asked now. Null when nothing is left.
    pub held_by: Option<String>,
    pub waits: HistoryWaits,
    /// At the pace of the last 24 h: the least that it takes when `end` is the word of a limit. Null while collect has run
    /// for less than an hour, while too little came to have a pace, while the disk stops history, and when nothing but
    /// `present` is left.
    pub days_left: Option<u32>,
    /// What sets the end: the host that takes longest, or the word of `held_by` when all relays share that limit; null
    /// with `days_left`.
    pub end: Option<String>,
    /// The second part of history, while a relay gives it; no month, `reached` or `days_left` counts it.
    pub present: Option<PresentLeft>,
}

// docs/spec/collect.md#present-state.
/// The newest profiles, contact lists and relay lists from before the first day of history, which a relay gives once it
/// has given all since that day.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct PresentLeft {
    /// The first day of history.
    pub before: String,
    /// The relays that have given all since that day, and still give these.
    pub relays: u32,
    /// Every relay has given all since that day: only these are left.
    pub alone: bool,
}

// docs/spec/flow.md#history-limit.
/// The relays with history left, by what each of them waits for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct HistoryWaits {
    /// It is asked now.
    pub asked: u32,
    /// Its host had its requests of this minute, or asked for a pause.
    pub host_pace: u32,
    /// Of `host_pace`, the relays whose host showed no limit below `requests_per_minute`, while that key can be higher.
    pub host_pace_at_key: u32,
    /// It, or its host, had its new connections of this time.
    pub hourly_connections: u32,
    /// Its last session or connection failed, and it is asked again later.
    pub relay_wait: u32,
    /// The memory of history has no room for its session, or for more of its cold rows.
    pub memory: u32,
    /// No connection of history is free for it.
    pub sockets: u32,
    /// Nothing starts now: history has no credit.
    pub credit: u32,
    /// The Tor proxy of this installation does not answer, its network takes no new connection and the relay has none
    /// open, or the clock of its host is off while the relay asks for AUTH.
    pub own_fault: u32,
    /// Of `own_fault`, the relays that wait for the clock.
    pub own_fault_clock: u32,
    /// Of `own_fault`, the relays that wait for the network; those in neither count wait for the proxy.
    pub own_fault_path: u32,
}

/// The counts that the writer keeps at each acknowledged epoch; an import is not in them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct Seen {
    /// The new events: an event that the record held already is not one.
    pub events: u64,
    /// The relays that gave or announced one of them. Null when it is not known: with `provenance = "off"` no row says
    /// which relay gave an event.
    pub relays: Option<u32>,
    /// The first acknowledged epoch.
    pub since_ms: i64,
    /// The new events of the current and of the previous UTC day.
    pub events_today: u64,
    /// The new events of the previous UTC day.
    pub events_yesterday: u64,
}

// docs/spec/data.md#import.
/// The import that started last, from its job row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct Imported {
    /// The number of the import: each of its sightings has it.
    pub import_id: u16,
    /// The name of its source, as `imports.source` has it: a text that the source can give.
    pub source: String,
    pub started_ms: i64,
    /// null while it runs, and after a stop: the same command goes on.
    pub ended_ms: Option<i64>,
    /// The new events that it has stored.
    pub events: u64,
    /// Every row of the source was good; null before the end.
    pub ok: Option<bool>,
}

// docs/spec/data.md#prune-restart.
/// An action that takes a part out of the record. It runs, or it stopped in the middle, and maintain goes on with it: until
/// its end an answer can hold a part of what it removes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OpenPrune {
    /// Its form, never what it removes: `months` (`--before`), `keep`, `provenance`, `kind`, `level`, `author`, `id` or
    /// `import`.
    pub what: String,
    pub started_ms: i64,
}

// docs/spec/statistics.md#sighting-count.
/// The sightings of the record: each event once for each relay that gave or announced it, an alias counted as its
/// relay. All of it is of one cut: the end of the insert day `as_of`, or, before the first closed day, the time
/// `so_far_ms`. A later removal does not lower the count.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct Sightings {
    /// Null with its word in `missing`, as each of the values below.
    pub count: Option<u64>,
    /// The number of the rows, while no insert day is closed and they are too many to count each pair once: `count` is
    /// null then, and never above it. A pair has more than one row when the event came by another method, by a second
    /// address of the relay, or again before the engine merged its rows. Null else.
    pub count_at_most: Option<u64>,
    /// The relays that they are on.
    pub relays: Option<u64>,
    /// When the first event arrived here, Unix milliseconds; an import brings no time. Null with no arrival.
    pub first_seen_ms: Option<i64>,
    /// When a relay last gave or announced an event for the first time, Unix milliseconds. Null with no arrival.
    pub last_seen_ms: Option<i64>,
    /// The whole seconds between the two. Null with no arrival.
    pub span_s: Option<u64>,
    /// The closed insert day up to which all of it holds; null before the first one.
    pub as_of: Option<String>,
    /// The time of the read, Unix milliseconds, while no insert day is closed; null after.
    pub so_far_ms: Option<i64>,
    pub missing: Missing,
}

impl Sightings {
    const COUNT: &str = "count";
    const RELAYS: &str = "relays";
    /// What rests on the arrivals of each relay.
    const ARRIVALS: [&str; 4] = [Self::RELAYS, "first_seen_ms", "last_seen_ms", "span_s"];

    /// Nothing, for the cause `word`.
    pub fn none(word: MissingWord) -> Sightings {
        let paths = [Self::COUNT].into_iter().chain(Self::ARRIVALS);
        Sightings {
            count: None,
            count_at_most: None,
            relays: None,
            first_seen_ms: None,
            last_seen_ms: None,
            span_s: None,
            as_of: None,
            so_far_ms: None,
            missing: Missing(paths.map(|path| (path.to_owned(), word)).collect()),
        }
    }

    /// The count alone, up to `as_of`: the relays and the times wait for their table.
    pub fn count_alone(count: u64, as_of: String) -> Sightings {
        let mut doc = Sightings::none(MissingWord::NotYet);
        doc.missing.0.retain(|(path, _)| path != Self::COUNT);
        (doc.count, doc.as_of) = (Some(count), Some(as_of));
        doc
    }

    /// No more than `rows` at `now_ms`, before the first closed day: all the rest waits for it.
    pub fn at_most(rows: u64, now_ms: i64) -> Sightings {
        Sightings {
            count_at_most: Some(rows),
            so_far_ms: Some(now_ms),
            ..Sightings::none(MissingWord::NotYet)
        }
    }

    /// The number that a text gives, and what it says before it: nothing for the count.
    pub fn number(&self) -> Option<(&'static str, u64)> {
        let count = self.count.map(|n| ("", n));
        count.or(self.count_at_most.map(|n| ("at most ", n)))
    }

    /// Why there is no count; `None` with one.
    pub fn no_count(&self) -> Option<MissingWord> {
        self.why(Self::COUNT)
    }

    /// Why the relays, and the times of their arrivals, are not there; `None` with them.
    pub fn no_relays(&self) -> Option<MissingWord> {
        self.why(Self::RELAYS)
    }

    fn why(&self, path: &str) -> Option<MissingWord> {
        let word = |(of, word): &(String, MissingWord)| (of == path).then_some(*word);
        self.missing.0.iter().find_map(word)
    }
}

// docs/spec/flow.md#transfer.
/// The bytes received in this calendar month (UTC), live included, against `transfer_per_month`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct Traffic {
    /// The bytes received since the start of the month; null when they were not read.
    pub month_bytes: Option<u64>,
    /// The most bytes of a month: `transfer_per_month`.
    pub cap_bytes: u64,
    /// The cap has no bytes left: until the next month no relay is live and history waits.
    pub cap_reached: bool,
}

// docs/spec/collect.md#learned-pace.
/// The new connections that the path of the network carries, as the census learned it from the relays that prove its
/// own network.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct NetworkPace {
    /// Of which addresses the network takes no new connection now: a probe of the census reached nothing there, and the
    /// dials since then fail. Null while it takes them.
    pub broken: Option<Broken>,
    /// The new connections a second of all roles together now.
    pub connections_per_s: u32,
    /// The most of them: `new_connections_per_second`.
    pub connections_per_s_max: u32,
    /// The pace that broke the path last; null when none did.
    pub broke_per_s: Option<u32>,
    /// When it broke the path; null when none did.
    pub broke_ms: Option<i64>,
    /// The connections that were open while the path took no new one at the lowest pace: about as many as the network
    /// holds. Null while it takes them.
    pub holds: Option<u32>,
}

/// The addresses that a broken path does not reach. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum Broken {
    /// Every address.
    #[serde(rename = "all")]
    All,
    /// Those of IPv4; the ones of IPv6 answer.
    #[serde(rename = "v4")]
    V4,
}

impl NetworkPace {
    /// `kept` under the key; `None`: the path carries it.
    pub fn of(kept: Kept, key: u32) -> Option<NetworkPace> {
        let pace = kept.pace(key);
        let learned = kept.learned.filter(|_| pace < key);
        let broken = match kept.path {
            Path::Works => None,
            Path::Broken => Some(Broken::All),
            Path::BrokenV4 => Some(Broken::V4),
        };
        (broken.is_some() || learned.is_some() || kept.holds.is_some()).then_some(NetworkPace {
            broken,
            connections_per_s: pace,
            connections_per_s_max: key,
            broke_per_s: learned.map(|l| l.broke),
            broke_ms: learned.map(|l| l.broke_at_ms),
            holds: kept.holds,
        })
    }
}

/// The status row of the census: its last check and the health of the active relays.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct CensusStatus {
    pub state: RoleState,
    /// The role runs the files of the install folder; null when it is stopped, late or stale: it is not compared.
    pub config_applied: Option<bool>,
    pub since_ms: i64,
    pub heartbeat_age_s: u64,
    /// Null before the first check.
    pub last_check_ms: Option<i64>,
    /// The end of its newest round of checks; null before the first.
    pub last_round_ms: Option<i64>,
    /// How far the clock of the host is ahead of the hosts that answer the census, in seconds.
    /// Null while it is not known.
    pub clock_offset_s: Option<i64>,
    pub relays: CensusRelays,
}

/// The active relays that the census measures. `up`, `down` and `unknown` add up to all of them; they are of the time
/// of this answer, and null while the census is stopped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct CensusRelays {
    /// The active relays that answered the last rounds.
    pub up: Option<u32>,
    /// The active relays that could not be reached from this installation in the last rounds.
    pub down: Option<u32>,
    /// The active relays that no check has judged yet, or not for a long time, and those that refuse.
    pub unknown: Option<u32>,
    /// Of `unknown`, the relays that have refused this installation for 7 days.
    pub refusing: Option<u32>,
    /// The distinct addresses of all of them, outside the ranges of a CDN.
    pub addresses: Option<u32>,
    /// The addresses in the CDN ranges, counted apart.
    pub addresses_cdn: Option<u32>,
}

/// The status row of serve.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct ServeStatus {
    pub state: RoleState,
    /// The role runs the files of the install folder; null when it is stopped, late or stale: it is not compared.
    pub config_applied: Option<bool>,
    pub since_ms: i64,
    pub heartbeat_age_s: u64,
    /// The address of serve for this computer: the port that Compose publishes, else the one that serve listens on.
    pub listen: String,
    pub access_mode: AccessMode,
    /// The requests since the start of the role.
    pub requests: u64,
}

// docs/spec/api.md#access.
/// Who may read: `private` asks for a token on every request, `public` lets anyone read what is not for operators. A
/// closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AccessMode {
    Private,
    Public,
}

/// The status row of maintain: its next jobs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct MaintainStatus {
    pub state: RoleState,
    /// The role runs the files of the install folder; null when it is stopped, late or stale: it is not compared.
    pub config_applied: Option<bool>,
    pub since_ms: i64,
    pub heartbeat_age_s: u64,
    /// The next jobs, the first one first.
    pub next: Vec<NextJob>,
    // docs/spec/config.md#keep.
    /// The removal that `keep` has announced; null while none is announced.
    pub keep: Option<KeepNext>,
    /// The build of the text index; null while the search is off and was not stopped.
    pub text_index: Option<TextIndex>,
    /// Where the ranking stands; null with no `[rank] seeds`, and while maintain has not read the runs.
    pub rank: Option<RankStatus>,
    /// The heavy migration whose rewrite has not ended, of several the one with the lowest number; null when there is
    /// none.
    pub migration: Option<HeavyMigration>,
    /// The heavy jobs that give way, each with what it waits for; empty when none does.
    pub waiting: Vec<JobWait>,
    /// The run of the statistics that waits for free space; null when there is none.
    pub waits_for_space: Option<SpaceWait>,
    /// The statistics that are counted from the whole record now, beside the numbers before them; empty when none is.
    pub counting: Vec<CountOfAll>,
    /// The statistics tables whose last run failed, the oldest failure first, and those that wait behind one of them;
    /// empty when every one is made, null while maintain has not read them.
    pub failed: Option<Vec<FailedTable>>,
    /// `prune`: the daily statistics wait until a removal of whole months ends; null while nothing is known to hold them.
    pub statistics_held_by: Option<String>,
    /// What `bigbrotr refetch` asks again of the relays; null when none waits or runs and none has ended.
    pub refetch: Option<Refetches>,
}

// docs/spec/collect.md#refetch.
/// The refetches: the one that runs, the kinds behind it, and the last one that ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Refetches {
    /// The first one that is not done; null when there is none.
    pub open: Option<RefetchOpen>,
    /// The kinds that wait behind it, in the order in which they run.
    pub behind: Vec<u16>,
    /// The last one that ended by itself, not by a cancel; null before the first.
    pub ended: Option<RefetchEnded>,
}

/// A refetch that waits or runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RefetchOpen {
    /// The kind number.
    pub kind: u16,
    /// When its first step ran; null while it waits.
    pub started_ms: Option<i64>,
    /// The events below the level at its start; null while it waits.
    pub events: Option<u64>,
    /// Those of them that are done: a relay gave the event, those that hold it were asked for it in vain, or none of them
    /// could be asked for an hour.
    pub done: u64,
    /// Those with no known relay to ask, so far.
    pub no_holder: u64,
}

/// A refetch that ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RefetchEnded {
    /// The kind number.
    pub kind: u16,
    pub ended_ms: i64,
    /// The events below the level at its start.
    pub events: u64,
    /// The rows that got richer.
    pub raised: u64,
    /// The events that no relay gave: those that hold them were asked in vain, or none could be asked for an hour.
    pub not_served: u64,
    /// Those with no known relay to ask.
    pub no_holder: u64,
}

// docs/spec/flow.md#jobs-wait.
/// A heavy job that gives way, before its start or between two of its steps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct JobWait {
    /// Its name, as in `next`.
    pub job: String,
    /// `live`: the live lag was past three times its target, and is not back at it; else the name of the job that runs
    /// now.
    #[serde(rename = "for")]
    pub of: String,
}

// docs/spec/statistics.md#author-dist.
/// A run of the statistics that the disk has no room for: it did not start, and maintain tries it again each hour.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpaceWait {
    /// The statistics table; `statistics`: the daily ones, which go on past the history guard while they fit above the
    /// collection guard.
    pub table: String,
    /// The most space that the run takes on the disk.
    pub need_bytes: u64,
    /// The free space that was missing at the last try.
    pub missing_free_bytes: u64,
}

// docs/spec/statistics.md#counted.
/// A count of a statistic from the whole record, one month of `created_at` after the other.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CountOfAll {
    /// The statistics table.
    pub table: String,
    /// The months that it has.
    pub done: u64,
    /// The months that there are.
    pub months: u64,
}

// docs/spec/cli.md#migrate.
/// The rewrite of a heavy migration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HeavyMigration {
    /// `NNNN_<name>`, the name that `bigbrotr migrate --confirm` takes.
    pub name: String,
    /// Where the rewrite stands.
    pub state: HeavyState,
    /// The partitions of its tables that hold rows.
    pub partitions: u64,
    /// Those in the new form.
    pub partitions_done: u64,
    /// The size of all of them on disk.
    pub bytes: u64,
    /// The free space that the next partition still needs; null when there is room.
    pub missing_free_bytes: Option<u64>,
}

/// Where the rewrite stands. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum HeavyState {
    /// It asks for `bigbrotr migrate --confirm`.
    Waiting,
    Queued,
    Running,
    /// The engine refused a statement: the same command queues it again.
    Failed,
}

/// The month that `keep` removes next: `status` prints "keep removes 2025-06 in 23 h (keep = 18 months)".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KeepNext {
    /// The `created_at` month that goes, `YYYY-MM`.
    pub month: String,
    /// The time from which maintain removes it, 24 h after the announcement.
    pub at_ms: i64,
    /// The value of the key `keep` that chose it, as the file writes it: `18 months`, `390GB`.
    pub keep: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NextJob {
    /// The name of the job.
    pub job: String,
    /// When it starts, in Unix milliseconds.
    pub at_ms: i64,
}

// docs/spec/config.md#search-guard.
/// The build of the text index.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TextIndex {
    /// The word of `surfaces.search` of `bigbrotr.meta/1`.
    pub state: SearchSurface,
    /// The share built, 0 to 100.
    pub progress: u8,
    /// While the index is built, the newest months first: a search can read the events with a `created_at` from this time
    /// on, Unix seconds. Null before the first month is built, and with the whole index.
    pub from: Option<u64>,
    /// The kinds that the index holds, or will hold after its build, as closed runs: `[[0,1],[30023,30023]]`.
    pub kinds: KindRuns,
    pub stop: Option<TextIndexStop>,
}

/// Why maintain stopped the text index. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum StopReason {
    #[serde(rename = "memory")]
    Memory,
}

/// A write of the text index. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum IndexStep {
    #[serde(rename = "insert")]
    Insert,
    #[serde(rename = "merge")]
    Merge,
    /// The build over a partition that has no index yet.
    #[serde(rename = "build")]
    Build,
}

/// maintain took the index out because a write of it failed on memory; it stays out until the key goes off and on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TextIndexStop {
    pub reason: StopReason,
    /// The write that failed.
    pub step: IndexStep,
    /// The time of the failure.
    pub at_ms: i64,
}

// docs/spec/statistics.md#rank.
/// Where the ranking stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RankStatus {
    /// The word of `surfaces.rank` of `bigbrotr.meta/1`.
    pub state: RankSurface,
    /// The newest converged run that has its keys, which every surface shows; null when there is none.
    pub in_force: Option<u32>,
    /// The newest run, converged or not; null before the first.
    pub last: Option<RankRun>,
    /// The graph that did not fit in the memory bound, when no run came after it; else null.
    pub over: Option<RankOver>,
    /// With `computed_anew`, and with `failed` after it: from when the new run is due, in Unix milliseconds. Null while a
    /// statistics table that it reads is rebuilt, whose end is not known, and with every other state.
    pub due_ms: Option<i64>,
}

/// A run of `rank_runs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RankRun {
    pub run: u32,
    /// The cut of its graph: an insert day, `YYYY-MM-DD`.
    pub as_of: String,
    /// The passes that the run made over the graph.
    pub passes: u16,
    /// The run ended because the scores no longer moved, not at the limit of passes.
    pub converged: bool,
}

/// A graph over the memory bound of the ranking: nothing was computed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RankOver {
    /// Its cut: an insert day, `YYYY-MM-DD`.
    pub as_of: String,
    /// The keys of the graph.
    pub nodes: u64,
    /// The follows between them.
    pub edges: u64,
    /// The memory that the graph needs, 4 bytes an edge and 24 a node.
    pub need_bytes: u64,
    /// The memory that it may have: `memory` / 16.
    pub bound_bytes: u64,
}

// docs/spec/api.md#res-status.
/// Relay counts by what collect does with them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct CollectRelays {
    /// An open live subscription and an EOSE received.
    pub live: u32,
    /// No live socket for the memory or the per-address cap: read by the daily `req` revisit.
    pub beyond_live_budget: u32,
    // docs/spec/flow.md#live-cap.
    /// No live socket because of `transfer_per_month`: read by the revisits, each hour or each day.
    pub beyond_traffic: u32,
    /// No live connection by rule, until the next probe of the relay: it refuses what live asks.
    pub no_live: NoLiveRelays,
    /// The relays that collect connects to now.
    pub connecting: u32,
    /// Of `connecting`: the relays that wait for their first connection since collect started.
    pub first_dial: u32,
    /// About how many seconds until each of them has had it, at the pace of new connections; null when none waits.
    pub first_dial_s: Option<u32>,
    // docs/spec/collect.md#limits.
    /// The relays with no new connection left in the budget that the roles share: collect connects when the next one is
    /// back.
    pub spent: u32,
    /// The relays that collect asks again later, after a failed connection.
    pub backoff: u32,
    /// The host is paused after a refusal, in a run of refused rounds shorter than 7 days.
    pub paused: u32,
    /// The run of refused rounds is 7 days or more.
    pub refusing: u32,
    /// The relays that history asks.
    pub history: u32,
    /// Those of `history` with no time left to ask.
    pub history_done: u32,
    /// Those of `history` that are not done and had a session of history.
    pub history_begun: u32,
}

impl CollectRelays {
    /// Every relay that collect reads or tries to: each is in one of these states.
    pub fn collected(&self) -> u64 {
        [
            self.live,
            self.beyond_live_budget,
            self.beyond_traffic,
            self.no_live.all(),
            self.connecting,
            self.spent,
            self.backoff,
            self.paused,
            self.refusing,
        ]
        .into_iter()
        .map(u64::from)
        .sum()
    }

    /// How far the past is, of every collected relay: `0 of 698 relays done, 357 begun`. A relay that waits for its
    /// class is not asked yet, so only this total stays the same from the first minute on. `count` writes a number.
    pub fn history_words(&self, count: impl Fn(u64) -> String) -> String {
        if self.history == 0 {
            return "no relay is asked for its past so far".to_owned();
        }
        let (all, done) = (self.collected(), self.history_done.into());
        let relays = if all == 1 { "relay" } else { "relays" };
        let other = all.saturating_sub(self.history.into());
        let next = if self.history_done < self.history {
            format!(", {} begun", count(self.history_begun.into()))
        } else if other > 0 {
            format!(", {} not asked", count(other))
        } else {
            String::new()
        };
        format!("{} of {} {relays} done{next}", count(done), count(all))
    }
}

// docs/spec/collect.md#backoff, rule 8, and #class.
/// The relays that refuse what live asks, by what they refuse.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoLiveRelays {
    /// They let only a known key read.
    pub auth_required: u32,
    /// They closed the last live question with `blocked:`: one answer, and no rule of the relay.
    pub blocked: u32,
    /// They refuse a question for all events.
    pub broad_filters_refused: u32,
}

impl NoLiveRelays {
    pub fn all(self) -> u32 {
        let two = self.auth_required.saturating_add(self.blocked);
        two.saturating_add(self.broad_filters_refused)
    }
}

/// 1-minute averages, the share that the dedupe map answered since collect started, and the share of repeated bodies
/// since its chain started: a pause starts a new chain.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Ingest {
    /// The new events.
    pub events_per_s: f64,
    /// The events received: one event counts once per relay that sent it.
    pub received_per_s: f64,
    /// The share of the received events of known ids that the dedupe map answered.
    pub dedupe_hit_share: f64,
    /// Bodies already written that the dedupe map did not recognize.
    pub repeated_bodies_share: f64,
}

// docs/spec/flow.md#governor.
/// The inputs and the output of the governor tick.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct Governor {
    /// Null when the history cap is 0.
    pub credit_share: Option<f64>,
    /// Null when the last governor tick could not read the engine, as `merge_pool_share`.
    pub parts_max: Option<u32>,
    /// The part of the merge threads of ClickHouse that work, 0 to 1.
    pub merge_pool_share: Option<f64>,
    /// The ids that wait for their body: those of the open NIP-77 lists, and those that a refetch asks again.
    pub wanted: u64,
    // docs/spec/flow.md#status.
    /// The inserts that the engine delayed in the last governor tick. Null when that tick did not measure them: the
    /// first tick of a governor, or a tick that could not read the counter.
    pub delayed_inserts: Option<u64>,
}

/// Seconds per stage, each its own p95; `live_p95_s` is measured end to end, so the stages do not add up to it. A
/// stage with no sample is null.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct Lag {
    /// The seconds from the receipt of an event to its admission.
    #[schemars(title = "Admission")]
    pub admit_s: Option<f64>,
    /// The seconds that an epoch of live events is open.
    #[schemars(title = "Epoch")]
    pub epoch_s: Option<f64>,
    /// The seconds of the write of an epoch of live events: the p95 of the last ones, or the time that the one in
    /// flight has taken when that is longer and above 5 s.
    #[schemars(title = "Write")]
    pub chain_s: Option<f64>,
    /// The seconds until the lookup tables hold an epoch.
    #[schemars(title = "Lookup tables")]
    pub derived_s: Option<f64>,
    /// The seconds from the receipt of a live event to its acknowledged write, and at least the time of a write above
    /// 5 s that has not ended.
    #[schemars(title = "Live lag, p95")]
    pub live_p95_s: Option<f64>,
}

// docs/spec/flow.md#disk.
/// The data folder's file system and the thresholds of `disk_free_min`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct Disk {
    /// The ClickHouse tables, record and derived.
    pub used_bytes: u64,
    pub free_bytes: u64,
    /// The size of the file system.
    pub volume_bytes: u64,
    /// The engine refusal: `disk_free_min` × 1.
    pub refuse_bytes: u64,
    /// Below it every live subscription closes: × 4/3.
    pub collection_guard_bytes: u64,
    /// Below it history stops: × 5/3.
    pub history_guard_bytes: u64,
    /// At the growth of the last 7 days; null while the growth is not known, and while the tables do not grow.
    pub days_to_history_guard: Option<u32>,
}

/// The limit of each service, and the cgroup reading of collect: no role reads the cgroup of an engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Memory {
    /// The memory of the role `collect`.
    pub collect: MemoryUse,
    /// The memory of ClickHouse.
    pub clickhouse: MemoryLimit,
    /// The memory of PostgreSQL.
    pub postgres: MemoryLimit,
}

// docs/spec/config.md#shares.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemoryLimit {
    /// The share of `memory` of the service.
    pub limit_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct MemoryUse {
    /// Null while the service gave no reading.
    pub used_bytes: Option<u64>,
    // docs/spec/config.md#shares.
    /// The share of `memory` of the service.
    pub limit_bytes: u64,
}

// docs/spec/deploy.md#backup-verify.
/// The backup target, the last good backup and the `backup verify` cycle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BackupStatus {
    /// The target kind, `s3` or `file`; null when no target is set.
    pub target: Option<String>,
    /// The end of the last backup that is complete, in Unix milliseconds; null before the first.
    #[schemars(title = "Last good backup")]
    pub last_ok_ms: Option<i64>,
    /// The daily proof of the newest backup.
    pub verify: VerifyCycle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VerifyCycle {
    /// The partitions of the newest backup that this cycle proved.
    pub cycle_done: u32,
    /// The partitions of the newest backup.
    pub cycle_total: u32,
    /// The newest failed proof, in Unix milliseconds; null with none.
    pub last_failure_ms: Option<i64>,
    /// The start of the last proven backup: every partition and PostgreSQL file of the newest one was proven on it or on
    /// a later one. Null while a partition has no passed proof.
    pub last_proven_ms: Option<i64>,
    /// The partitions of the newest backup with no passed proof.
    pub unproven: u32,
}

// docs/spec/deploy.md#monitoring.
/// One alert target, `notify_url` or `heartbeat_url`: whether its secret file exists and the last delivery; the URL is
/// never printed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Delivery {
    /// The target is set.
    pub on: bool,
    /// The last delivery that went through, in Unix milliseconds; null before the first.
    pub last_sent_ms: Option<i64>,
    /// What the last delivery that failed said; null when the last one went through.
    pub last_error: Option<String>,
}

// docs/spec/flow.md#alerts.
/// One firing alert or warning.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Alert {
    /// The name of the alert.
    pub name: String,
    pub severity: AlertSeverity,
    pub since_ms: i64,
    /// What was measured, for people.
    pub value: String,
    pub fix: Vec<String>,
    /// The page about the alert.
    pub doc: String,
}

// docs/spec/flow.md#alerts.
/// How bad it is: a firing `critical` alert makes the verdict `fail`. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AlertSeverity {
    Critical,
    Warn,
}

/// One alert that ended in the last 24 hours.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EndedAlert {
    /// The name of the alert.
    pub name: String,
    pub severity: AlertSeverity,
    /// The time from which it fired, in Unix milliseconds.
    pub since_ms: i64,
    pub ended_ms: i64,
}
