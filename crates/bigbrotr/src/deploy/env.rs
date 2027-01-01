//! What `config env` generates (docs/spec/deploy.md#compose): `deploy/`, the marked block of `.env` and the bind folders,
//! from `bigbrotr.toml`, the operator's lines of `.env` and the names of the files in `secrets/`. `plan` decides every
//! byte and does nothing; `write` does it; `installed` compares it with what is there, for `config check`, `status` and
//! `doctor`. The install folder is the working folder, as in the `cli` service.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use bigbrotr_core::doc::ProblemType;
use bigbrotr_core::shell_word;
use bigbrotr_core::url::Network;
use bigbrotr_jobs::io::INSTALL;
use bigbrotr_store::Error;
use bigbrotr_store::applied::{self, SETTING};
use bigbrotr_store::disk::Volume;
use bigbrotr_store::migrations;
use bigbrotr_store::migrations::access::{self, USERS};
use bigbrotr_store::ops::backup::target::{Address, FILE_MOUNT};
use bigbrotr_store::ops::backup::{COPIED, COPIES, COPIES_MOUNTED};
use bigbrotr_store::pg::server_settings;
use rustix::fs::{AtFlags, CWD, StatxFlags};
use sha2::{Digest, Sha256};

use super::dotenv::{Broken, DotEnv};
use super::owner::{self, Owner};
use crate::alerts::notify::{HEARTBEAT_FILE, NOTIFY_FILE};
use crate::alerts::rules_file::rules_file;
use crate::caller::{NOT_WITH, OWN, ROLE_HASHES};
use crate::cli::{Class, Failure};
use crate::config::{
    BACKUP_URL, Checked, Config, Cpus, FILE_OF_ROLE, GB, Given, IDENTITY_NPUB, INSTANCE, Service,
    Split, role_file, role_hash, shown_file,
};
use crate::key::{KeyFile, MOUNTED};

const ENV: &str = ".env";
const DEPLOY: &str = "deploy";
const COMPOSE: &str = "deploy/compose.yaml";
/// The files of the services that read the configuration, `<service>.<hash>.toml` (docs/spec/config.md#reload).
const ROLES: &str = "deploy/roles";
/// Where a service has its own file.
const MOUNTED_FILE: &str = "/etc/bigbrotr/bigbrotr.toml";
/// Where the container of a role has files of its own.
const PLACES: [&str; 4] = ["/etc/bigbrotr", "/run/secrets", "/tmp", "/usr/local/bin"];
/// The command of the installation (docs/spec/deploy.md#wrapper).
const WRAPPER: &str = "bigbrotr";
/// The SHA-256 of each file that a run reads and writes, as `sha256sum -c` takes them: the wrapper sees with it that no
/// file changed after the run.
const SUMS: &str = "deploy/made";
/// The operator's own Compose file (docs/spec/deploy.md#compose-override).
const OVERRIDE: &str = "compose.override.yaml";
/// The keys of the block of `.env`; the limits are `<LIMIT><SERVICE>`.
const FILES: &str = "COMPOSE_FILE";
/// The user of every service.
const UID: &str = "BIGBROTR_UID";
const GID: &str = "BIGBROTR_GID";
const LIMIT: &str = "BIGBROTR_MEM_";
/// The hash of ClickHouse in its container (`clickhouse/applied.xml`).
const APPLIED: &str = "BIGBROTR_APPLIED";
/// Every key for the pages of serve (`config::shown_file`), in a folder of its own: serve is the service that the outside
/// reaches, and the folder of the backup copies holds the operator's lines of `.env` too.
const SHOWN: &str = "deploy/shown/bigbrotr.toml";
/// The lines of the operator that put Caddy in front of serve (docs/spec/deploy.md#compose-override).
const PROFILES: &str = "COMPOSE_PROFILES";
const DOMAIN: &str = "BIGBROTR_DOMAIN";
/// Your line with the port of serve on 127.0.0.1 of the host.
pub(crate) const HTTP_PORT: &str = "BIGBROTR_HTTP_PORT";
const PROXY: &str = "proxy";
const GENERATED: &str = "BIGBROTR_GENERATED";
/// The identity key of the installation, from the install folder.
pub(crate) const IDENTITY: &str = "secrets/identity_key";
/// The files of `secrets/` that have a use of their own (docs/spec/deploy.md#secrets).
const OWN_SECRETS: [&str; 15] = [
    "ch_admin",
    "ch_collect",
    "ch_census",
    "ch_reader",
    "ch_reader_public",
    "pg_bigbrotr",
    "pg_reader",
    "identity_key",
    "probe_key",
    "nip85_key",
    "serve_tokens",
    "serve_cookie_key",
    "backup_credentials",
    "notify_url",
    "heartbeat_url",
];

/// The secret files that every installation has beside `ch_admin`: the release `compose.yaml` gives them to its services.
const GIVEN: [&str; 5] = [
    "ch_collect",
    "ch_census",
    "ch_reader",
    "pg_bigbrotr",
    "serve_tokens",
];
/// The other ones: a run writes a missing one, as `init`, because an upgrade can need it and a new one breaks nothing
/// (docs/spec/deploy.md#secrets).
const MADE: [&str; 3] = ["ch_reader_public", "pg_reader", "serve_cookie_key"];

/// `config env` in a container of its own. It needs no Compose, which reads no file without the limits of the block. The
/// folder of the keys is that of the `cli` service: a file that needs a key, as `write_probe = true`, is refused without it.
const WITHOUT_COMPOSE: &str = concat!(
    "docker run --rm --user \"$(id -u):$(id -g)\" -v \"$PWD:/run/bigbrotr\" -w /run/bigbrotr ",
    "-e BIGBROTR_SECRETS_DIR=/run/bigbrotr/secrets ghcr.io/bigbrotr/bigbrotr:",
    env!("CARGO_PKG_VERSION"),
    " -c bigbrotr.toml config env"
);

/// The part of `memory` below which ClickHouse gets the overlay of docs/spec/deploy.md#sizing.
const SMALL: u64 = 10 * GB;
/// The most of its cache of marks there.
const MARKS: u64 = 256 << 20;
/// The mode of a data folder (docs/spec/deploy.md#data-folder).
const DATA_MODE: u32 = 0o700;
/// The hash of a password, a relay URL with a secret path, your lines of `.env`: for the owner alone, as which every
/// service runs.
const PRIVATE: u32 = 0o600;
const PUBLIC: u32 = 0o644;
const PROGRAM: u32 = 0o755;

/// Why the install folder is not one that can be generated: nothing was written, and a run without a change says the
/// same. It holds no value of `.env` that a rule refuses.
#[derive(Debug)]
pub(crate) struct Refusal {
    pub(crate) what: String,
    /// The steps to take, in their order.
    pub(crate) fix: Vec<String>,
}

impl Refusal {
    fn new(what: impl Into<String>, fix: impl Into<String>) -> Refusal {
        Refusal {
            what: what.into(),
            fix: vec![fix.into()],
        }
    }
}

impl From<Refusal> for Failure {
    fn from(refusal: Refusal) -> Failure {
        Failure::config(refusal.what, "nothing was written".into(), refusal.fix)
    }
}

/// The setting of the profile of `admin` with `[search] enabled = false` (docs/spec/config.md#search).
const SEARCH_OFF: &str = "<exclude_materialize_skip_indexes_on_insert>search_text</exclude_materialize_skip_indexes_on_insert>";

/// A `bigbrotr.toml` that passed every check: its bytes and what they say.
#[derive(Clone)]
pub(crate) struct Toml {
    text: String,
    pub(crate) config: Config,
    split: Split,
    /// The key files that its values need, each with the role that signs with it.
    keys: Vec<(&'static str, KeyFile)>,
}

impl Toml {
    /// `None`: `checked` has an error.
    pub(crate) fn of(checked: &Checked) -> Option<Toml> {
        let (config, derived) = checked.valid.as_ref()?;
        Some(Toml {
            text: checked.text.clone(),
            config: config.clone(),
            split: derived.split,
            keys: checked.needs.all.iter().map(|n| (n.role, n.file)).collect(),
        })
    }

    /// Its hash, as `config check` prints it.
    pub(crate) fn hash(&self) -> String {
        hash(&self.text)
    }

    /// Whether it is the `bigbrotr.toml` of the working folder, from which the files of the services come. A file that
    /// cannot be read here (a link of the host, seen from the container) does not say no.
    fn is_of_this_folder(&self) -> bool {
        is_own_file(&self.text)
    }
}

/// What a run reads, each file once.
struct Input {
    env: DotEnv,
    toml: Toml,
    /// The path and the line of each file of `MADE` that is missing.
    made: Vec<(String, String)>,
    /// The SHA-256 of the password of each ClickHouse user, `admin` and those of `USERS`, in hex.
    passwords: BTreeMap<&'static str, String>,
    /// The line of `SUMS` for each file that this run reads and does not write.
    read: Vec<String>,
    /// The npub of `secrets/identity_key`; `None`: no key file.
    npub: Option<String>,
    notify: bool,
    heartbeat: bool,
    backup_credentials: bool,
    own_compose: bool,
    /// The cores of this machine: a container with no limit of its own, as the `cli`, sees them all.
    cores: u64,
}

/// The facts of the machine in the operator's lines of `.env`.
struct Machine {
    /// `BIGBROTR_DATA` without a `/` at its end.
    data: String,
    uid: u32,
    gid: u32,
    /// The line `BIGBROTR_BACKUP_URL` and what it names.
    backup_url: String,
    backup: Option<Address>,
    /// The line `BIGBROTR_INSTANCE`.
    instance: String,
    /// The Compose project: the line `COMPOSE_PROJECT_NAME`, else the name in the release `compose.yaml`.
    project: String,
    /// The profile `observe` is on.
    observe: bool,
    /// The public name on which Caddy answers; `None`: the profile `proxy` is off.
    domain: Option<String>,
}

/// Every byte that a run writes.
struct Plan {
    machine: Machine,
    /// In the order of the writes: `deploy/compose.yaml` names the files before it.
    files: Vec<Planned>,
    folders: Vec<Folder>,
    /// The whole `.env`, written last.
    env: String,
    /// The hash of each role and of each engine.
    hashes: Vec<(Service, String)>,
}

struct Planned {
    path: String,
    text: String,
    mode: u32,
}

/// A bind source that has to exist before Compose starts: Docker makes a missing one as root.
struct Folder {
    path: String,
    mode: u32,
    /// A service writes in it, so it has to belong to `BIGBROTR_UID`.
    owned: bool,
}

/// What a run did.
#[derive(Debug, Default)]
pub(crate) struct Written {
    pub(crate) files: Vec<String>,
    pub(crate) folders: Vec<String>,
    pub(crate) unseen: Vec<String>,
    /// The command for the host that makes `unseen`.
    pub(crate) make: Option<String>,
    pub(crate) project: String,
}

/// The generated files of the working folder against what a run would write now.
#[derive(Debug)]
pub(crate) struct Installed {
    /// What changed since the last run; empty: every generated file is current.
    pub(crate) stale: Vec<String>,
    /// Each bind source that another uid owns, with that uid (`owned_by`).
    pub(crate) foreign: Vec<(String, u32)>,
    pub(crate) unseen: Vec<String>,
    /// `BIGBROTR_DATA`, as `.env` names it.
    pub(crate) data: String,
    pub(crate) uid: u32,
    gid: u32,
    /// The bytes that this uid can still write in the data folder; `None`: they cannot be read from here.
    pub(crate) free: Option<u64>,
    /// The hash of each role and of each engine.
    hashes: Vec<(Service, String)>,
}

impl Installed {
    /// The refusal of one entry of `foreign`.
    pub(crate) fn owned_by(&self, (folder, owner): &(String, u32)) -> Refusal {
        foreign(folder, *owner, self.uid, self.gid)
    }

    /// What the running roles are compared with.
    pub(crate) fn now(&self) -> applied::Installed {
        let of = |service: Service| {
            let hash = self.hashes.iter().find(|(s, _)| *s == service);
            hash.map(|(_, hash)| hash.clone()).unwrap_or_default()
        };
        applied::Installed {
            collect: of(Service::Collect),
            census: of(Service::Census),
            maintain: of(Service::Maintain),
            serve: of(Service::Serve),
            clickhouse: of(Service::Clickhouse),
            postgres: of(Service::Postgres),
            current: self.stale.is_empty(),
        }
    }
}

/// Docker makes a bind folder that is missing, as root: a folder of root is first of all the place of a disk that is
/// away. A running container keeps the folder that it started with.
fn foreign(folder: &str, owner: u32, uid: u32, gid: u32) -> Refusal {
    // `--no-deps`: with a restart of an engine Compose restarts every role, also collect.
    let mounted = "is its disk mounted? If not, mount it, then: \
                   docker compose restart --no-deps clickhouse maintain";
    let away = (owner == 0).then(|| mounted.to_owned());
    Refusal {
        what: format!("the folder {folder} is owned by uid {owner}, not by BIGBROTR_UID {uid}"),
        fix: away.into_iter().chain([chown(uid, gid, folder)]).collect(),
    }
}

fn chown(uid: u32, gid: u32, path: &str) -> String {
    format!("sudo chown -R {uid}:{gid} {}", shell_word(path))
}

/// The state of the install folder that the working folder is, for its `bigbrotr.toml`. `None`: it is none, or `toml` is
/// another file than its own.
pub(crate) fn installed(toml: Toml) -> Option<Result<Installed, Refusal>> {
    (is_install_folder() && toml.is_of_this_folder()).then(|| compare(&plan(read(toml)?)?))
}

/// Whether `text` is that of the `bigbrotr.toml` of the working folder (`Toml::is_of_this_folder`).
pub(crate) fn is_own_file(text: &str) -> bool {
    fs::read("bigbrotr.toml").map_or(true, |bytes| bytes == text.as_bytes())
}

/// The working folder has a `.env` that sets `BIGBROTR_DATA`.
pub(crate) fn is_install_folder() -> bool {
    lines_here().is_some()
}

/// The `.env` of the install folder that the working folder is; `Err` when it cannot be read as one, which still says
/// that this is an install folder.
fn lines_here() -> Option<Result<DotEnv, Broken>> {
    let env = String::from_utf8_lossy(&fs::read(ENV).ok()?).into_owned();
    let names = env.contains("BIGBROTR_DATA");
    let env = DotEnv::parse(env);
    let sets = env
        .as_ref()
        .map_or(names, |env| env.get("BIGBROTR_DATA") != Ok(""));
    sets.then_some(env)
}

/// The variable `name` as the installation has it now. The two lines of `.env` that `config env` writes into
/// `deploy/compose.yaml` are read from the file: the environment of the `cli` holds the values last applied
/// (docs/spec/config.md#reload). Every other variable, and all of them outside an install folder, are those of this
/// process.
pub(crate) fn variable(name: &str) -> Option<String> {
    match lines_here().filter(|_| [BACKUP_URL, INSTANCE].contains(&name)) {
        Some(env) => env.ok()?.get(name).ok().map(str::to_owned),
        None => std::env::var(name).ok(),
    }
}

/// The keys that the operator set in the `.env` of the working folder, with their values; empty when it cannot be read.
pub(crate) fn set_here() -> Vec<(String, String)> {
    let env = fs::read_to_string(ENV)
        .ok()
        .and_then(|text| DotEnv::parse(text).ok());
    let env = env.unwrap_or_default();
    env.set().map(|(k, v)| (k.into(), v.into())).collect()
}

/// The value of `key`, a line of yours: in the `.env` of the install folder that the working folder is, else in the
/// environment, as a service has it. `None` for an empty one, and for one that only the shell of Compose knows, which
/// `config check` refuses.
fn line(key: &str) -> Option<String> {
    let value = match lines_here() {
        Some(env) => env.ok()?.get(key).ok()?.to_owned(),
        None => std::env::var(key).ok()?,
    };
    Some(value.trim().to_owned()).filter(|v| !v.is_empty())
}

/// `BIGBROTR_DATA`, the data folder as `.env` names it.
pub(crate) fn data_folder() -> Option<String> {
    line("BIGBROTR_DATA")
}

/// The profile `proxy` puts Caddy, and with it TLS, in front of serve.
pub(crate) fn proxied() -> bool {
    line(PROFILES).is_some_and(|profiles| profile_on(&profiles, PROXY))
}

/// The port where the release `compose.yaml` publishes serve on 127.0.0.1 of the host.
pub(crate) fn http_port() -> String {
    line(HTTP_PORT).unwrap_or_else(|| "7070".to_owned())
}

/// The public name of the installation, while Caddy answers on it.
pub(crate) fn public_name() -> Option<String> {
    line(DOMAIN).filter(|_| proxied())
}

/// Whether Caddy can take `name` as the address of its site: labels of letters, digits and `-`, as DNS has them.
fn is_host_name(name: &str) -> bool {
    let label = |l: &str| {
        let holds = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
        (1..=63).contains(&l.len())
            && l.bytes().all(holds)
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    name.len() <= 253 && name.split('.').all(label)
}

/// Whether `COMPOSE_PROFILES`, as Compose splits it, turns on `profile`.
fn profile_on(profiles: &str, profile: &str) -> bool {
    profiles
        .split(',')
        .any(|p| p.trim() == profile || p.trim() == "*")
}

fn compare(plan: &Plan) -> Result<Installed, Refusal> {
    let machine = &plan.machine;
    let mut stale = plan.changed();
    let (mut foreign, mut unseen) = (Vec::new(), Vec::new());
    for folder in &plan.folders {
        match folder.state(machine.uid)? {
            State::Ready => {}
            State::Missing if stale.is_empty() => {
                // `config env` makes it on the disk of the host, which is no backup of itself.
                let backup = machine.backups() == Some(folder.path.as_str());
                let ask = if backup {
                    " (is its disk mounted?)"
                } else {
                    ""
                };
                stale.push(format!("the folder {} is missing{ask}", folder.path));
            }
            State::Missing => {}
            State::Foreign(owner) => foreign.push((folder.path.clone(), owner)),
            State::Unseen => unseen.push(folder.path.clone()),
        }
    }
    let data = Path::new(&machine.data);
    Ok(Installed {
        stale,
        foreign,
        unseen,
        free: seen(data).then(|| free(data)).flatten(),
        data: machine.data.clone(),
        uid: machine.uid,
        gid: machine.gid,
        hashes: plan.hashes.clone(),
    })
}

/// The bytes that a user of the host can still write on the file system of `path`, or of its nearest folder that is
/// there.
pub(crate) fn free(path: &Path) -> Option<u64> {
    volume(nearest(path)?).map(|volume| volume.free)
}

/// The file system of `path`: the bytes that a user of the host can still write, and its size.
pub(crate) fn volume(path: &Path) -> Option<Volume> {
    let stat = rustix::fs::statvfs(path).ok()?;
    Some(Volume {
        free: stat.f_bavail.checked_mul(stat.f_frsize)?,
        total: stat.f_blocks.checked_mul(stat.f_frsize)?,
    })
}

/// `path`, or the nearest folder above it that is there.
pub(crate) fn nearest(path: &Path) -> Option<&Path> {
    path.ancestors()
        .map(|p| {
            if p.as_os_str().is_empty() {
                Path::new(".")
            } else {
                p
            }
        })
        .find(|p| p.exists())
}

/// Whether `path` is the folder of the host with that name here. In a container that is a path inside the install folder,
/// or one with a mount of its own: the container's own folders go with it, and what is below the mounts of the install
/// folder and of the backup target has another name on the host.
pub(crate) fn seen(path: &Path) -> bool {
    if !Path::new("/.dockerenv").exists() {
        return true;
    }
    let Some(path) = followed(path) else {
        return false;
    };
    if path.is_relative() {
        return !path.components().any(|c| c == Component::ParentDir);
    }
    let of = nearest(&path).and_then(mount_of);
    ["/", "/tmp", ".", FILE_MOUNT]
        .iter()
        .all(|other| of != mount_of(Path::new(other)))
}

/// The number that Linux gives the mount on which `path` is.
pub(crate) fn mount_of(path: &Path) -> Option<u64> {
    let stat = rustix::fs::statx(CWD, path, AtFlags::empty(), StatxFlags::MNT_ID);
    stat.ok().map(|s| s.stx_mnt_id)
}

/// `path` with every link replaced by what it names: a link of the host can name a folder that this container has not.
/// `None`: more links than the 40 that Linux follows, as those that lead in a circle.
fn followed(path: &Path) -> Option<PathBuf> {
    // From its components a path has no `/` at its end, with which a link is followed and not read.
    let mut path: PathBuf = path.components().collect();
    for _ in 0..=40 {
        let link = |at: &Path| Some((at.to_owned(), fs::read_link(at).ok()?));
        let Some((at, target)) = path.ancestors().find_map(link) else {
            return Some(path);
        };
        let below = path.strip_prefix(&at).ok()?;
        path = at.parent()?.join(target).join(below).components().collect();
    }
    None
}

/// The `.env` of the working folder.
fn dot_env() -> Result<DotEnv, Refusal> {
    let text = fs::metadata(ENV).and_then(|m| {
        if m.is_file() {
            fs::read_to_string(ENV)
        } else {
            Err(io::Error::other("it is no regular file"))
        }
    });
    match text {
        Ok(text) => DotEnv::parse(text).map_err(|broken| {
            let (why, fix) = match broken {
                Broken::Line(why) => (
                    why,
                    vec!["correct that line of .env, then run bigbrotr config env".into()],
                ),
                Broken::Marks(why) => (
                    why,
                    vec![
                        "delete what is left of the block from .env, with its marks, and keep your own lines"
                            .into(),
                        WITHOUT_COMPOSE.into(),
                    ],
                ),
            };
            Refusal {
                what: format!(".env cannot be read: {why}"),
                fix,
            }
        }),
        Err(e) if e.kind() == ErrorKind::NotFound && fs::symlink_metadata(ENV).is_ok() => {
            Err(Refusal::new(
                ".env is a link to a file that is not there; the cli service sees only the install folder",
                "put the file itself at .env",
            ))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            Err(no_line(&DotEnv::default(), "BIGBROTR_DATA"))
        }
        Err(e) => Err(Refusal::new(
            format!(".env cannot be read: {e}"),
            "make .env a text file that the user of bigbrotr can read",
        )),
    }
}

/// One read of each input of the working folder.
fn read(toml: Toml) -> Result<Input, Refusal> {
    let env = dot_env()?;
    let owner = owner_in(&env)?;
    let key = Path::new(IDENTITY);
    let npub = crate::key::npub_of(key, owner).map_err(|why| {
        Refusal::new(
            format!("the secret file {IDENTITY} cannot be used: {why}"),
            "bigbrotr key import identity <file>, with your copy of the key",
        )
    })?;
    let there = |name: &str| Path::new("secrets").join(name).is_file();
    let mut read = Vec::new();
    for path in [IDENTITY, "compose.yaml"] {
        read.extend(owner.bytes(Path::new(path)).ok().map(|b| sum(path, &b)));
    }
    // Compose starts no service whose secret file is not there.
    let missing: Vec<String> = GIVEN
        .iter()
        .filter(|name| !there(name))
        .map(|name| format!("secrets/{name}"))
        .collect();
    if !missing.is_empty() {
        return Err(Refusal::new(
            format!("missing: {}", missing.join(", ")),
            "bigbrotr init --secrets",
        ));
    }
    let tokens = Path::new("secrets").join(crate::open::FILE);
    crate::open::read_of(&tokens, owner).map_err(|failure| Refusal {
        what: format!("{}: {}", failure.problem.title, failure.problem.detail),
        fix: failure.problem.fix,
    })?;
    let mut made = Vec::new();
    for name in MADE {
        // Not `there`: a link to a file that is not to be seen from here is the operator's.
        if fs::symlink_metadata(Path::new("secrets").join(name)).is_err() {
            let line = crate::key::random_line().map_err(|e| {
                Refusal::new(
                    format!("the random source of the kernel cannot be read: {e}"),
                    "bigbrotr config env",
                )
            })?;
            made.push((format!("secrets/{name}"), line));
        }
    }
    let mut passwords = BTreeMap::new();
    for user in ["admin"].into_iter().chain(USERS) {
        let file = format!("secrets/ch_{user}");
        // One that this run makes is not there yet.
        let line = match made.iter().find(|(path, _)| *path == file) {
            Some((_, line)) => {
                read.push(sum(&file, line.as_bytes()));
                line.trim_end().to_owned()
            }
            None => {
                let refused = |why: String| {
                    Refusal::new(
                        format!("the secret file {file} cannot be used: {why}"),
                        "bigbrotr init --secrets writes a missing one",
                    )
                };
                let secret = owner.read(Path::new(&file));
                let secret = secret.map_err(|why| refused(why.to_string()))?;
                read.push(sum(&file, secret.bytes()));
                let line = secret.line().map_err(|why| refused(why.to_owned()))?;
                line.to_owned()
            }
        };
        passwords.insert(user, sha256(line.as_bytes()));
    }
    Ok(Input {
        read,
        env,
        toml,
        made,
        passwords,
        npub,
        notify: there("notify_url"),
        heartbeat: there("heartbeat_url"),
        backup_credentials: there("backup_credentials"),
        // Not `exists`: Compose reads a link that this container cannot follow.
        own_compose: fs::symlink_metadata(OVERRIDE).is_ok(),
        cores: crate::machine::cores(),
    })
}

/// The line of `sha256sum` for the file `path` with `bytes`.
fn sum(path: &str, bytes: &[u8]) -> String {
    format!("{}  {path}\n", sha256(bytes))
}

/// The SHA-256 of `bytes` in lower case, as `sha256sum` writes it.
pub(crate) fn sha256(bytes: &[u8]) -> String {
    let mut text = String::new();
    for byte in Sha256::digest(bytes) {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// The refusal of a `.env` with no line for `key`, one of the three that every installation has. Its command adds each of
/// the three that is not there and no other: a second line of a key takes the place of the first.
fn no_line(env: &DotEnv, key: &str) -> Refusal {
    let (mut lines, mut values) = (String::new(), String::new());
    if env.is_open() {
        lines.push_str("\\n");
    }
    let (uid, gid) = if owner::is_root() {
        let (uid, gid) = owner::of_a_new_installation();
        (format!(" {uid}"), format!(" {gid}"))
    } else {
        (" \"$(id -u)\"".to_owned(), " \"$(id -g)\"".to_owned())
    };
    for (key, value, command) in [
        ("BIGBROTR_DATA", "./data", ""),
        (UID, "%s", uid.as_str()),
        (GID, "%s", gid.as_str()),
    ] {
        if env.get(key) == Ok("") {
            let _ = write!(lines, "{key}={value}\\n");
            values.push_str(command);
        }
    }
    Refusal {
        what: format!(".env sets no {key}"),
        fix: vec![
            format!("printf '{lines}'{values} >> .env"),
            "bigbrotr config env".into(),
        ],
    }
}

/// The value of `key` in `.env`; empty without a line.
fn value<'a>(env: &'a DotEnv, key: &str) -> Result<&'a str, Refusal> {
    env.get(key).map_err(|line| {
        Refusal::new(
            format!("line {line} of .env gives {key} a value that only the shell of Docker Compose knows"),
            format!("write the value itself on that line; in single quotes when it holds a $: {key}='…'"),
        )
    })
}

fn id(env: &DotEnv, key: &str) -> Result<u32, Refusal> {
    match value(env, key)? {
        "" => Err(no_line(env, key)),
        text => text.parse().map_err(|_| {
            Refusal::new(
                format!("{key} of .env is not a number"),
                format!("write the number that `id` prints: {key}=1000"),
            )
        }),
    }
}

/// Whom this process gives what it makes in the installation of `env`: only root has to know it.
fn owner_in(env: &DotEnv) -> Result<Owner, Refusal> {
    if !owner::is_root() {
        return Ok(Owner::default());
    }
    Ok(Owner::of(id(env, UID)?, id(env, GID)?))
}

/// `owner_in` of the `.env` of the working folder.
pub(crate) fn owner_here() -> Result<Owner, Refusal> {
    if !owner::is_root() {
        return Ok(Owner::default());
    }
    owner_in(&dot_env()?)
}

impl Machine {
    fn of(env: &DotEnv) -> Result<Machine, Refusal> {
        let value = |key: &str| value(env, key);
        let data = match value("BIGBROTR_DATA")? {
            "" => return Err(no_line(env, "BIGBROTR_DATA")),
            text => text.trim_end_matches('/'),
        };
        // The release compose.yaml writes `<BIGBROTR_DATA>/clickhouse:/var/lib/clickhouse`: a path with a `:` breaks
        // that form, one without `/` or `./` at its start names a volume, and `~` and `..` are folders of the host that
        // the `cli` cannot find from its own.
        let named = data.starts_with('/') || data == "." || data.starts_with("./");
        let above = Path::new(data)
            .components()
            .any(|c| c == Component::ParentDir);
        if !named || above || data.contains(':') {
            return Err(Refusal::new(
                "BIGBROTR_DATA of .env is not a folder that every service can mount",
                "write it as ./<folder> inside the install folder, or as an absolute path, with no .. and no :",
            ));
        }
        let project = match value("COMPOSE_PROJECT_NAME")? {
            "" => "bigbrotr",
            text => text,
        };
        let holds = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b);
        if !project.bytes().all(holds) || project.starts_with(['-', '_']) {
            return Err(Refusal::new(
                "COMPOSE_PROJECT_NAME of .env is no name of a project that Docker Compose takes",
                "write lower-case letters, digits, - and _, the first one a letter or a digit",
            ));
        }
        let backup_url = value(BACKUP_URL)?.to_owned();
        let target = |url| {
            Address::parse(url).map_err(|e| {
                Refusal::new(
                    match e {
                        Error::BackupRefused { reason, .. } => reason,
                        other => other.to_string(),
                    },
                    "correct BIGBROTR_BACKUP_URL in .env: file:///<folder> or s3://<bucket>/<prefix>",
                )
            })
        };
        let backup = Some(backup_url.as_str()).filter(|url| !url.is_empty());
        let backup = backup.map(target).transpose()?;
        let profiles = value(PROFILES)?;
        let domain = match value(DOMAIN)?.trim() {
            _ if !profile_on(profiles, PROXY) => None,
            name if is_host_name(name) => Some(name.to_owned()),
            name => {
                let why = if name.is_empty() {
                    format!("{PROFILES} of .env turns on {PROXY}, and {DOMAIN} is empty")
                } else {
                    format!("{DOMAIN} of .env is no host name, and {PROFILES} turns on {PROXY}")
                };
                return Err(Refusal::new(
                    why,
                    format!(
                        "write the public name of this installation in .env: {DOMAIN}=bigbrotr.example.org"
                    ),
                ));
            }
        };
        let observe = profile_on(profiles, "observe");
        Ok(Machine {
            data: data.to_owned(),
            uid: id(env, UID)?,
            gid: id(env, GID)?,
            backup_url,
            backup,
            instance: value(INSTANCE)?.to_owned(),
            project: project.to_owned(),
            observe,
            domain,
        })
    }

    fn owner(&self) -> Owner {
        Owner::of(self.uid, self.gid)
    }

    /// The folder of a `file://` target.
    fn backups(&self) -> Option<&str> {
        match &self.backup {
            Some(Address::File { folder }) => Some(folder),
            _ => None,
        }
    }

    fn folders(&self) -> Vec<Folder> {
        let data = |name: &str| Folder {
            path: format!("{}/{name}", self.data),
            mode: DATA_MODE,
            owned: true,
        };
        // Mounted into the services that read the free space of the data disk. Nothing is ever in it.
        let disk = Folder {
            path: format!("{}/disk", self.data),
            mode: 0o755,
            owned: false,
        };
        let mut folders = vec![data("clickhouse"), data("postgres"), disk];
        // The service reads your additions from it. It is yours: only made when it is missing.
        let local = |name: &str| Folder {
            path: format!("./local/{name}"),
            mode: 0o755,
            owned: false,
        };
        if self.observe {
            folders.extend([data("prometheus"), local("observe")]);
        }
        if self.domain.is_some() {
            folders.extend([data("caddy"), local("caddy")]);
        }
        folders.extend(self.backups().map(|folder| Folder {
            path: folder.to_owned(),
            mode: DATA_MODE,
            owned: true,
        }));
        folders
    }
}

/// What a run writes for `input`.
fn plan(input: Input) -> Result<Plan, Refusal> {
    let of_the_block =
        |key: &str| [FILES, GENERATED, IDENTITY_NPUB].contains(&key) || key.starts_with(LIMIT);
    if let Some((line, key)) = input.env.sets(of_the_block) {
        return Err(Refusal::new(
            format!(
                "line {line} of .env sets {key} outside the block of config env, which sets it"
            ),
            format!(
                "delete line {line} of .env; settings of Compose of your own go into {OVERRIDE}"
            ),
        ));
    }
    let machine = Machine::of(&input.env)?;
    if matches!(machine.backup, Some(Address::S3 { .. })) && !input.backup_credentials {
        return Err(Refusal::new(
            "BIGBROTR_BACKUP_URL names an s3:// target, and secrets/backup_credentials is missing",
            "write secrets/backup_credentials, mode 0600, one line: <key id> <secret>",
        ));
    }
    let own_lines = input.env.own_lines();
    let env_hash = hash(&own_lines);
    let private = |path: String, text: String| Planned {
        path,
        text,
        mode: PRIVATE,
    };
    let file = |path: &str, text: &str| Planned {
        path: path.to_owned(),
        text: text.to_owned(),
        mode: PUBLIC,
    };
    let of_machine = input.cores;
    let cores = input.toml.config.cores.of(of_machine);
    if cores > of_machine {
        return Err(Refusal::new(
            format!(
                "[resources] cores = {cores} is more than the {of_machine} of this machine: Docker starts no \
                 service with it"
            ),
            format!("write cores = \"auto\", or a number up to {of_machine}"),
        ));
    }
    let databases = databases(&input.toml.config, &machine)?;
    let publish = &input.toml.config.publish;
    let publish_key = publish.key_file.as_deref().filter(|_| publish.enabled);
    let publish_key = publish_key.map(publish_key_name).transpose()?;
    let part = input.toml.split.clickhouse;
    let limits = migrations::Machine {
        clickhouse_share: part,
        cores: Cpus::of(cores).of_clickhouse(),
    };
    let engine: Vec<Planned> = [
        ("applied", include_str!("clickhouse/applied.xml").to_owned()),
        (
            "database",
            include_str!("clickhouse/database.xml").to_owned(),
        ),
        ("listen", include_str!("clickhouse/listen.xml").to_owned()),
        ("logs", include_str!("clickhouse/logs.xml").to_owned()),
        ("machine", machine_xml(part, cores)),
        ("storage", storage_xml(machine.backups().is_some())),
    ]
    .into_iter()
    .map(|(name, text)| file(&format!("deploy/clickhouse/config.d/{name}.xml"), &text))
    // It holds the hash of each password.
    .chain([private(
        "deploy/clickhouse/config.d/access.xml".into(),
        access::xml(limits, |user| input.passwords[user].clone()),
    )])
    .collect();
    let added = Added::of(
        &input,
        &machine,
        cores,
        &databases,
        publish_key.as_deref(),
        &engine,
    );
    let mut files: Vec<Planned> = added
        .roles
        .iter()
        .map(|(service, hash)| {
            let text = role_file(&input.toml.config, *service);
            private(path(*service, hash), text)
        })
        .collect();
    let copies = COPIED.map(|name| format!("{COPIES}/{name}"));
    let copies = copies.into_iter().zip([input.toml.text.clone(), own_lines]);
    files.extend(copies.map(|(path, text)| private(path, text)));
    files.push(private(SHOWN.into(), shown_file(&input.toml.config)));
    files.extend(engine);
    files.extend([
        private(
            "deploy/clickhouse/users.d/users.xml".into(),
            include_str!("clickhouse/users.xml")
                .replace("{admin}", &input.passwords["admin"])
                .replace(
                    "{search_off}",
                    if input.toml.config.search.enabled {
                        ""
                    } else {
                        SEARCH_OFF
                    },
                ),
        ),
        file(
            "deploy/observe/prometheus.yml",
            include_str!("prometheus.yml"),
        ),
        file("deploy/observe/rules/bigbrotr.yml", &rules_file()),
        // The mount point of local/observe: the mount around it is read-only, so Docker cannot make it there.
        file("deploy/observe/local/.keep", ""),
    ]);
    files.extend(machine.domain.iter().map(|domain| {
        let text = include_str!("Caddyfile").replace("{domain}", domain);
        file("deploy/caddy/Caddyfile", &text)
    }));
    files.push(file(COMPOSE, &added.compose_yaml(&input, &env_hash)));
    let block = block(&input, &env_hash);
    let env = input.env.with_block(&block);
    let mut made = vec![
        sum(ENV, env.as_bytes()),
        sum("bigbrotr.toml", input.toml.text.as_bytes()),
    ];
    made.extend(files.iter().map(|f| sum(&f.path, f.text.as_bytes())));
    made.extend(input.read.iter().cloned());
    files.push(private(SUMS.into(), made.concat()));
    files.push(Planned {
        path: WRAPPER.into(),
        text: wrapper(&input, &machine.project),
        mode: PROGRAM,
    });
    // Not in `SUMS` as a file that a run writes: only the run that makes a missing secret has it, and no later one plans it.
    let made = input.made.iter().cloned();
    files.extend(made.map(|(path, line)| private(path, line)));
    let mut folders = machine.folders();
    let own = databases.iter().filter(|(_, own)| *own);
    folders.extend(own.map(|(folder, _)| Folder {
        path: folder.clone(),
        mode: 0o755,
        owned: false,
    }));
    Ok(Plan {
        folders,
        machine,
        files,
        env,
        hashes: added.roles.into_iter().chain(added.engines).collect(),
    })
}

/// The first 8 hex digits of the SHA-256 of `text`, the form of the hash of `bigbrotr.toml`.
fn hash(text: &str) -> String {
    crate::config::hash(text.as_bytes())
}

/// The file of `service` in `deploy/roles/`.
fn path(service: Service, hash: &str) -> String {
    let name = hash.get(..16).unwrap_or(hash);
    format!("{ROLES}/{}.{name}.toml", service.name())
}

/// The lines of the block of `.env`.
fn block(input: &Input, env_hash: &str) -> Vec<String> {
    let mut files = format!("compose.yaml:{COMPOSE}");
    if input.own_compose {
        let _ = write!(files, ":{OVERRIDE}");
    }
    let split = input.toml.split;
    let limit = |service: &str, bytes: u64| format!("{LIMIT}{service}={bytes}");
    // An alert target counts by its name: its content is a credential, and maintain reads it by itself.
    let secrets = hash(&format!(
        "{:?}\nnotify_url {}\nheartbeat_url {}\nidentity_key {}\n",
        input.passwords,
        input.notify,
        input.heartbeat,
        input.npub.as_deref().unwrap_or("none")
    ));
    let mut lines = vec![
        format!("{FILES}={files}"),
        format!(
            "{:<44}# the memory limits in bytes, from memory: bigbrotr config check",
            limit("CLICKHOUSE", split.clickhouse)
        ),
        limit("POSTGRES", split.postgres),
        limit("COLLECT", split.collect),
        limit("CENSUS", split.census),
        limit("MAINTAIN", split.maintain),
        limit("SERVE", split.serve),
    ];
    lines.extend(
        input
            .npub
            .as_ref()
            .map(|npub| format!("{IDENTITY_NPUB}={npub}")),
    );
    lines.push(format!(
        "{GENERATED}={} toml:{} env:{env_hash} secrets:{secrets}",
        env!("CARGO_PKG_VERSION"),
        input.toml.hash()
    ));
    lines
}

/// The text of `WRAPPER` for the Compose project `project`.
fn wrapper(input: &Input, project: &str) -> String {
    let not_with = NOT_WITH.map(|option| match option.strip_prefix("--") {
        Some(_) => format!("{option}|{option}=*"),
        None => format!("{option}*"),
    });
    let there = [
        ("secrets/notify_url", input.notify),
        ("secrets/heartbeat_url", input.heartbeat),
        (IDENTITY, input.npub.is_some()),
        (OVERRIDE, input.own_compose),
    ];
    let there = there.map(|(path, is)| format!("[ {}-e {path} ]", if is { "" } else { "! " }));
    let own = OWN.iter().flat_map(|(_, commands)| *commands);
    let own: Vec<String> = own.map(|command| format!("'{command} '*")).collect();
    include_str!("bigbrotr.sh")
        .replace("@version@", env!("CARGO_PKG_VERSION"))
        .replace("@project@", project)
        .replace("@generated@", GENERATED)
        .replace("@not_with@", &not_with.join("|"))
        .replace("@own@", &own.join("|"))
        .replace("@there@", &there.join(" && "))
        .replace("@placeholder@", crate::init::files::PLACEHOLDER)
}

/// The storage policies that every table names (docs/spec/data.md#conventions) and the disk of a `file://` target.
fn storage_xml(backups: bool) -> String {
    let (disk, allowed) = if backups {
        (
            format!(
                "    <disks><backups><type>local</type><path>{FILE_MOUNT}/</path></backups></disks>\n"
            ),
            "  <backups><allowed_disk>backups</allowed_disk></backups>\n",
        )
    } else {
        (String::new(), "")
    };
    format!(
        "<clickhouse>
  <storage_configuration>
{disk}    <policies>
      <record><volumes><main><disk>default</disk></main></volumes></record>
      <derived><volumes><main><disk>default</disk></main></volumes></derived>
    </policies>
  </storage_configuration>
{allowed}</clickhouse>
"
    )
}

/// The settings of ClickHouse that follow the machine (docs/spec/deploy.md#sizing): as many statements at one time as the
/// parts of the program send, no more merge threads than cores, and with a part of `memory` below 10 GB four at most and
/// small caches. The merge tree counts free slots of the pool, two for
/// each thread: its defaults, 20, 8 and 25, are those of 32 slots, and ClickHouse does not start with one that is over
/// the slots, so each keeps its part. No number of broken parts keeps it from its start: a stop of the host can cut one
/// part for each month of an epoch, and of the merges beside it, and `maintain` tells those from a loss
/// (docs/spec/data.md#unclean-stop).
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

/// The release `compose.yaml`, whose text of an engine is a part of its hash.
const RELEASE: &str = include_str!("release.yaml");

/// The hash of what the engine `name` starts with: its text and that of its network in the release `compose.yaml` with
/// the lines of `.env` that they name, its `keys`, and the files that it reads at its start alone (`texts`; `users.d`
/// is read again while it runs). A change of it makes the container again at the next `docker compose up -d`, as a
/// change of any of these does.
fn engine_hash<'a>(
    input: &Input,
    keys: &Keys,
    name: &str,
    texts: impl Iterator<Item = &'a str>,
) -> String {
    // Each up to the next service or network, with no comment.
    let block = |name: &str| -> Vec<&str> {
        let start = format!("\n  {name}:");
        let text = RELEASE.split_once(&start).map_or("", |(_, rest)| rest);
        let lines = text.lines().enumerate();
        let lines = lines.take_while(|(n, line)| *n == 0 || line.starts_with("    "));
        lines
            .filter_map(|(_, line)| line.split(" #").next())
            .collect()
    };
    let release = [block(name), block("default")].concat().join("\n");
    let named = input
        .env
        .set()
        .filter(|(key, _)| release.contains(&format!("${{{key}")));
    let split = input.toml.split;
    let limit = match name {
        "clickhouse" => split.clickhouse,
        _ => split.postgres,
    };
    let mut hash = Sha256::new();
    hash.update(&release);
    named.for_each(|(key, value)| hash.update(format!("\n{key}={value}")));
    hash.update(format!("\n{limit} {keys:?}"));
    texts.for_each(|text| hash.update(text));
    let hash = hash.finalize();
    hash.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// `text` as a YAML string that Compose passes on as it is.
fn quoted(text: &str) -> String {
    serde_json::Value::from(text).to_string().replace('$', "$$")
}

/// What `deploy/compose.yaml` adds to one service.
#[derive(Debug, Default)]
struct Keys {
    /// The settings in the start command of PostgreSQL.
    settings: Vec<(&'static str, String)>,
    /// How many containers run, where the installation decides it.
    scale: Option<u8>,
    /// The limit of the processor, in hundredths of a core.
    cpus: Option<u64>,
    environment: Vec<String>,
    secrets: Vec<String>,
    volumes: Vec<String>,
}

impl Keys {
    /// The variable `name` with the value of its line of `.env`; none for a blank one.
    fn line(&mut self, name: &str, value: &str) {
        if !value.trim().is_empty() {
            self.environment.push(format!("{name}: {}", quoted(value)));
        }
    }

    /// The file `secrets/<name>`, and the variable that names it to the service.
    fn secret(&mut self, name: &str, variable: &str) {
        self.secrets.push(name.to_owned());
        self.environment
            .push(format!("{variable}: {MOUNTED}/{name}"));
    }
}

/// The mount of a folder of the host. Docker makes a source that is missing, as root: with the backup disk away the
/// archive starts and collects, the backup alone fails on the folder of root, and BackupLate says so.
fn mount(source: &str, target: &str) -> String {
    format!(
        "{{type: bind, source: {}, target: {}, bind: {{create_host_path: true}}}}",
        quoted(source),
        quoted(target)
    )
}

/// The folders of `[census] geo_database` and `asn_database`, each with whether it is one of the install folder. The
/// census gets the folder and not the file: it reads a database again when the user replaced it, and the mount of one
/// file keeps the bytes of the file that a rename put out of its place.
fn databases(config: &Config, machine: &Machine) -> Result<Vec<(String, bool)>, Refusal> {
    // A path that does not start with `/` is one of the install folder, and the census reads it from the root of its
    // container.
    let from_root = |path: &str| -> PathBuf {
        let below = Path::new(path).components();
        let below = below.filter(|c| *c != Component::CurDir);
        Path::new("/").components().chain(below).collect()
    };
    let private = [
        "secrets".to_owned(),
        DEPLOY.to_owned(),
        format!("{}/clickhouse", machine.data),
        format!("{}/postgres", machine.data),
    ];
    let mut folders = Vec::new();
    for (key, file) in [
        ("geo_database", &config.census.geo_database),
        ("asn_database", &config.census.asn_database),
    ] {
        let Some(file) = file else { continue };
        let own = !file.starts_with('/');
        let file = from_root(file);
        let folder = file.parent().unwrap_or(Path::new("/"));
        let hides = PLACES.iter().any(|p| Path::new(p).starts_with(folder));
        let shows = private
            .iter()
            .filter(|p| p.starts_with('/') != own)
            .map(|p| from_root(p))
            .any(|p| p.starts_with(folder) || folder.starts_with(p));
        if hides || shows || file.components().any(|c| c == Component::ParentDir) {
            return Err(Refusal::new(
                format!(
                    "the census cannot be given the folder of [census] {key}: it holds other files of a service"
                ),
                "put the file into a folder of its own, for example geo/ of the install folder, with no .. in its path",
            ));
        }
        let folder = format!("{}{}", if own { "." } else { "" }, folder.display());
        if !folders.contains(&(folder.clone(), own)) {
            folders.push((folder, own));
        }
    }
    Ok(folders)
}

/// The file of `secrets/` that `[census.publish] key_file` names, as the census reads it. A path of another place, and
/// the file of another secret, are refused: the census would not see the first, and must not have the second.
fn publish_key_name(path: &str) -> Result<String, Refusal> {
    let name = Path::new(path)
        .strip_prefix(MOUNTED)
        .ok()
        .and_then(Path::to_str)
        .filter(|name| {
            name.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
        .filter(|name| !OWN_SECRETS.contains(name));
    name.map(str::to_owned).ok_or_else(|| {
        Refusal::new(
            format!(
                "[census.publish] key_file = {} names no key file of its own in secrets/, the one folder of keys \
                 that the census can read",
                serde_json::Value::from(path)
            ),
            format!(
                "put the key into secrets/ under a name of its own, for example nip66_key, and write key_file = \
                 \"{MOUNTED}/nip66_key\""
            ),
        )
    })
}

/// What `deploy/compose.yaml` adds to the release `compose.yaml`: all that depends on the installation and is no memory
/// limit (docs/spec/deploy.md#compose-yaml).
struct Added {
    /// The hash of each role, which the name of its file holds.
    roles: [(Service, String); 4],
    /// The hash of each engine, which its container holds (`engine_hash`).
    engines: [(Service, String); 2],
    /// In the order of the file.
    services: [(&'static str, Keys); 10],
}

impl Added {
    fn of(
        input: &Input,
        machine: &Machine,
        cores: u64,
        databases: &[(String, bool)],
        publish_key: Option<&str>,
        engine: &[Planned],
    ) -> Added {
        let config = &input.toml.config;
        let [
            mut clickhouse,
            mut postgres,
            mut migrate,
            mut collect,
            mut census,
            mut maintain,
            mut serve,
            mut tor,
            mut reader,
            mut cli,
        ] = [(); 10].map(|()| Keys::default());
        let cpus = Cpus::of(cores);
        clickhouse.cpus = Some(cpus.clickhouse);
        collect.cpus = Some(cpus.collect);
        postgres.settings = server_settings(input.toml.split.postgres).into();
        if !config.collects() {
            collect.scale = Some(0);
        }
        if !config.runs_census() {
            census.scale = Some(0);
        }
        if config.networks.contains(&Network::Tor) {
            tor.scale = Some(1);
        }
        for service in [&mut migrate, &mut maintain, &mut reader, &mut cli] {
            service.line(BACKUP_URL, &machine.backup_url);
        }
        for service in [&mut maintain, &mut reader, &mut cli] {
            service.line(INSTANCE, &machine.instance);
        }
        if matches!(machine.backup, Some(Address::S3 { .. })) {
            for service in [&mut migrate, &mut maintain] {
                service.secrets.push("backup_credentials".to_owned());
            }
        }
        let mut targets = Vec::new();
        for (on, secret, variable) in [
            (input.notify, "notify_url", NOTIFY_FILE),
            (input.heartbeat, "heartbeat_url", HEARTBEAT_FILE),
        ] {
            if on {
                maintain.secret(secret, variable);
                targets.push(secret);
            }
        }

        let given = Given {
            backup_url: Some(&machine.backup_url),
            instance: Some(&machine.instance),
            secrets: &targets,
        };
        let roles = crate::config::INSTALLED.map(|s| (s, role_hash(config, s, &given)));
        let of_roles = [&mut collect, &mut census, &mut maintain, &mut serve];
        for ((service, hash), added) in roles.iter().zip(of_roles) {
            added.line(FILE_OF_ROLE, &format!("{}:{MOUNTED_FILE}", service.name()));
            added
                .volumes
                .push(format!("{{<<: *file, source: ./{}}}", path(*service, hash)));
            let keys = input.toml.keys.iter();
            for (_, key) in keys.filter(|(role, _)| *role == service.name()) {
                match key.made() {
                    Some((variable, name)) => added.secret(name, variable),
                    // The role reads its path from its own file, so it needs no variable.
                    None => added.secrets.extend(publish_key.map(str::to_owned)),
                }
            }
        }
        maintain.volumes.push(format!(
            "{{<<: *file, source: ./{COPIES}, target: {COPIES_MOUNTED}}}"
        ));
        for (folder, _) in databases {
            let volume = format!(
                "{{type: bind, source: {}, target: {}, read_only: true, bind: {{create_host_path: true}}}}",
                quoted(folder),
                quoted(folder.trim_start_matches('.'))
            );
            for service in [&mut collect, &mut census] {
                service.volumes.push(volume.clone());
            }
        }
        if let Some(folder) = machine.backups() {
            for service in [&mut clickhouse, &mut migrate, &mut maintain, &mut cli] {
                service.volumes.push(mount(folder, FILE_MOUNT));
            }
        }
        // A data folder outside the install folder is mounted into the cli at its own path, where config env and config
        // check look for it. Not one below a mount that the cli has: Docker would make the place of the mount in it.
        let data = Path::new(&machine.data);
        let texts = engine.iter().map(|f| f.text.as_str());
        let of_clickhouse = engine_hash(input, &clickhouse, "clickhouse", texts);
        clickhouse.line(APPLIED, &of_clickhouse);
        let of_postgres = engine_hash(input, &postgres, "postgres", std::iter::empty());
        postgres.settings.push((SETTING, of_postgres.clone()));
        let engines = [
            (Service::Clickhouse, of_clickhouse),
            (Service::Postgres, of_postgres),
        ];
        let hashes = roles.iter().chain(&engines);
        let hashes: Vec<String> = hashes
            .map(|(s, hash)| format!("{}:{hash}", s.name()))
            .collect();
        reader.line(ROLE_HASHES, &hashes.join(" "));
        if data.is_absolute() && ![INSTALL, FILE_MOUNT].iter().any(|m| data.starts_with(m)) {
            cli.volumes.push(mount(&machine.data, &machine.data));
        }
        Added {
            roles,
            engines,
            services: [
                ("clickhouse", clickhouse),
                ("postgres", postgres),
                ("migrate", migrate),
                ("collect", collect),
                ("census", census),
                ("maintain", maintain),
                ("serve", serve),
                ("tor", tor),
                ("reader", reader),
                ("cli", cli),
            ],
        }
    }

    fn compose_yaml(&self, input: &Input, env_hash: &str) -> String {
        let mut text = format!(
            "# {COMPOSE} · generated by bigbrotr config env {} · bigbrotr.toml {} · .env {env_hash} · do not edit\n\
             x-file: &file {{type: bind, target: {MOUNTED_FILE}, read_only: true, bind: {{create_host_path: false}}}}\n\
             services:\n",
            env!("CARGO_PKG_VERSION"),
            input.toml.hash()
        );
        for (name, service) in &self.services {
            let mut keys = String::new();
            if !service.settings.is_empty() {
                let settings = service.settings.iter();
                let settings: String = settings
                    .map(|(name, value)| format!(", -c, {name}={value}"))
                    .collect();
                let _ = writeln!(keys, "    command: [postgres{settings}]");
            }
            if let Some(cpus) = service.cpus {
                let _ = writeln!(keys, "    cpus: {}.{:02}", cpus / 100, cpus % 100);
            }
            if let Some(scale) = service.scale {
                let _ = writeln!(keys, "    scale: {scale}");
            }
            let mut list = |key: &str, mark: &str, lines: &[String]| {
                if !lines.is_empty() {
                    let _ = writeln!(keys, "    {key}:");
                }
                for line in lines {
                    let _ = writeln!(keys, "      {mark}{line}");
                }
            };
            list("environment", "", &service.environment);
            list("secrets", "- ", &service.secrets);
            list("volumes", "- ", &service.volumes);
            if !keys.is_empty() {
                let _ = write!(text, "  {name}:\n{keys}");
            }
        }
        // Each secret that the release `compose.yaml` does not name.
        let secrets = self.services.iter().flat_map(|(_, s)| &s.secrets);
        let secrets: BTreeSet<&String> = secrets.collect();
        if !secrets.is_empty() {
            text.push_str("secrets:\n");
        }
        for secret in secrets {
            let _ = writeln!(text, "  {secret}: {{file: ./secrets/{secret}}}");
        }
        text
    }
}

impl Planned {
    /// Whether the file is there with these bytes and no right beyond its mode.
    fn is_there(&self) -> bool {
        let path = Path::new(&self.path);
        fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.mode() & 0o777 & !self.mode == 0)
            && fs::read(path).is_ok_and(|bytes| bytes == self.text.as_bytes())
    }
}

/// What a bind source is now.
enum State {
    Ready,
    Missing,
    /// Owned by this uid.
    Foreign(u32),
    /// A folder of the host that is not mounted here.
    Unseen,
}

impl Folder {
    /// Where this folder of the host is here. The `cli` has the one of a `file://` target at `/backups`, from the
    /// `deploy/compose.yaml` that is there before a run: after a change of the target it is still the earlier one.
    fn here(&self) -> Option<&Path> {
        let (path, target) = (Path::new(&self.path), Path::new(FILE_MOUNT));
        if seen(path) {
            return Some(path);
        }
        let mounted = mount_of(target).is_some_and(|m| Some(m) != mount_of(Path::new("/")));
        let line = mount(&self.path, FILE_MOUNT);
        let from_it = || fs::read_to_string(COMPOSE).is_ok_and(|text| text.contains(&line));
        (mounted && from_it()).then_some(target)
    }

    fn state(&self, uid: u32) -> Result<State, Refusal> {
        if followed(Path::new(&self.path)).is_none() {
            return Err(Refusal::new(
                format!(
                    "Linux cannot follow the links of the folder {}: they lead in a circle, or are more than 40",
                    self.path
                ),
                "make each of these links name a folder, or put the folder itself there",
            ));
        }
        let Some(here) = self.here() else {
            return Ok(State::Unseen);
        };
        Ok(match fs::metadata(here) {
            Ok(m) if self.owned && m.uid() != uid => State::Foreign(m.uid()),
            Ok(_) => State::Ready,
            Err(_) => State::Missing,
        })
    }
}

impl Plan {
    /// What differs from the files that are there, by the inputs that the block of `.env` recorded.
    fn changed(&self) -> Vec<String> {
        let current = fs::read_to_string(ENV)
            .ok()
            .and_then(|text| DotEnv::parse(text).ok());
        let Some(old) = current.as_ref().and_then(DotEnv::block_lines) else {
            return vec!["config env has not run in this folder".into()];
        };
        let Ok(planned) = DotEnv::parse(self.env.clone()) else {
            return Vec::new();
        };
        let new = planned.block_lines().unwrap_or_default();
        let inputs = |lines: &[&str]| -> Vec<String> {
            let line = lines.iter().find_map(|l| l.strip_prefix(GENERATED));
            line.unwrap_or_default()
                .trim_start_matches('=')
                .split_whitespace()
                .map(str::to_owned)
                .collect()
        };
        let (was, now) = (inputs(&old), inputs(&new));
        let what = [
            "bigbrotr has another version",
            "bigbrotr.toml changed",
            "your lines of .env changed",
            "a password of ClickHouse, identity_key, notify_url or heartbeat_url in secrets/ changed",
        ];
        let missing = |f: &&Planned| !Path::new(&f.path).exists();
        let secrets = self.files.iter().filter(|f| f.path.starts_with("secrets/"));
        let secrets = secrets.filter(missing);
        let missing: Vec<String> = secrets.map(|f| format!("{} is missing", f.path)).collect();
        // A password that this run makes is no change of a file.
        let made = !missing.is_empty();
        let mut changed: Vec<String> = what
            .iter()
            .enumerate()
            .filter(|(i, _)| was.get(*i) != now.get(*i) && !(made && *i == 3))
            .map(|(_, what)| (*what).to_owned())
            .chain(missing)
            .collect();
        if changed.is_empty() && old != new {
            let own = |lines: &[&str]| {
                lines
                    .iter()
                    .any(|l| l.starts_with(FILES) && l.ends_with(OVERRIDE))
            };
            changed.push(match (own(&old), own(&new)) {
                (false, true) => format!("{OVERRIDE} is new"),
                (true, false) => format!("{OVERRIDE} is gone"),
                _ => "the block of .env was edited".to_owned(),
            });
        }
        if changed.is_empty() {
            let edited = self.files.iter().filter(|f| !f.is_there());
            let edited: Vec<&Planned> = edited.collect();
            changed = match edited[..] {
                // It names the bytes of the files that a run reads, and of those the block names all but this one.
                [f] if f.path == SUMS && Path::new(SUMS).is_file() => {
                    vec!["compose.yaml changed".to_owned()]
                }
                _ => edited
                    .iter()
                    .map(|f| match Path::new(&f.path).exists() {
                        true => format!("{} is not the generated file", f.path),
                        false => format!("{} is missing", f.path),
                    })
                    .collect(),
            };
        }
        changed
    }
}

/// What a run that could not end leaves (docs/spec/deploy.md#one-run).
pub(crate) const KEPT: &str = "the running roles keep their files, and the generated files are stale until a run of config env ends";

/// A file or a folder that could not be written: the roles run on, on the files they have.
fn not_written(what: &str, e: &io::Error, fix: String) -> Failure {
    Failure::new(
        Class::Runtime,
        ProblemType::Config,
        format!("{what} was not written"),
        format!("{e}; {KEPT}"),
        vec![fix],
    )
}

/// Who runs it: an installation, or `init`, whose backup target may still wait for its credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Run {
    First,
    Again,
}

/// `config env`: every check first, then the folders, the files of `deploy/`, and the block of `.env` last. `file` reads
/// and checks `bigbrotr.toml`: under the lock, as every other read.
pub(crate) fn write(
    run: Run,
    file: impl Fn() -> Result<Toml, Failure>,
) -> Result<Written, Failure> {
    let ready = || -> Result<(Plan, PathBuf, Written), Failure> {
        let toml = file()?;
        if !toml.is_of_this_folder() {
            return Err(Refusal::new(
                "the file of -c is not the bigbrotr.toml of this folder, from which the files of the services come, or it \
                 was written again during this run",
                "bigbrotr -c ./bigbrotr.toml config env",
            )
            .into());
        }
        let mut input = read(toml)?;
        input.backup_credentials |= run == Run::First;
        let plan = plan(input)?;
        let (env, folders) = plan.check()?;
        Ok((plan, env, folders))
    };
    // The lock is on deploy/, so a refused run has to be refused before it makes that folder.
    if !Path::new(DEPLOY).is_dir() {
        let (plan, ..) = ready()?;
        let machine = &plan.machine;
        let made = machine.owner().make(Path::new(DEPLOY), 0o755);
        made.map_err(|e| not_written(DEPLOY, &e, chown(machine.uid, machine.gid, DEPLOY)))?;
    }
    let deploy = |e: &io::Error| {
        let me = rustix::process::geteuid().as_raw();
        let gid = rustix::process::getegid().as_raw();
        not_written(DEPLOY, e, chown(me, gid, DEPLOY))
    };
    let lock = File::open(DEPLOY).map_err(|e| deploy(&e))?;
    lock.lock().map_err(|e| deploy(&e))?;

    let (plan, env_path, mut written) = ready()?;
    let give = |path: &str| chown(plan.machine.uid, plan.machine.gid, path);
    let owner = plan.machine.owner();
    for path in std::mem::take(&mut written.folders) {
        let folder = plan.folders.iter().find(|f| f.path == path);
        let mode = folder.map_or(DATA_MODE, |f| f.mode);
        owner.make(Path::new(&path), mode).map_err(|e| {
            let own = install(&plan.machine, std::slice::from_ref(&path));
            not_written(&format!("the folder {path}"), &e, own)
        })?;
        written.folders.push(path);
    }
    for file in plan.files.iter().filter(|f| !f.is_there()) {
        let path = Path::new(&file.path);
        let done = path
            .parent()
            .map_or(Ok(()), |folder| owner.make(folder, 0o755))
            .and_then(|()| replace(path, file.text.as_bytes(), file.mode, owner));
        done.map_err(|e| not_written(&file.path, &e, give(DEPLOY)))?;
        written.files.push(file.path.clone());
    }
    let current = fs::read_to_string(&env_path).map_err(|e| not_written(ENV, &e, give(ENV)))?;
    if current != plan.env {
        // An editor that saved the file since the read has its lines in it.
        let read = DotEnv::parse(current.clone()).map(|now| now.own_lines());
        if read != DotEnv::parse(plan.env.clone()).map(|env| env.own_lines()) {
            return Err(not_written(
                ENV,
                &io::Error::other("it changed while config env ran"),
                "bigbrotr config env".into(),
            ));
        }
        let mode = fs::metadata(&env_path).map_or(PUBLIC, |m| m.mode() & 0o777);
        replace(&env_path, plan.env.as_bytes(), mode, owner)
            .map_err(|e| not_written(ENV, &e, give(ENV)))?;
        written.files.push(ENV.to_owned());
    }
    Ok(written)
}

/// The command that makes `folders` with their owner and mode on the host.
fn install(machine: &Machine, folders: &[String]) -> String {
    let words: Vec<_> = folders.iter().map(|f| shell_word(f)).collect();
    format!(
        "sudo install -d -m 700 -o {} -g {} {}",
        machine.uid,
        machine.gid,
        words.join(" ")
    )
}

impl Plan {
    /// Every check that needs no write: the uid, the owner of each bind source, and that `.env` takes a write. Gives
    /// the place of `.env` with its links followed, the folders to make and those that are not to be seen from here.
    fn check(&self) -> Result<(PathBuf, Written), Failure> {
        let machine = &self.machine;
        let me = rustix::process::geteuid().as_raw();
        let owner = machine.owner();
        if me != machine.uid && !owner.is_another() {
            return Err(Refusal::new(
                format!(
                    "config env runs as uid {me}, and BIGBROTR_UID of .env is {}, which has to own what it writes",
                    machine.uid
                ),
                format!("sudo -u '#{}' bigbrotr config env", machine.uid),
            )
            .into());
        }
        let no_link = |path: &str, fix: String| match owner.link(Path::new(path)) {
            None => Ok(()),
            Some(link) => {
                let link = link.display();
                Err(Refusal::new(
                    format!("{link} is a symbolic link, which config env does not follow as root"),
                    fix,
                ))
            }
        };
        for path in self.files.iter().map(|f| f.path.as_str()).chain([ENV]) {
            let fix = format!("sudo -u '#{}' bigbrotr config env", machine.uid);
            no_link(path, fix)?;
        }
        let mut written = Written {
            project: machine.project.clone(),
            ..Written::default()
        };
        for folder in &self.folders {
            let state = folder.state(machine.uid)?;
            // Nothing is made in a folder that is ready; for each other one, root would, or runs the printed command.
            if !matches!(state, State::Ready) {
                let fix = "put a folder in place of the link, or name in .env the folder itself";
                no_link(&folder.path, fix.into())?;
            }
            match state {
                State::Ready => {}
                State::Missing => written.folders.push(folder.path.clone()),
                State::Unseen => written.unseen.push(folder.path.clone()),
                State::Foreign(owner) => {
                    return Err(foreign(&folder.path, owner, machine.uid, machine.gid).into());
                }
            }
        }
        if !written.unseen.is_empty() {
            written.make = Some(install(machine, &written.unseen));
        }
        let env = fs::canonicalize(ENV)
            .and_then(|path| OpenOptions::new().write(true).open(&path).map(|_| path))
            .map_err(|e| not_written(ENV, &e, "let the user of bigbrotr write .env".into()))?;
        // The new `.env` is made beside the old one.
        let folder = env.parent().unwrap_or(Path::new("/"));
        rustix::fs::access(folder, rustix::fs::Access::WRITE_OK).map_err(|e| {
            let folder = match crate::key::shown(folder) {
                here if here.is_empty() => ".".to_owned(),
                other => shell_word(&other).into_owned(),
            };
            let fix = format!("sudo chown {}:{} {folder}", machine.uid, machine.gid);
            not_written(ENV, &e.into(), fix)
        })?;
        Ok((env, written))
    }
}

/// Puts `bytes` at `path`: a new file beside it, on disk, then a rename, so a reader has the old file or the new one,
/// whole. The name begins with a dot, which ClickHouse and Prometheus do not read; under the lock no other run uses it.
pub(crate) fn replace(path: &Path, bytes: &[u8], mode: u32, owner: Owner) -> io::Result<()> {
    let place = owner.place(path)?;
    let path = place.path();
    let folder = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let new = folder.join(format!(".{name}.new"));
    match fs::remove_file(&new) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(PRIVATE)
        .open(&new)?;
    let done = file
        .write_all(bytes)
        .and_then(|()| file.set_permissions(Permissions::from_mode(mode)))
        .and_then(|()| owner.give(&file))
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&new, path))
        .and_then(|()| File::open(folder)?.sync_all());
    if done.is_err() {
        let _ = fs::remove_file(&new);
    }
    done
}

#[cfg(test)]
mod tests;
