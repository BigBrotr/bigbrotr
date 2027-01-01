//! What `apply` makes of the settings: the text of every file, and the folders of the data. A pure function of its
//! inputs, so the same settings on the same machine give the same bytes, and a service starts again only when what it
//! reads has changed.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use bigbrotr_core::service::Service;
use bigbrotr_store::Error;
use bigbrotr_store::migrations;
use bigbrotr_store::migrations::access;
use bigbrotr_store::pg::server_settings;
use bigbrotr_store::save::Address;

use super::secrets::{IDENTITY, OWN, TOKENS};
use super::template::{Template, inside};
use super::{
    COMPOSE, HASHES, MADE, PRIVATE, PROGRAM, PUBLIC, README, RUNNING, Refusal, SECRETS, WRAPPER,
    chown, host, sha256,
};
use crate::alerts::notify::{HEARTBEAT_FILE, NOTIFY_FILE};
use crate::alerts::rules_file::rules_file;
use crate::caller::{NOT_WITH, OWN as OWN_CONTAINER};
use crate::key::{KeyFile, Keys, MOUNTED};
use crate::settings::fit::{Cpus, Fit};
use crate::settings::size::GB;
use crate::settings::{APPLY, File, Finding, Settings, rows};

/// The part of ClickHouse below which it gets small caches and at most four merges.
const SMALL: u64 = 10 * GB;
/// The most of its cache of marks there.
const MARKS: u64 = 256 << 20;
/// The mode of a folder with data.
const DATA_MODE: u32 = 0o700;
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What an import of `admin` leaves out with no search.
const SEARCH_OFF: &str = "<exclude_materialize_skip_indexes_on_insert>search_text</exclude_materialize_skip_indexes_on_insert>";

/// What the files are made from.
pub(crate) struct Inputs<'a> {
    /// bigbrotr.toml, which has no error.
    pub(crate) file: &'a File,
    pub(crate) fit: &'a Fit,
    /// The cores that its services may use.
    pub(crate) cores: u64,
    pub(crate) user: (u32, u32),
    /// The image of this program.
    pub(crate) image: &'a str,
    pub(crate) secrets: &'a super::secrets::Read,
    /// The bytes of a file of `secrets/`, there or made by this run.
    pub(crate) secret: &'a dyn Fn(&str) -> Vec<u8>,
    /// The files in `secrets/` that a person adds, and that are there.
    pub(crate) has: &'a dyn Fn(&str) -> bool,
}

/// A file that `apply` writes when it is not there with these bytes. No `Debug`: it can be a secret.
pub(crate) struct Planned {
    pub(crate) path: String,
    pub(crate) text: String,
    pub(crate) mode: u32,
}

impl Planned {
    fn public(path: impl Into<String>, text: impl Into<String>) -> Planned {
        Planned {
            path: path.into(),
            text: text.into(),
            mode: PUBLIC,
        }
    }

    pub(crate) fn private(path: impl Into<String>, text: impl Into<String>) -> Planned {
        Planned {
            mode: PRIVATE,
            ..Planned::public(path, text)
        }
    }

    /// The file is there with these bytes, and no one has more rights on it than its mode gives.
    pub(crate) fn is_there(&self) -> bool {
        let path = Path::new(&self.path);
        fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.mode() & 0o777 & !self.mode == 0)
            && fs::read(path).is_ok_and(|bytes| bytes == self.text.as_bytes())
    }
}

/// A folder that a service gets from the host.
#[derive(Clone, Debug)]
pub(crate) struct Folder {
    pub(crate) path: String,
    pub(crate) mode: u32,
    /// A service writes in it, so it belongs to the user of the services.
    is_written: bool,
}

/// What such a folder is now.
pub(crate) enum State {
    Ready,
    Missing,
    /// It is not there, or this command does not see it: it works in a container.
    Unseen,
}

impl Folder {
    fn data(path: String) -> Folder {
        Folder {
            path,
            mode: DATA_MODE,
            is_written: true,
        }
    }

    fn read(path: String) -> Folder {
        Folder {
            path,
            mode: 0o755,
            is_written: false,
        }
    }

    pub(crate) fn state(&self) -> Result<State, Refusal> {
        let path = Path::new(&self.path);
        if host::followed(path).is_none() {
            return Err(Refusal::new(
                format!(
                    "the links of the folder {} lead in a circle, or are more than 40",
                    self.path
                ),
                "make each of these links name a folder, or put the folder itself there",
            ));
        }
        Ok(match (host::seen(path), path.exists()) {
            (false, _) => State::Unseen,
            (true, true) => State::Ready,
            (true, false) => State::Missing,
        })
    }

    /// The refusal of a folder in which the services could not write: it belongs to another user.
    pub(crate) fn foreign(&self, user: (u32, u32)) -> Option<Refusal> {
        let path = Path::new(&self.path);
        let is = fs::metadata(path)
            .ok()
            .filter(|_| self.is_written && host::seen(path))?;
        (is.uid() != user.0).then(|| {
            Refusal::new(
                format!(
                    "the folder {} belongs to uid {}, and the services run as uid {}",
                    self.path,
                    is.uid(),
                    user.0
                ),
                chown(user, &self.path),
            )
        })
    }
}

/// The folder of `[backup] to`, when it is one of this host.
pub(crate) fn backup_folder(settings: &Settings) -> Option<String> {
    match address(settings) {
        Ok(Some(Address::File { folder })) => Some(folder),
        _ => None,
    }
}

fn address(settings: &Settings) -> Result<Option<Address>, Refusal> {
    let to = settings
        .backup
        .to
        .0
        .as_deref()
        .map(Address::parse)
        .transpose();
    to.map_err(|e| {
        let why = match e {
            Error::BackupRefused { reason, .. } => reason,
            other => other.to_string(),
        };
        Refusal::new(why, "bigbrotr settings backup.to")
    })
}

/// The folders that the services of `settings` get, in the order in which they are made.
pub(crate) fn folders(settings: &Settings) -> Vec<Folder> {
    let at = settings.machine.data.0.trim_end_matches('/');
    let data = |name: &str| Folder::data(format!("{at}/{name}"));
    // An empty folder, where a service sees how much is free on that disk.
    let disk = Folder::read(format!("{at}/disk"));
    let mut folders = vec![data("clickhouse"), data("postgres"), disk];
    // What a person puts there is added; it stays when the service goes.
    let local = |name: &str| Folder::read(format!("./local/{name}"));
    if settings.alerts.prometheus {
        folders.extend([data("prometheus"), local("prometheus")]);
    }
    if settings.serve.https {
        folders.extend([data("caddy"), local("caddy")]);
    }
    folders.extend(backup_folder(settings).map(Folder::data));
    let of_databases = databases(settings).unwrap_or_default();
    let own = of_databases
        .into_iter()
        .filter(|folder| folder.starts_with('.'));
    folders.extend(own.map(Folder::read));
    folders
}

/// What one `apply` makes.
pub(crate) struct Made {
    /// `COMPOSE` is the last one: until then the folder is as it was for Docker Compose.
    pub(crate) files: Vec<Planned>,
    pub(crate) folders: Vec<Folder>,
    /// The hash of what each service starts with.
    pub(crate) hashes: Vec<(&'static str, String)>,
}

/// The services of the file, in its order.
const SERVICES: [&str; 11] = [
    "clickhouse",
    "postgres",
    "migrate",
    "collect",
    "census",
    "maintain",
    "serve",
    "proxy",
    "tor",
    "prometheus",
    "reader",
];

pub(crate) fn made(inputs: &Inputs<'_>) -> Result<Made, Refusal> {
    let settings = &inputs.file.settings;
    let part = inputs.fit.split.part(Service::Clickhouse);
    let limits = migrations::Machine {
        clickhouse_share: part,
        cores: Cpus::of(inputs.cores).of_clickhouse(),
    };
    let engine = |name: &str, text: &str| {
        Planned::public(format!("deploy/clickhouse/config.d/{name}.xml"), text)
    };
    let search = if settings.search.kinds.runs().is_some() {
        ""
    } else {
        SEARCH_OFF
    };
    let clickhouse = vec![
        engine("applied", include_str!("clickhouse/applied.xml")),
        engine("database", include_str!("clickhouse/database.xml")),
        engine("listen", include_str!("clickhouse/listen.xml")),
        engine("logs", include_str!("clickhouse/logs.xml")),
        engine("machine", &machine_xml(part, inputs.cores)),
        engine("storage", include_str!("clickhouse/storage.xml")),
        Planned::private(
            "deploy/clickhouse/config.d/access.xml",
            access::xml(limits, |user| inputs.secrets.passwords[user].clone()),
        ),
    ];
    let users = Planned::private(
        "deploy/clickhouse/users.d/users.xml",
        include_str!("clickhouse/users.xml")
            .replace("{admin}", &inputs.secrets.passwords["admin"])
            .replace("{search_off}", search),
    );
    let mut caddy = Vec::new();
    if let Some(domain) = settings.serve.url.host().filter(|_| settings.serve.https) {
        let text = include_str!("Caddyfile").replace("{domain}", domain);
        caddy.push(Planned::public("deploy/caddy/Caddyfile", text));
    }
    let mut prometheus = Vec::new();
    if settings.alerts.prometheus {
        prometheus.push(Planned::public(
            "deploy/prometheus/prometheus.yml",
            include_str!("prometheus.yml"),
        ));
        prometheus.push(Planned::public(
            "deploy/prometheus/rules/bigbrotr.yml",
            rules_file(),
        ));
    }

    let template = template(inputs)?;
    let compose = template.fill(include_str!("compose.yaml"));
    let of_files = |files: &[Planned]| {
        files
            .iter()
            .map(|file| file.text.as_str())
            .collect::<String>()
    };
    let hash = |name: &'static str| {
        let files = match name {
            "clickhouse" => of_files(&clickhouse),
            "proxy" => of_files(&caddy),
            "prometheus" => of_files(&prometheus),
            _ => String::new(),
        };
        let own = block(&compose, name)?;
        let all = [
            own.as_bytes(),
            common(&compose, name).as_bytes(),
            &read_by(inputs, name, &own),
            files.as_bytes(),
        ];
        Some((name, sha256(&all.concat())))
    };
    let hashes: Vec<_> = SERVICES.into_iter().filter_map(hash).collect();
    let mut compose = compose;
    for (name, hash) in &hashes {
        compose = compose.replace(&format!("@applied_{name}@"), hash);
    }
    let lines: String = hashes
        .iter()
        .map(|(name, hash)| format!("{name} {hash}\n"))
        .collect();

    let mut files: Vec<Planned> = inputs
        .secrets
        .new
        .iter()
        .map(|(name, bytes)| {
            Planned::private(format!("{SECRETS}/{name}"), String::from_utf8_lossy(bytes))
        })
        .collect();
    files.extend(clickhouse);
    files.push(users);
    files.extend(caddy);
    files.extend(prometheus);
    let applied = Path::new(RUNNING).with_file_name(HASHES);
    files.extend([
        Planned::private(RUNNING, settings.text()),
        Planned::public(applied.display().to_string(), lines),
        Planned::private(
            super::last().display().to_string(),
            inputs.file.text.clone(),
        ),
        Planned::public(
            README,
            readme(&settings.instance(), &settings.machine.data.0),
        ),
        Planned {
            mode: PROGRAM,
            ..Planned::public(WRAPPER, wrapper())
        },
        Planned::public(COMPOSE, signed(&compose)),
    ]);
    Ok(Made {
        files,
        folders: folders(settings),
        hashes,
    })
}

/// The lines of the service `name`; `None`: it does not run.
fn block(compose: &str, name: &str) -> Option<String> {
    let head = format!("\n  {name}:\n");
    let (_, rest) = compose.split_once("\nservices:\n")?;
    let rest = &rest[rest.find(&head)? + head.len()..];
    let own = rest
        .split_inclusive('\n')
        .take_while(|line| line.starts_with("    ") || line.trim().is_empty());
    Some(own.collect())
}

/// What the services of this program have in common. The engines and the others have nothing of it.
fn common<'a>(compose: &'a str, name: &str) -> &'a str {
    let of_program = !["clickhouse", "postgres", "proxy", "tor", "prometheus"].contains(&name);
    let start = compose.find("\nx-environment:").filter(|_| of_program);
    let end = compose.find("\nservices:\n");
    start
        .zip(end)
        .map_or("", |(start, end)| &compose[start..end])
}

/// The settings that the service `name` reads, and the secret files that its container gets by `block`. `serve` reads its
/// tokens again by itself.
fn read_by(inputs: &Inputs<'_>, name: &str, block: &str) -> Vec<u8> {
    let settings = &inputs.file.settings;
    let mut read = Vec::new();
    for row in rows().filter(|row| row.readers.iter().any(|reader| reader.name() == name)) {
        read.extend(format!("{} = {}\n", row.path(), (row.write)(settings)).into_bytes());
    }
    let list = block
        .lines()
        .find_map(|line| line.trim().strip_prefix("secrets: [")?.strip_suffix(']'));
    for secret in list
        .unwrap_or_default()
        .split(", ")
        .filter(|secret| !secret.is_empty() && *secret != TOKENS)
    {
        read.extend((inputs.secret)(secret));
    }
    read
}

/// The first line of `compose`, the sum of what stands below the second one, and the rest: so a later `apply` sees that a
/// person changed the file.
fn signed(compose: &str) -> String {
    compose.replace(
        "# @sum@\n",
        &format!("# {}\n", sum(compose).unwrap_or_default()),
    )
}

/// The sum of what stands below the second line.
fn sum(compose: &str) -> Option<String> {
    let rest = compose.splitn(3, '\n').nth(2)?;
    Some(sha256(rest.as_bytes()))
}

/// `compose` is as an `apply` wrote it.
pub(crate) fn is_made(compose: &str) -> bool {
    let line = compose
        .lines()
        .nth(1)
        .and_then(|line| line.strip_prefix("# "));
    line.is_some() && line == sum(compose).as_deref()
}

fn template(inputs: &Inputs<'_>) -> Result<Template, Refusal> {
    let settings = &inputs.file.settings;
    let (machine, serve) = (&settings.machine, &settings.serve);
    let split = &inputs.fit.split;
    let mut t = Template::default();
    t.set("version", VERSION);
    t.set("project", &machine.project.0);
    t.text("image", inputs.image);
    let (uid, gid) = inputs.user;
    t.set("uid", uid);
    t.set("gid", gid);
    t.set("user", format!("{uid}:{gid}"));
    t.set("memory", inputs.fit.memory);
    for (name, service) in [
        ("memory_clickhouse", Service::Clickhouse),
        ("memory_postgres", Service::Postgres),
        ("memory_collect", Service::Collect),
        ("memory_census", Service::Census),
        ("memory_maintain", Service::Maintain),
        ("memory_serve", Service::Serve),
    ] {
        t.set(name, split.part(service));
    }
    let cpus = Cpus::of(inputs.cores);
    let cores = |hundredths: u64| format!("{}.{:02}", hundredths / 100, hundredths % 100);
    t.set("cpus_clickhouse", cores(cpus.clickhouse));
    t.set("cpus_collect", cores(cpus.collect));
    let postgres = server_settings(split.part(Service::Postgres));
    let postgres = postgres
        .iter()
        .map(|(name, value)| format!(", -c, {name}={value}"));
    t.set("postgres_settings", postgres.collect::<String>());

    t.text("data", machine.data.0.trim_end_matches('/'));
    t.is("data_outside", machine.data.0.starts_with('/'));
    t.text("npub", inputs.secrets.npub.as_deref().unwrap_or_default());
    t.text(
        "backup_url",
        settings.backup.to.0.as_deref().unwrap_or_default(),
    );
    let address = address(settings)?;
    let folder = backup_folder(settings);
    t.is("backup_folder", folder.is_some());
    t.text("backup_folder", folder.as_deref().unwrap_or_default());
    let login = matches!(address, Some(Address::S3 { .. }));
    if login && !(inputs.has)("backup_credentials") {
        return Err(Refusal::new(
            "to in [backup] names an s3:// place, and secrets/backup_credentials is missing",
            "write secrets/backup_credentials, mode 0600, one line: <key id> <secret>",
        ));
    }
    t.set(
        "backup_login",
        if login { ", backup_credentials" } else { "" },
    );

    t.set("sql_port", machine.sql_port.0);
    t.set("port", serve.port.0);
    t.set("edge", machine.edge_subnet);
    t.set("ipv6", machine.ipv6);
    t.set("mtu", machine.mtu.0);
    t.is("collect", settings.collects());
    t.is("census", settings.runs_census());
    t.is("tor", settings.tor());
    t.is("proxy", serve.https);
    t.is("prometheus", settings.alerts.prometheus);
    t.text("domain", serve.url.host().unwrap_or_default());

    // The keys with which a role signs, and where it finds each.
    let needs = inputs.file.needs();
    let mut all: BTreeSet<String> = OWN[..9].iter().map(|name| (*name).to_owned()).collect();
    for (role, names, keys) in [
        ("collect", "secrets_collect", "keys_collect"),
        ("census", "secrets_census", "keys_census"),
        ("maintain", "secrets_maintain", "keys_maintain"),
    ] {
        let mut files: Vec<(String, Option<&str>)> = Vec::new();
        for need in needs.all.iter().filter(|need| need.role == role) {
            files.push(match need.file.made() {
                Some((variable, name)) => (name.to_owned(), Some(variable)),
                None => (
                    publish_key_name(needs.key_file.as_deref().unwrap_or_default())?,
                    None,
                ),
            });
        }
        if role == "maintain" {
            let targets = [
                ("notify_url", NOTIFY_FILE),
                ("heartbeat_url", HEARTBEAT_FILE),
            ];
            let targets = targets.into_iter().filter(|(name, _)| (inputs.has)(name));
            files.extend(targets.map(|(name, variable)| (name.to_owned(), Some(variable))));
        }
        files.dedup();
        t.set(
            names,
            files
                .iter()
                .map(|(name, _)| format!(", {name}"))
                .collect::<String>(),
        );
        let variables = files.iter().filter_map(|(name, variable)| {
            variable.map(|variable| format!("{variable}: {MOUNTED}/{name}"))
        });
        t.list(keys, variables.collect());
        all.extend(files.into_iter().map(|(name, _)| name));
    }
    all.extend(login.then(|| "backup_credentials".to_owned()));
    t.list(
        "secrets",
        all.iter()
            .map(|name| format!("{name}: {{file: ./{SECRETS}/{name}}}"))
            .collect(),
    );
    let places = databases(settings)?.into_iter().map(|folder| {
        let (from, to) = (inside(&folder), inside(folder.trim_start_matches('.')));
        format!("- {{type: bind, source: \"{from}\", target: \"{to}\", read_only: true, bind: {{create_host_path: false}}}}")
    });
    t.list("databases", places.collect());
    Ok(t)
}

/// `./bigbrotr`, which starts a command in the right container.
fn wrapper() -> String {
    let not_with = NOT_WITH.map(|option| match option.strip_prefix("--") {
        Some(_) => format!("{option}|{option}=*"),
        None => format!("{option}*"),
    });
    let own = OWN_CONTAINER.iter().flat_map(|(_, commands)| *commands);
    let own: Vec<String> = own.map(|command| format!("'{command} '*")).collect();
    include_str!("bigbrotr.sh")
        .replace("@version@", VERSION)
        .replace("@not_with@", &not_with.join("|"))
        .replace("@own@", &own.join("|"))
        .replace("@edited@", super::EDITED)
}

/// What stands where in the folder, for who opens it after a year.
fn readme(name: &str, data: &str) -> String {
    include_str!("README.md")
        .replace("@name@", name)
        .replace("@version@", VERSION)
        .replace("@data@", data)
        .replace("@apply@", APPLY.strip_prefix("bigbrotr ").unwrap_or(APPLY))
        .replace("@identity@", IDENTITY)
        .replace("@made@", MADE)
}

/// The settings of ClickHouse that follow the machine: as many statements at one time as the
/// parts of the program send, no more merge threads than cores, and with a part of `memory` below 10 GB four at most and
/// small caches. The merge tree counts free slots of the pool, two for
/// each thread: its defaults, 20, 8 and 25, are those of 32 slots, and ClickHouse does not start with one that is over
/// the slots, so each keeps its part. No number of broken parts keeps it from its start: a stop of the host can cut one
/// part for each month of an epoch, and of the merges beside it, and `maintain` tells those from a loss.
fn machine_xml(part: u64, cores: u64) -> String {
    let small = part < SMALL;
    let threads = cores.clamp(2, if small { 4 } else { 16 });
    let slots = |of_32: u64| threads * 2 * of_32 / 32;
    let statements = migrations::most_statements(migrations::Machine {
        clickhouse_share: part,
        cores,
    });
    let mut text =
        format!("<clickhouse>\n  <max_concurrent_queries>{statements}</max_concurrent_queries>\n");
    if small {
        let marks = (part / 8).min(MARKS);
        let _ = write!(
            text,
            "  <mark_cache_size>{marks}</mark_cache_size>\n  \
             <uncompressed_cache_size>0</uncompressed_cache_size>\n",
        );
    }
    let _ = write!(
        text,
        "  <background_pool_size>{threads}</background_pool_size>
  <merge_tree>
    <number_of_free_entries_in_pool_to_execute_mutation>{}</number_of_free_entries_in_pool_to_execute_mutation>
    <number_of_free_entries_in_pool_to_lower_max_size_of_merge>{}</number_of_free_entries_in_pool_to_lower_max_size_of_merge>
    <number_of_free_entries_in_pool_to_execute_optimize_entire_partition>{}</number_of_free_entries_in_pool_to_execute_optimize_entire_partition>
    <max_suspicious_broken_parts>1000000</max_suspicious_broken_parts>
    <max_suspicious_broken_parts_bytes>1000000000000000000</max_suspicious_broken_parts_bytes>
  </merge_tree>
</clickhouse>
",
        slots(20),
        slots(8),
        slots(25),
    );
    text
}

/// Where a container has files of its own.
const PLACES: [&str; 4] = ["/etc/bigbrotr", "/run/secrets", "/tmp", "/usr/local/bin"];

/// The folders of `[census] geo_database` and `asn_database`; one that starts with `.` is of the install folder. Collect
/// and the census get the folder and not the file: they read a database again when its person replaced it, and a mount of
/// one file keeps the bytes of the old one.
pub(crate) fn databases(settings: &Settings) -> Result<Vec<String>, Refusal> {
    // A path that does not start with `/` is one of the install folder, and a service reads it from its root.
    let from_root = |path: &str| -> PathBuf {
        let below = Path::new(path)
            .components()
            .filter(|c| *c != Component::CurDir);
        Path::new("/").components().chain(below).collect()
    };
    let data = &settings.machine.data.0;
    let private = [
        SECRETS.to_owned(),
        MADE.to_owned(),
        format!("{data}/clickhouse"),
        format!("{data}/postgres"),
    ];
    let mut folders = Vec::new();
    for (key, file) in [
        ("geo_database", &settings.census.geo_database.0),
        ("asn_database", &settings.census.asn_database.0),
    ] {
        let Some(file) = file else { continue };
        let is_own = !file.starts_with('/');
        let file = from_root(file);
        let folder = file.parent().unwrap_or(Path::new("/"));
        let hides = PLACES
            .iter()
            .any(|place| Path::new(place).starts_with(folder));
        let near = private
            .iter()
            .filter(|path| path.starts_with('/') != is_own);
        let shows = near
            .map(|path| from_root(path))
            .any(|path| path.starts_with(folder) || folder.starts_with(path));
        if hides || shows || file.components().any(|c| c == Component::ParentDir) {
            return Err(Refusal::new(
                format!(
                    "the folder of {key} in [census] cannot be given to a service: it holds other files of one"
                ),
                "put the file into a folder of its own, as geo/ of the install folder, with no .. in its path",
            ));
        }
        let folder = format!("{}{}", if is_own { "." } else { "" }, folder.display());
        if !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    Ok(folders)
}

/// The file of `secrets/` that `[census.publish] key_file` names. One of another place, and the file of another secret, are
/// refused: collect would not see the first, and must not have the second.
fn publish_key_name(path: &str) -> Result<String, Refusal> {
    let holds = |b: u8| b.is_ascii_alphanumeric() || b"._-".contains(&b);
    let name = Path::new(path)
        .strip_prefix(MOUNTED)
        .ok()
        .and_then(Path::to_str);
    let name = name.filter(|name| name.bytes().all(holds) && !OWN.contains(name));
    name.map(str::to_owned).ok_or_else(|| {
        Refusal::new(
            "key_file in [census.publish] names no key file of its own in secrets/, the one folder that collect sees",
            format!("put the key into secrets/nip66_key and write key_file = \"{MOUNTED}/nip66_key\""),
        )
    })
}

/// The keys that the settings need, each from its file. Two key files never hold one key. `makes_identity`: this run
/// makes the identity key.
pub(crate) fn keys(file: &File, makes_identity: bool) -> Result<Keys, Vec<Finding>> {
    let env = |name: &str| (name == "BIGBROTR_SECRETS_DIR").then(|| SECRETS.to_owned());
    let mut needs = file.needs();
    needs
        .all
        .retain(|need| !makes_identity || need.file != KeyFile::Identity);
    needs.load(env)
}
