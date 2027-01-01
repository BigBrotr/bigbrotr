//! What the settings are and what they become on this machine: `bigbrotr settings`, and the part of it that `init`,
//! `apply` and `GET /v1/config` say too.

use std::collections::BTreeMap;
use std::path::Path;

use bigbrotr_core::Kind;
use bigbrotr_core::doc::every_key_required;
use bigbrotr_core::service::Service;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_query::config::{
    CollectPlan, DiskPlan, KeyValue, Loaded, MemoryPart, MemorySplit, Threshold,
};
use bigbrotr_serve::settings::Access;
use bigbrotr_store::disk::{self, DiskFreeMin};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

use super::fit::{Fit, Layout, PARTS, Split};
use super::forecast::Forecast;
use super::seeds::Seeds;
use super::table::{Row, TABLES};
use super::value::{Auto, Relays};
use super::{APPLY, File, Finding, NO_SEEDS, Settings, fit, row, rows, size};
use crate::cli::{Failure, Global, Out, Style};
use crate::install::secrets::IDENTITY;
use crate::render::form::{about_bytes, range, size as bytes, thousands};
use crate::render::mark::Mark;
use crate::render::screen::Screen;

/// The column of a value after its name.
const AT: usize = 16;

#[derive(clap::Args, Debug, Default)]
pub(crate) struct SettingsArgs {
    /// A setting, as events or keep.events, or a table, as keep: explains it; default: yours, and what they become
    #[arg(value_name = "NAME")]
    name: Option<String>,
    /// Explain every setting, also those that few people need
    #[arg(long, conflicts_with = "name")]
    all: bool,
    /// How these kinds are stored, and the line of kinds in [keep] that says so; as 4,30023
    #[arg(long, value_name = "KIND", value_delimiter = ',', conflicts_with_all = ["name", "all"])]
    kinds: Vec<u16>,
}

/// `bigbrotr.settings/1`: the settings of the file, and what they become on this machine.
#[derive(Debug, Serialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub(crate) struct SettingsDoc {
    format: Format,
    ok: bool,
    /// The file; `null`: there is none, and every setting has its default.
    file: Option<String>,
    settings: Vec<SettingDoc>,
    /// Those of `--kinds`.
    kinds: Vec<KindDoc>,
    errors: Vec<FindingDoc>,
    warnings: Vec<FindingDoc>,
    /// `null` with an error.
    plan: Option<Plan>,
}

#[derive(Debug, Serialize, JsonSchema)]
enum Format {
    #[serde(rename = "bigbrotr.settings/1")]
    V1,
}

/// One setting.
#[derive(Debug, Serialize, JsonSchema)]
#[schemars(transform = every_key_required)]
struct SettingDoc {
    /// `keep.events`.
    name: String,
    /// As `bigbrotr.toml` has it, but a secret path of a relay.
    value: Value,
    default: Value,
    /// Its line in the file; `null`: the file does not set it.
    line: Option<usize>,
    /// What a person can write.
    takes: String,
    help: String,
    /// The services that start again after a change of it; empty for one that only changes what `apply` makes.
    services: Vec<&'static str>,
    /// Few people need it.
    rare: bool,
}

/// How a kind is stored.
#[derive(Debug, Serialize, JsonSchema)]
#[schemars(transform = every_key_required)]
struct KindDoc {
    kind: u16,
    /// Empty: the kind registry of this version does not have it.
    name: &'static str,
    /// `whole`, `without text` or `not kept`.
    stored: &'static str,
    /// The line of `kinds` in `[keep]` that says so: a kind, a range, a group, or `others`; `ephemeral`: no line names
    /// this ephemeral kind.
    line: String,
}

/// An error or a warning of the file.
#[derive(Debug, Serialize, JsonSchema)]
#[schemars(transform = every_key_required)]
struct FindingDoc {
    /// Empty for one of the whole file.
    name: String,
    line: Option<usize>,
    message: String,
}

/// What the settings become on this machine.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub(crate) struct Plan {
    /// The memory of this machine; `null` when it cannot be read.
    machine_bytes: Option<u64>,
    memory: MemorySplit,
    /// The cores that its services may use, and those of the machine.
    cores: u64,
    machine_cores: u64,
    collect: CollectPlan,
    /// Free on the disk of the data; `null` when it is not seen from here.
    pub(crate) free_bytes: Option<u64>,
    /// What the relays bring; `null` before they are read, when the list of known relays does not have them.
    forecast: Option<ForecastDoc>,
    /// Everyone can read; `false`: only who has a token.
    is_public: bool,
    /// The address for other people; `null`: none, it answers on this computer alone.
    url: Option<String>,
    sends: Vec<Sent>,
}

/// Something that goes out with the name of this installation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
struct Sent {
    what: &'static str,
    to: String,
    /// The file of `secrets/` with the key that signs it.
    key: String,
}

/// What goes out with the name of this installation: each only when a setting turns it on.
fn sends(settings: &Settings) -> Vec<Sent> {
    let to = |relays: &[RelayUrl]| match relays.len() {
        0 => "its own relay".to_owned(),
        1 => "its own relay and one other".to_owned(),
        n => format!("its own relay and {n} others"),
    };
    let (monitor, rank) = (&settings.monitor, &settings.rank);
    let of_monitor = monitor
        .key_file
        .0
        .as_deref()
        .and_then(|path| path.rsplit('/').next());
    let all = [
        (
            settings.collect.log_in,
            "a login",
            "each relay that asks for one".to_owned(),
            IDENTITY,
        ),
        (
            monitor.publish,
            "what it sees of the relays (NIP-66)",
            to(&monitor.publish_to),
            of_monitor.unwrap_or(IDENTITY),
        ),
        (
            rank.publish,
            "the ranking (NIP-85)",
            to(&rank.publish_to),
            "nip85_key",
        ),
        (
            settings.census.write_probe,
            "a test event",
            "each relay, once a day".to_owned(),
            "probe_key",
        ),
    ];
    let on = all.into_iter().filter(|(is_on, ..)| *is_on);
    on.map(|(_, what, to, key)| Sent {
        what,
        to,
        key: key.to_owned(),
    })
    .collect()
}

/// What the settings take of the disk and of the connection: estimates.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(transform = every_key_required)]
struct ForecastDoc {
    /// What a month of new events adds to the disk.
    month_bytes: u64,
    /// What the past takes on the disk, once.
    history_bytes: u64,
    /// The part of the search in `month_bytes` and in `history_bytes`.
    search_month_bytes: u64,
    search_history_bytes: u64,
    /// The size at which the record stays; `null`: it grows.
    most_bytes: Option<u64>,
    /// Below this free room the reading of the past stops.
    stops_below_bytes: u64,
    /// The months until then; `null`: the past does not fit, or the disk is not seen from here.
    months: Option<u64>,
    /// The download of the past, at most; `null`: nothing of it is read, or the list of relays does not say.
    download_bytes: Option<[u64; 2]>,
    download_days: Option<[u64; 2]>,
    /// What the place of the copies must hold; `null` with no copy.
    backup_bytes: Option<u64>,
}

/// `text`, a value as the file has it, as JSON.
fn json(text: &str) -> Value {
    let read = toml::from_str::<BTreeMap<String, Value>>(&format!("x = {text}"));
    read.ok()
        .and_then(|mut read| read.remove("x"))
        .unwrap_or_default()
}

/// The settings as the services have them, for everyone who may read `GET /v1/config`.
pub(crate) fn loaded(settings: &Settings, fit: &Fit) -> Loaded {
    let value = |row: &Row| KeyValue {
        key: row.path(),
        value: json(&(row.shown)(settings)),
        default: json(&row.default()),
        help: row.short(),
    };
    let window = settings.keep.window(crate::date::today());
    Loaded {
        values: rows().map(value).collect(),
        memory: memory(fit),
        collect: fit.seeds_date.is_some().then(|| collect(settings, fit)),
        disk: disk_plan(settings.machine.disk_free),
        history_from: window.to_string(),
    }
}

fn memory(fit: &Fit) -> MemorySplit {
    let of = |service: Service| MemoryPart {
        service: service.name().to_owned(),
        bytes: fit.split.part(service),
        why: why(service, &fit.layout, &fit.split),
    };
    let tor = MemoryPart {
        service: "tor".to_owned(),
        bytes: fit.split.tor,
        why: "the way to .onion relays".to_owned(),
    };
    let parts = PARTS.into_iter().map(of).chain([tor]);
    MemorySplit {
        memory_bytes: fit.memory,
        parts: parts.filter(|part| part.bytes > 0).collect(),
        rank_bytes: fit.split.rank,
    }
}

/// What the part of `service` is for.
fn why(service: Service, layout: &Layout, split: &Split) -> String {
    let (what, ranking) = match service {
        Service::Clickhouse => ("the record, and every read of it", 0),
        Service::Collect => ("the relays that it reads at one time", 0),
        Service::Postgres => ("how far each relay was read", 0),
        Service::Serve => ("the pages, the API and the relay", split.graph),
        Service::Census => ("the checks of the relays", 0),
        _ => ("the daily work", split.rank),
    };
    let ranking = match ranking {
        _ if !layout.ranks => String::new(),
        0 => String::new(),
        part => format!(", {} of it for the ranking", bytes(part)),
    };
    let set = if layout.is_set(service) {
        ", as you set it"
    } else {
        ""
    };
    format!("{what}{ranking}{set}")
}

fn collect(settings: &Settings, fit: &Fit) -> CollectPlan {
    CollectPlan {
        discovered: settings.collect.relays == Relays::Discovered,
        relays: fit.load.relays,
        need_bytes: fit.need(),
        seeds_date: fit.seeds_date.clone(),
        live: fit.collect.live,
        history_pool: fit.collect.history_pool,
        live_month_bytes: fit.load.live_month(),
        live_relays: fit.live_relays,
    }
}

/// The thresholds of `disk_free` before the first month is stored.
fn disk_plan(min: DiskFreeMin) -> DiskPlan {
    #[allow(clippy::as_conversions)] // at most 10,000 basis points: exact in f64
    let percent = |basis_points: u64| Threshold::Percent(basis_points as f64 / 100.0);
    let (value, unit): (u64, fn(u64) -> Threshold) = match min {
        DiskFreeMin::Percent(p) => (u64::from(p) * 100, percent),
        DiskFreeMin::Bytes(b) | DiskFreeMin::Refusal(b) => (b, Threshold::Bytes),
        DiskFreeMin::Auto => (disk::AUTO_FLOOR, Threshold::Bytes),
    };
    let at = disk::thresholds(value);
    DiskPlan {
        refuse: unit(at.refuse),
        collection_stop: unit(at.collection),
        history_stop: unit(at.history),
        alert: unit(at.alert),
    }
}

/// What a machine has.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Machine {
    pub(crate) memory: Option<u64>,
    pub(crate) cores: u64,
    /// Free on the disk of the data.
    pub(crate) free: Option<u64>,
}

impl Machine {
    pub(crate) fn here(data: &str) -> Machine {
        Machine {
            memory: crate::machine::memory(Path::new("/")).map(|memory| memory.total),
            cores: crate::machine::cores(),
            free: crate::machine::disk(Path::new(data)).map(|disk| disk.free),
        }
    }
}

impl Plan {
    /// `Err`: why these settings cannot run on `machine`.
    pub(crate) fn of(
        settings: &Settings,
        seeds: &Seeds,
        machine: Machine,
    ) -> Result<(Plan, Fit), String> {
        if !seeds.is_known() && settings.collect.relays == Relays::Discovered {
            return Err(NO_SEEDS.to_owned());
        }
        let here = machine.memory.unwrap_or(u64::MAX / 4);
        let memory_bytes = match settings.machine.memory {
            Auto::Auto => fit::auto_memory(settings, here, seeds).map_err(|least| {
                format!(
                    "these settings need {} of memory for BigBrotr, which is at most three quarters of a machine, and \
                     this one has {}",
                    size::text(least),
                    bytes(here)
                )
            })?,
            Auto::Is(set) if set.0 > here => {
                return Err(format!(
                    "memory in [machine] is {}, and this machine has {}",
                    size::text(set.0),
                    bytes(here)
                ));
            }
            Auto::Is(set) => set.0,
        };
        let cores = fit::cores(settings, machine.cores);
        if cores > machine.cores {
            let has = machine.cores;
            return Err(format!(
                "cores in [machine] is {cores}, and this machine has {has}"
            ));
        }
        let fit = Fit::of(settings, memory_bytes, seeds);
        let forecast = Forecast::of(settings, &fit.load, seeds, crate::date::today());
        let plan = Plan {
            machine_bytes: machine.memory,
            memory: memory(&fit),
            cores,
            machine_cores: machine.cores,
            collect: collect(settings, &fit),
            free_bytes: machine.free,
            is_public: settings.serve.access == Access::Public,
            url: settings.serve.url.text().map(str::to_owned),
            sends: sends(settings),
            forecast: forecast.map(|f| ForecastDoc {
                month_bytes: f.month,
                history_bytes: f.history,
                search_month_bytes: f.search_month,
                search_history_bytes: f.search_history,
                most_bytes: f.most,
                stops_below_bytes: f.guard,
                months: machine.free.and_then(|free| f.months(free)),
                download_bytes: f.download.as_ref().and_then(|d| d.bytes),
                download_days: f.download.as_ref().map(|d| d.days),
                backup_bytes: (settings.backup.to.0.is_some()).then(|| f.backup()),
            }),
        };
        Ok((plan, fit))
    }

    /// What a person reads of it, a line for each thing.
    pub(crate) fn say(&self, screen: &mut Screen<'_>) {
        let memory = &self.memory;
        let of = self
            .machine_bytes
            .map(|here| format!("{} of {}", bytes(memory.memory_bytes), bytes(here)));
        let parts = memory.parts.iter();
        let parts = parts.map(|part| format!("{} {}", part.service, bytes(part.bytes)));
        let whole = of.unwrap_or_else(|| bytes(memory.memory_bytes));
        screen.row("memory", &[vec![whole], parts.collect()]);
        screen.row(
            "processor",
            &[vec![format!(
                "{} of {} cores",
                self.cores, self.machine_cores
            )]],
        );

        let collect = &self.collect;
        if collect.relays > 0 {
            let known = thousands(collect.relays);
            let who = match collect.discovered {
                true => format!("{known} known ones to start, and those that it finds"),
                false => format!("the {known} of your list"),
            };
            let most = collect.live_relays.unwrap_or(collect.relays);
            let live = match collect.live {
                live if live >= collect.relays => "new events from all of them at once".to_owned(),
                live if live >= most => format!(
                    "new events from {} at once, as transfer_per_month allows; the others are asked each day",
                    thousands(live)
                ),
                live => format!(
                    "new events from {} at once, the others are asked each day; with {} of memory from all of them",
                    thousands(live),
                    bytes(collect.need_bytes)
                ),
            };
            screen.row("relays", &[vec![who], vec![live]]);
        }
        self.say_disk(screen);
        let readers = match (self.is_public, &self.url) {
            (false, None) => {
                "only who has a login link or a token, on this computer alone".to_owned()
            }
            (false, Some(url)) => format!("only who has a login link or a token, also at {url}"),
            (true, None) => "everyone, on this computer alone".to_owned(),
            (true, Some(url)) => format!(
                "everyone, at {url}: every event as it is stored, also one that its author deleted"
            ),
        };
        screen.row("who reads", &[vec![readers]]);
        let sent = self.sends.iter();
        let sent: Vec<Vec<String>> = sent
            .map(|sent| {
                vec![format!(
                    "{} to {}, signed with secrets/{}",
                    sent.what, sent.to, sent.key
                )]
            })
            .collect();
        match sent.is_empty() {
            true => screen.row("publishes", &[vec!["nothing".to_owned()]]),
            false => screen.row("publishes", &sent),
        }
    }

    fn say_disk(&self, screen: &mut Screen<'_>) {
        let free = self.free_bytes.map(|free| format!("{} free", bytes(free)));
        let Some(f) = &self.forecast else {
            let why = match self.collect.relays {
                0 => "no event is kept, so it grows by the checks of relays alone",
                _ => "how much these relays bring is known after the first day",
            };
            let facts = free.into_iter().chain([why.to_owned()]);
            screen.row("disk", &[facts.collect()]);
            return;
        };
        let month = format!("about {} a month", about_bytes(f.month_bytes));
        let with = |search: u64| match search {
            0 => None,
            search => Some(format!("{} of it is the search", about_bytes(search))),
        };
        let month = [month].into_iter().chain(with(f.search_month_bytes));
        screen.row("new events", &[month.collect()]);
        if let Some([low, high]) = f.download_days {
            let days = range(low.to_string(), high.to_string());
            let once = format!(
                "about {} once, in {days} days",
                about_bytes(f.history_bytes)
            );
            let past = [once].into_iter().chain(with(f.search_history_bytes));
            let load = f.download_bytes.map(|[low, high]| {
                let most = range(about_bytes(low), about_bytes(high));
                vec![format!("at most {most} to download for it")]
            });
            let lines: Vec<Vec<String>> = [past.collect()].into_iter().chain(load).collect();
            screen.row("the past", &lines);
        }
        let lasts = match (f.months, self.free_bytes) {
            (_, None) => None,
            (Some(u64::MAX), _) => Some("enough for what you keep".to_owned()),
            (Some(months), _) if months >= 24 => {
                Some(format!("enough for about {} years", months / 12))
            }
            (Some(months), _) => Some(format!("enough for about {months} months")),
            (None, _) => Some("too small for all that; set events in [keep]".to_owned()),
        };
        screen.row("disk", &[free.into_iter().chain(lasts).collect()]);
        if let Some(copy) = f.backup_bytes {
            screen.row(
                "backup",
                &[vec![format!("about {} at its place", about_bytes(copy))]],
            );
        }
    }
}

/// The settings named `name`: one, or those of a table.
fn named(name: &str) -> Result<Vec<&'static Row>, Failure> {
    if let Some(row) = row(name) {
        return Ok(vec![row]);
    }
    let plain = name.trim_matches(['[', ']']);
    if let Some(table) = TABLES.iter().find(|table| table.name == plain) {
        return Ok(table.rows.iter().collect());
    }
    let of_name: Vec<_> = rows().filter(|row| row.name == name).collect();
    if !of_name.is_empty() {
        return Ok(of_name);
    }
    let names = rows()
        .map(|row| row.name)
        .chain(TABLES.iter().map(|table| table.name));
    let fix = match bigbrotr_core::near::near(name, names) {
        Some(meant) => format!("bigbrotr settings {meant}"),
        None => "bigbrotr settings --all".to_owned(),
    };
    Err(Failure::usage(
        format!("there is no setting {name}"),
        String::new(),
        vec![fix],
    ))
}

/// `bigbrotr settings`.
pub(crate) fn command(args: &SettingsArgs, global: &Global, out: &Out) -> Result<u8, Failure> {
    let (explained, whole) = match &args.name {
        Some(name) => (named(name)?, false),
        None if !args.kinds.is_empty() => (named("keep.kinds")?, false),
        None => (rows().collect(), true),
    };
    let file = File::read(&global.own());
    let has_errors = !file.errors.is_empty() && !file.is_missing;
    let mut errors: Vec<Finding> = if file.is_missing {
        Vec::new()
    } else {
        file.errors.clone()
    };
    let mut plan = None;
    if whole && !has_errors {
        let machine = Machine::here(&file.settings.machine.data.0);
        let read = Seeds::load().and_then(|seeds| Plan::of(&file.settings, &seeds, machine));
        match read {
            Ok((read, _)) => plan = Some(read),
            Err(message) => errors.push(Finding {
                key: String::new(),
                line: None,
                message,
            }),
        }
    }
    let finding = |finding: &Finding| FindingDoc {
        name: finding.key.clone(),
        line: finding.line,
        message: finding.message.clone(),
    };
    let doc = SettingsDoc {
        format: Format::V1,
        ok: errors.is_empty(),
        file: (!file.is_missing).then(|| file.path.display().to_string()),
        settings: explained.iter().map(|row| setting(row, &file)).collect(),
        kinds: args
            .kinds
            .iter()
            .map(|kind| of_kind(*kind, &file))
            .collect(),
        errors: errors.iter().map(finding).collect(),
        warnings: file.warnings.iter().map(finding).collect(),
        plan,
    };
    let code = out.document(&doc, |style| match whole && !args.all {
        _ if !doc.kinds.is_empty() => of_kinds(&doc, &errors, style),
        true => yours(&doc, &errors, &file.warnings, style),
        false => explain(&doc, &errors, style),
    });
    Ok(if doc.ok { code } else { 2 })
}

fn of_kind(kind: u16, file: &File) -> KindDoc {
    let kind = Kind(kind);
    let (stored, line) = file.settings.keep.kinds.stored(kind);
    KindDoc {
        kind: kind.0,
        name: kind.name(),
        stored,
        line,
    }
}

fn setting(row: &Row, file: &File) -> SettingDoc {
    SettingDoc {
        name: row.path(),
        value: json(&(row.shown)(&file.settings)),
        default: json(&row.default()),
        line: file.lines.get(&row.path()).copied(),
        takes: (row.takes)(),
        help: row.about(),
        services: row.readers.iter().map(|service| service.name()).collect(),
        rare: row.is_rare,
    }
}

/// The first screen: what the person set, what it becomes here, and what is wrong.
fn yours(doc: &SettingsDoc, errors: &[Finding], warnings: &[Finding], style: &Style) -> String {
    let mut screen = Screen::new(style, AT);
    let set: Vec<&SettingDoc> = doc.settings.iter().filter(|s| s.line.is_some()).collect();
    let file = doc.file.as_deref();
    let first = match (file, errors.len(), set.len()) {
        (_, 1, _) => "one error: nothing runs with this file before it is right".to_owned(),
        (_, 2.., _) => format!(
            "{} errors: nothing runs with this file before they are right",
            errors.len()
        ),
        (None, ..) => {
            "there is no bigbrotr.toml here, so this is what the defaults give".to_owned()
        }
        (_, _, 0) => "every setting is at its default".to_owned(),
        (_, _, 1) => "one setting is yours, the others are at their default".to_owned(),
        (_, _, n) => format!("{n} settings are yours, the others are at their default"),
    };
    screen.done(errors.is_empty(), &first);
    say_findings(&mut screen, errors, warnings);
    if !set.is_empty() {
        screen.gap();
        for one in set {
            screen.whole(&one.name, &toml_text(&one.value));
        }
    }
    if let Some(plan) = &doc.plan {
        screen.gap();
        plan.say(&mut screen);
    }
    screen.gap();
    screen.row("explain one", &[vec!["bigbrotr settings keep".to_owned()]]);
    screen.row("explain all", &[vec!["bigbrotr settings --all".to_owned()]]);
    if errors.is_empty() {
        screen.row("use a change", &[vec![APPLY.to_owned()]]);
    }
    screen.end()
}

/// The errors, then the warnings, each with its mark.
pub(crate) fn say_findings(screen: &mut Screen<'_>, errors: &[Finding], warnings: &[Finding]) {
    if errors.len() + warnings.len() > 0 {
        screen.gap();
    }
    for (mark, list) in [(Mark::Refused, errors), (Mark::Attention, warnings)] {
        for finding in list {
            screen.marked(mark, &finding.to_string());
        }
    }
}

/// `value` as the file has it.
fn toml_text(value: &Value) -> String {
    match value {
        Value::Array(list) => {
            let list: Vec<String> = list.iter().map(toml_text).collect();
            format!("[{}]", list.join(", "))
        }
        Value::Object(table) if table.is_empty() => "{}".to_owned(),
        Value::Object(table) => {
            let is_bare = |key: &str| key.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
            let name = |key: &str| match is_bare(key) {
                true => key.to_owned(),
                false => super::value::quoted(key),
            };
            let entry =
                |(key, value): (&String, &Value)| format!("{} = {}", name(key), toml_text(value));
            let list: Vec<String> = table.iter().map(entry).collect();
            format!("{{ {} }}", list.join(", "))
        }
        other => other.to_string(),
    }
}

/// `--kinds`.
fn of_kinds(doc: &SettingsDoc, errors: &[Finding], style: &Style) -> String {
    let mut screen = Screen::new(style, AT);
    for one in &doc.kinds {
        let by = match &*one.line {
            "ephemeral" => "an ephemeral kind, and no line names it".to_owned(),
            line => format!("by {line}"),
        };
        let facts = [one.stored, &by, one.name].map(str::to_owned);
        let facts = facts.into_iter().filter(|fact| !fact.is_empty()).collect();
        screen.row(&one.kind.to_string(), &[facts]);
    }
    say_findings(&mut screen, errors, &[]);
    screen.end()
}

/// Each setting with its help.
fn explain(doc: &SettingsDoc, errors: &[Finding], style: &Style) -> String {
    let mut screen = Screen::new(style, AT);
    let mut table = "";
    for (n, one) in doc.settings.iter().enumerate() {
        let (of, name) = one.name.rsplit_once('.').unwrap_or_default();
        if n > 0 {
            screen.gap();
        }
        if of != table && doc.settings.len() > 1 {
            table = of;
            let about = TABLES.iter().find(|table| table.name == of);
            screen.name(
                &format!("[{of}]"),
                &[about.map_or(String::new(), |t| t.about.to_owned())],
            );
            screen.gap();
        }
        screen.line(&format!("{name} = {}", toml_text(&one.value)));
        for part in one.help.split("\n\n") {
            screen.text("  ", part);
        }
        screen.whole("  it takes", &one.takes);
        if one.value != one.default {
            screen.whole("  default", &toml_text(&one.default));
        }
    }
    say_findings(&mut screen, errors, &[]);
    if let Some(one) = doc.settings.first().filter(|_| doc.settings.len() == 1) {
        let (table, _) = one.name.rsplit_once('.').unwrap_or_default();
        screen.gap();
        screen.text(
            "",
            &format!("It stands in [{table}] of bigbrotr.toml. Then run: {APPLY}"),
        );
    }
    screen.end()
}

/// The settings that differ, with the old and the new value as they are shown.
pub(crate) fn changes(old: &Settings, new: &Settings) -> Vec<(&'static Row, String, String)> {
    let other = rows().filter(|row| (row.write)(old) != (row.write)(new));
    other
        .map(|row| (row, (row.shown)(old), (row.shown)(new)))
        .collect()
}
