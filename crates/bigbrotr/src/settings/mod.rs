//! `bigbrotr.toml`: every setting of an installation. `table` has each one once; here the file is read, the settings are
//! checked against each other, and a role gets what it starts from.

pub(crate) mod events;
pub(crate) mod fit;
pub(crate) mod forecast;
pub(crate) mod kinds;
pub(crate) mod live_cap;
pub(crate) mod seeds;
pub(crate) mod show;
pub(crate) mod size;
pub(crate) mod table;
#[cfg(test)]
pub(crate) mod tests;
pub(crate) mod value;
pub(crate) mod write;

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use bigbrotr_core::doc::{SetupGap, Source};
use bigbrotr_core::near::near;
use bigbrotr_core::nip19::{Input, decode};
use bigbrotr_core::service::Service;
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_core::{KindPolicy, sign};
use bigbrotr_net::dial::Guard;
use bigbrotr_net::socks::Proxy;
use bigbrotr_query::status::Limits;
use bigbrotr_serve::settings::{Access, Surface};
use bigbrotr_store::lookup;
use toml::de::{DeTable, DeValue};

use crate::cli::{Failure, Global, Out};
use crate::key::{IDENTITY_NPUB, KeyFile, Keys, Need, Needs};
use fit::{Fit, Layout};
use kinds::SearchKinds;
use seeds::Seeds;
pub(crate) use table::Settings;
use table::{Row, TABLES, Table};
use value::{Item, Relays, Target, Wrong, shown};

/// What makes the files of an installation from its settings, and the variable with the hash that it gives a service.
pub(crate) use bigbrotr_store::ops::APPLY;
pub(crate) const APPLIED: &str = "BIGBROTR_APPLIED";
/// The memory that `apply` worked out, for every role.
pub(crate) const MEMORY: &str = "BIGBROTR_MEMORY";

/// Something about a setting that a person must know.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Finding {
    /// `collect.relays`; empty when it is about the whole file.
    pub(crate) key: String,
    /// The line of the file; `None`: the file does not set it.
    pub(crate) line: Option<usize>,
    pub(crate) message: String,
}

impl std::fmt::Display for Finding {
    /// `line 12, relays in [collect]: why; what to write`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(line) = self.line {
            write!(f, "line {line}, ")?;
        }
        if let Some((table, name)) = self.key.rsplit_once('.') {
            write!(f, "{name} in [{table}]: ")?;
        }
        f.write_str(&self.message)
    }
}

pub(crate) fn defaults() -> &'static Settings {
    static DEFAULTS: LazyLock<Settings> = LazyLock::new(Settings::default);
    &DEFAULTS
}

/// Every setting, in the order of the file.
pub(crate) fn rows() -> impl Iterator<Item = &'static Row> {
    TABLES.iter().flat_map(|table| table.rows)
}

/// The setting `path`, as `collect.relays`.
pub(crate) fn row(path: &str) -> Option<&'static Row> {
    rows().find(|row| row.path() == path)
}

/// A file that was read and checked.
#[derive(Clone, Debug)]
pub(crate) struct File {
    pub(crate) path: PathBuf,
    pub(crate) text: String,
    /// What the file sets; a setting with an error has its default.
    pub(crate) settings: Settings,
    pub(crate) errors: Vec<Finding>,
    pub(crate) warnings: Vec<Finding>,
    /// There is no file: `errors` says so, and `settings` are the defaults.
    pub(crate) is_missing: bool,
    /// The line of each setting that the file sets.
    lines: BTreeMap<String, usize>,
}

impl File {
    pub(crate) fn read(path: &Path) -> File {
        let (text, problem, is_missing) = match std::fs::read_to_string(path) {
            Ok(text) => (text, None, false),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let why = format!("there is no file {}", path.display());
                (String::new(), Some(why), true)
            }
            Err(e) => {
                let why = format!("{} cannot be read: {e}", path.display());
                (String::new(), Some(why), false)
            }
        };
        let mut file = File::parse(path, text);
        if let Some(why) = problem {
            file.error("", None, why);
        }
        File { is_missing, ..file }
    }

    pub(crate) fn parse(path: &Path, text: String) -> File {
        let mut file = File {
            path: path.to_owned(),
            text: text.clone(),
            settings: Settings::default(),
            errors: Vec::new(),
            warnings: Vec::new(),
            is_missing: false,
            lines: BTreeMap::new(),
        };
        match DeTable::parse(&text) {
            Ok(table) => {
                file.table("", table.get_ref());
                file.across();
            }
            Err(e) => {
                let line = e.span().map(|span| file.line(span.start));
                let name = e.span().and_then(|span| text.get(span)).unwrap_or_default();
                // Its `Display` would show the line, and any other word of it can hold a secret.
                let why = match e.message() {
                    "duplicate key" if rows().any(|row| row.table == name) => {
                        format!("[{name}] stands twice: put all its lines below the first one")
                    }
                    "duplicate key" if rows().any(|row| row.name == name) => {
                        format!("{name} stands twice in its table: leave it once")
                    }
                    other => format!("it is not TOML: {other}"),
                };
                file.error("", line, why);
            }
        }
        file.errors.sort_by_key(|finding| finding.line);
        file
    }

    /// The settings of a file with no error.
    pub(crate) fn sound(self) -> Result<Settings, Vec<Finding>> {
        match self.errors {
            none if none.is_empty() => Ok(self.settings),
            errors => Err(errors),
        }
    }

    fn line(&self, at: usize) -> usize {
        let before = self.text.as_bytes().iter().take(at);
        before.filter(|b| **b == b'\n').count() + 1
    }

    /// The line that sets `key`, from 1; `None`: the file does not set it.
    pub(crate) fn line_of(&self, key: &str) -> Option<usize> {
        self.lines.get(key).copied()
    }

    fn finding(&self, key: &str, message: String) -> Finding {
        Finding {
            key: key.to_owned(),
            line: self.line_of(key),
            message,
        }
    }

    fn error(&mut self, key: &str, line: Option<usize>, message: String) {
        self.errors.push(Finding {
            key: key.to_owned(),
            line,
            message,
        });
    }

    /// Reads the table `name`; empty for the file itself.
    fn table(&mut self, name: &str, table: &DeTable<'_>) {
        for (key, item) in table.iter() {
            let (word, line) = (key.get_ref().as_ref(), self.line(key.span().start));
            let path = match name {
                "" => word.to_owned(),
                name => format!("{name}.{word}"),
            };
            if let Some(row) = row(&path) {
                self.setting(row, item, line);
            } else if let Some(table) = TABLES.iter().find(|table| table.name == path) {
                match item.get_ref() {
                    DeValue::Table(rows) => self.table(table.name, rows),
                    _ => self.error("", Some(line), format!("[{path}] is a table")),
                }
            } else {
                let why = unknown(name, word, matches!(item.get_ref(), DeValue::Table(_)));
                self.error("", Some(line), why);
            }
        }
    }

    fn setting(&mut self, row: &Row, item: &Item<'_>, line: usize) {
        let key = row.path();
        self.lines.insert(key.clone(), line);
        let raw = self.text.get(item.span()).unwrap_or_default().to_owned();
        if raw.to_ascii_lowercase().contains("nsec1") {
            let why = "it holds a secret key, and other programs can read this file: treat that key as lost, and \
                       make a new one with: bigbrotr key new identity";
            self.error(&key, Some(line), why.to_owned());
            return;
        }
        let Err(Wrong { at, why }) = (row.read)(&mut self.settings, item) else {
            return;
        };
        let why = if why.is_empty() {
            why
        } else {
            format!("{why}; ")
        };
        // Of an entry of a list: the text that is wrong, and not the whole list.
        let raw = match at.and_then(|at| self.text.get(at..)) {
            Some(entry) => {
                let end = entry.find([',', ']', '}', '\n']).unwrap_or(entry.len());
                entry[..end].trim().to_owned()
            }
            None => raw,
        };
        let line = at.map_or(line, |at| self.line(at));
        let message = format!(
            "{} is not right: {why}it takes {}",
            shown(&raw),
            (row.takes)()
        );
        self.error(&key, Some(line), message);
    }

    /// The rules between settings, each once.
    fn across(&mut self) {
        let settings = self.settings.clone();
        let (collect, serve) = (&settings.collect, &settings.serve);
        let (rank, monitor) = (&settings.rank, &settings.monitor);
        let opens_relay = settings.opens_relay();
        let (mut errors, mut warnings) = (Vec::new(), Vec::new());
        let mut error = |key: &str, why: String| errors.push((key.to_owned(), why));
        let mut warn = |key: &str, why: &str| warnings.push((key.to_owned(), why.to_owned()));

        let listed: &[RelayUrl] = match &collect.relays {
            Relays::Listed(list) => list,
            Relays::Discovered => &[],
        };
        let own = serve.url.relay();
        for (key, relays) in [
            ("collect.relays", listed),
            ("rank.publish_to", &rank.publish_to),
            ("monitor.publish_to", &monitor.publish_to),
        ] {
            if let Some(own) = own.as_ref().filter(|own| relays.contains(own)) {
                let why = "is the relay of this installation, which neither reads nor writes itself; remove it";
                error(key, format!("{} {why}", own.shown()));
            }
            let is_out = |relay: &&RelayUrl| !collect.networks.contains(&relay.network());
            if let Some(relay) = relays.iter().find(is_out) {
                let (relay, network) = (relay.shown(), relay.network().as_str());
                error(
                    key,
                    format!(
                        "{relay} is on {network}, and networks in [collect] does not have \"{network}\""
                    ),
                );
            }
        }
        let is_far = |relay: &&RelayUrl| relay.network() != Network::Clearnet;
        if let Some(relay) = settings.census.canary.iter().find(is_far) {
            let why =
                "says whether the network of this machine is down, so it must be a clearnet relay";
            error("census.canary", format!("{} {why}", relay.shown()));
        }

        if rank.publish && rank.seeds.is_empty() {
            let why = "there is no ranking to publish; write the keys that it starts from in seeds";
            error("rank.publish", why.to_owned());
        }
        let nowhere = "it goes nowhere: name relays for it, or add \"relay\" to doors in [serve]";
        if rank.publish && rank.publish_to.is_empty() && !opens_relay {
            error("rank.publish", nowhere.to_owned());
        }
        if monitor.publish && monitor.publish_to.is_empty() && !opens_relay {
            error("monitor.publish", nowhere.to_owned());
        }
        if !rank.publish && !rank.publish_to.is_empty() {
            warn("rank.publish_to", "nothing goes to them: publish = false");
        }
        if !monitor.publish && !monitor.publish_to.is_empty() {
            warn(
                "monitor.publish_to",
                "nothing goes to them: publish = false",
            );
        }
        if monitor.publish && !settings.names_relays() {
            warn(
                "monitor.publish",
                "relays = [] in [collect], so there is nothing to measure and to publish",
            );
        }

        if serve.https && serve.url.host().is_none() {
            let why = "it needs the address that the certificate is for: url = \"https://observatory.example.org\", \
                       with no port and no path";
            error("serve.https", why.to_owned());
        }
        if serve.access == Access::Public && serve.url.relay().is_none() && opens_relay {
            warn(
                "serve.access",
                "the relay is public and has no address, so this installation could read from itself; write url",
            );
        }
        if settings.public_without_proxy() {
            warn("serve.access", NO_PROXY_HELP);
        }

        let layout = Layout::of(&settings);
        if let Some(set) = settings.machine.memory.set()
            && set.0 < layout.least()
        {
            let least = size::text(layout.least());
            error(
                "machine.memory",
                format!("these settings need at least {least}; \"auto\" finds the size"),
            );
        }
        let kinds = &settings.keep.kinds;
        let proves = [5, 62]
            .into_iter()
            .all(|kind| kinds.level(kind) == bigbrotr_core::Level::Full);
        if settings.collects() && !proves {
            warn(
                "keep.kinds",
                "the requests to delete are not stored whole, so this record cannot prove what people deleted; \
                 \"5\" = \"whole\" and \"62\" = \"whole\" keep them",
            );
        }
        if let SearchKinds::List(list) = &settings.search.kinds {
            let has_text = |(a, b): &(u16, u16)| {
                (*a..=*b).any(|kind| kinds.level(kind) == bigbrotr_core::Level::Full)
            };
            if !list.iter().all(has_text) {
                warn(
                    "search.kinds",
                    "a kind of the list is not stored whole by kinds in [keep], so it has no text to find",
                );
            }
        }
        let finding = |(key, why): (String, String)| self.finding(&key, why);
        let errors: Vec<Finding> = errors.into_iter().map(finding).collect();
        self.warnings = warnings.into_iter().map(finding).collect();
        self.errors.extend(errors);
    }

    /// The keys that the values need.
    pub(crate) fn needs(&self) -> Needs {
        let settings = &self.settings;
        let publish = match settings.monitor.key_file.0 {
            Some(_) => KeyFile::Publish,
            None => KeyFile::Identity,
        };
        let all = [
            (
                settings.collect.log_in,
                "collect.log_in",
                KeyFile::Identity,
                Service::Collect,
                "to log in at a relay",
            ),
            (
                settings.monitor.publish,
                "monitor.publish",
                publish,
                Service::Collect,
                "to sign what it says of the relays",
            ),
            (
                settings.census.write_probe,
                "census.write_probe",
                KeyFile::Probe,
                Service::Census,
                "to sign the event that it sends",
            ),
            (
                settings.rank.publish,
                "rank.publish",
                KeyFile::Nip85,
                Service::Maintain,
                "to sign the ranking",
            ),
        ];
        let needed = all.into_iter().filter(|(is_on, ..)| *is_on);
        Needs {
            all: needed
                .map(|(_, key, file, service, purpose)| Need {
                    file,
                    role: service.name(),
                    purpose,
                    error: self.finding(key, String::new()),
                })
                .collect(),
            key_file: settings.monitor.key_file.0.clone(),
            view: settings.view(),
        }
    }
}

/// The same in a line of the log of `serve`.
pub(crate) const NO_PROXY: &str = "public mode without a proxy";
const NO_PROXY_HELP: &str = "public, and nothing in front of it gives HTTPS: a token crosses the network in plain text; \
                             write url and https = true, or the address of your proxy in trusted_proxies";

/// Why `word` is no setting of the table `name`, and what the person meant.
fn unknown(name: &str, word: &str, is_table: bool) -> String {
    // What a person looks for here stands in a file of its own, which only its reader can open.
    if ["notify_url", "heartbeat_url", "backup_credentials"].contains(&word) {
        return format!("{word} is a secret: write it alone in the file secrets/{word}");
    }
    let is_name = |b: u8| b.is_ascii_alphanumeric() || b"_-.".contains(&b);
    // An address in the place of a name can hold a secret.
    let word = match word.bytes().all(is_name) {
        true => word,
        false => "of this name",
    };
    let here = TABLES.iter().filter(|table| table.name == name);
    let here = here.flat_map(|table| table.rows).map(|row| row.name);
    if let Some(meant) = near(word, here) {
        return format!("[{name}] has no setting {word}; did you mean {meant}?");
    }
    if let Some(row) = rows().find(|row| row.name == word && !is_table) {
        return format!("{word} is a setting of [{}]", row.table);
    }
    if name.is_empty() {
        let tables = || TABLES.iter().map(|table| table.name);
        let meant = near(word, tables()).map(|meant| format!("did you mean [{meant}]?"));
        let all = || format!("the tables are {}", tables().collect::<Vec<_>>().join(", "));
        return format!("there is no table {word}; {}", meant.unwrap_or_else(all));
    }
    format!("[{name}] has no setting {word}; see them: bigbrotr settings {name}")
}

impl Settings {
    /// Tor runs.
    pub(crate) fn tor(&self) -> bool {
        self.collect.networks.contains(&Network::Tor)
    }

    /// The settings name a relay. With `relays = []` no role asks one: the record holds what is imported.
    pub(crate) fn names_relays(&self) -> bool {
        !matches!(&self.collect.relays, Relays::Listed(list) if list.is_empty())
    }

    /// `collect` has something to do: a relay to read, and a kind to keep.
    pub(crate) fn collects(&self) -> bool {
        self.names_relays() && self.keep.kinds.policy().kept().next().is_some()
    }

    /// The census has a relay to check, or the events of the ranking to send to one.
    pub(crate) fn runs_census(&self) -> bool {
        self.names_relays() || self.rank.publish && !self.rank.publish_to.is_empty()
    }

    /// The relays that the census measures, and collect reads.
    pub(crate) fn measured(&self) -> lookup::Relays {
        match &self.collect.relays {
            Relays::Discovered => lookup::Relays::Discovered,
            Relays::Listed(list) => lookup::Relays::List(list.clone()),
        }
    }

    /// The level of each kind, with the longest text.
    pub(crate) fn policy(&self) -> KindPolicy {
        let most = self.keep.text_max.0;
        let most = most.map(|most| u32::try_from(most).unwrap_or(u32::MAX));
        self.keep.kinds.policy().clone().with_content_max(most)
    }

    pub(crate) fn ranks(&self) -> bool {
        !self.rank.seeds.is_empty()
    }

    /// The hash that names the view of the seeds; `None` with no ranking.
    pub(crate) fn view(&self) -> Option<[u8; 32]> {
        self.ranks().then(|| sign::seeds_hash(&self.rank.seeds))
    }

    pub(crate) fn opens_relay(&self) -> bool {
        self.serve.doors.contains(&Surface::Relay)
    }

    /// Where clients read the archive relay; `None` when it is not open, or no one said where it is.
    pub(crate) fn relay(&self) -> Option<RelayUrl> {
        self.serve.url.relay().filter(|_| self.opens_relay())
    }

    /// Public, and nothing that the settings name stands in front of it: no TLS, and no visitor address.
    pub(crate) fn public_without_proxy(&self) -> bool {
        let serve = &self.serve;
        serve.access == Access::Public && !serve.https && serve.trusted_proxies.is_empty()
    }

    /// Its name, as a message to the person says it.
    pub(crate) fn instance(&self) -> String {
        let name = self.identity.name.0.as_ref();
        name.unwrap_or(&self.machine.project.0).clone()
    }

    /// The dial guard of every role and command: it refuses the addresses `engines` of the engines and the relay of this
    /// installation, names the contact to every relay, and reaches Tor relays through `tor`.
    pub(crate) fn guard(&self, engines: Vec<IpAddr>, tor: Option<Proxy>) -> Guard {
        let guard = Guard::default().with_engines(engines);
        let guard = match &self.identity.contact.0 {
            Some(contact) => guard.clone().with_contact(contact).unwrap_or(guard),
            None => guard,
        };
        let guard = guard.with_own(self.serve.url.relay());
        match tor {
            Some(proxy) => guard.with_tor(proxy),
            None => guard,
        }
    }

    /// Whether the copies of `[backup] to` need a login.
    pub(crate) fn needs_backup_login(&self) -> bool {
        matches!(&self.backup.to, Target(Some(to)) if to.starts_with("s3://"))
    }

    /// The memory of the installation: the one of the file, what `apply` worked out, or `"auto"` here.
    pub(crate) fn memory(&self, seeds: &Seeds) -> u64 {
        if let Some(set) = self.machine.memory.set() {
            return set.0;
        }
        let worked_out = crate::env(MEMORY).and_then(|bytes| bytes.parse().ok());
        worked_out.unwrap_or_else(|| {
            let machine = crate::machine::memory(Path::new("/")).map_or(0, |m| m.total);
            fit::auto_memory(self, machine, seeds).unwrap_or_else(|least| least)
        })
    }

    /// What these settings become with that memory. `Err`: the seed list cannot be read.
    pub(crate) fn fit(&self) -> Result<Fit, String> {
        let seeds = Seeds::load()?;
        Ok(Fit::of(self, self.memory(&seeds), &seeds))
    }

    /// The installation as an answer names it.
    pub(crate) fn source(&self) -> Source {
        Source {
            name: self.identity.name.0.clone(),
            npub: npub(),
        }
    }

    /// What `status` takes from the settings.
    pub(crate) fn limits(&self, fit: &Fit) -> Limits {
        Limits {
            bandwidth: self.machine.bandwidth.0,
            transfer_per_month: self.machine.transfer_per_month.0,
            new_connections_per_second: self.machine.new_connections_per_second.0,
            collect_memory: fit.split.part(Service::Collect),
            clickhouse_memory: fit.split.part(Service::Clickhouse),
            postgres_memory: fit.split.part(Service::Postgres),
            collects: self.collects(),
            runs_census: self.runs_census(),
            asks_history: self.collects(),
            relays: self.measured(),
            networks: self.collect.networks.clone(),
            disk: crate::machine::data_volume,
            rules: crate::alerts::said(),
        }
    }

    /// Every setting that is not at its default, as a file without comments. The services read this one, and `serve`
    /// with them, which the outside reaches: a comment of the person stays on the machine.
    pub(crate) fn text(&self) -> String {
        let mut text = String::new();
        for Table { name, rows, .. } in TABLES {
            let set = rows.iter().filter(|row| (row.write)(self) != row.default());
            let lines = set.map(|row| format!("{} = {}\n", row.name, (row.write)(self)));
            let lines: String = lines.collect();
            if !lines.is_empty() {
                text.push_str(&format!("[{name}]\n{lines}"));
            }
        }
        text
    }
}

/// The settings for a command that needs some of them. The defaults hold only where no file is named and this folder has
/// none: a file that is named and not there is an error, as what may be removed is never guessed.
pub(crate) fn alone(global: &Global) -> Result<Settings, Vec<Finding>> {
    let file = File::read(&global.running());
    if file.is_missing && !global.names_a_file() {
        return Ok(Settings::default());
    }
    file.sound()
}

/// The problem of a file with `errors`: exit 2.
pub(crate) fn refused(path: &Path, errors: &[Finding]) -> Failure {
    let messages: Vec<String> = errors.iter().map(Finding::to_string).collect();
    Failure::config(
        format!("{} has an error", path.display()),
        messages.join("\n"),
        vec!["bigbrotr settings".to_owned()],
    )
}

/// An error of the whole file.
pub(crate) fn whole(message: String) -> Vec<Finding> {
    vec![Finding {
        key: String::new(),
        line: None,
        message,
    }]
}

/// The npub of the identity key, as `apply` gave it to this process. What is no npub stands in no answer.
fn npub() -> Option<String> {
    let npub = crate::env(IDENTITY_NPUB)?;
    matches!(decode(&npub), Ok(Input::Author(_))).then_some(npub)
}

/// What is not set up yet: no copy at another place, nobody to call, no ranking (`ranks`).
pub(crate) fn setup_gaps(ranks: bool) -> Vec<SetupGap> {
    use crate::alerts::notify::{HEARTBEAT_FILE, NOTIFY_FILE, read_url};
    let set = |name: &str| crate::env(name).filter(|value| !value.trim().is_empty());
    let calls = |variable: &str| {
        let url = set(variable).map(|path| read_url(Path::new(&path)));
        matches!(url, Some(Ok(Some(_))))
    };
    crate::status::setup_gaps(
        set("BIGBROTR_BACKUP_URL").is_some(),
        calls(NOTIFY_FILE),
        calls(HEARTBEAT_FILE),
        ranks,
    )
}

/// What a role starts from.
#[derive(Debug)]
pub(crate) struct Start {
    pub(crate) settings: Settings,
    pub(crate) fit: Fit,
    /// What its status row says at each tick: the hash that `apply` gave its container (`bigbrotr_store::applied`).
    /// Empty for one that no `apply` started.
    pub(crate) loaded: String,
}

/// The start of `service` from the file at `path`, with the keys that it signs with, each logged by its npub. `Err` is
/// the exit code of a role that does not start, 2, after its log lines; with `--json` a problem document goes to stdout.
pub(crate) fn start(path: &Path, service: Service, out: &Out) -> Result<(Start, Keys), u8> {
    let started = read_start(path, service);
    started.map_err(|errors| {
        for error in &errors {
            tracing::error!(file = %path.display(), "{error}");
        }
        let problem = refused(path, &errors).problem;
        tracing::info!("not started; change bigbrotr.toml, then run: {APPLY}");
        if out.json() {
            crate::cli::usage_doc(&problem);
        }
        2
    })
}

fn read_start(path: &Path, service: Service) -> Result<(Start, Keys), Vec<Finding>> {
    let file = File::read(path);
    let mut needs = file.needs();
    needs.all.retain(|need| need.role == service.name());
    let settings = file.sound()?;
    let asks_relays = [Service::Collect, Service::Census].contains(&service);
    let seeds = Seeds::load().or_else(|why| {
        // The others read only the rates of the list: the record stays open without them.
        if asks_relays {
            return Err(whole(why));
        }
        tracing::warn!("no seed list, so no estimate of what collect will read: {why}");
        Ok(Seeds::none())
    })?;
    let is_blind = !seeds.is_known() && settings.collect.relays == Relays::Discovered;
    if is_blind && asks_relays {
        return Err(whole(NO_SEEDS.to_owned()));
    }
    let keys = needs.of_role(crate::env)?;
    keys.log();
    let start = Start {
        fit: Fit::of(&settings, settings.memory(&seeds), &seeds),
        settings,
        loaded: crate::env(APPLIED).unwrap_or_default(),
    };
    Ok((start, keys))
}

/// Why nothing is discovered in a build of one's own.
pub(crate) const NO_SEEDS: &str = "this build has no list of relays to start from; name them: relays = \
                                   [\"wss://relay.example.com\"] in [collect]";
