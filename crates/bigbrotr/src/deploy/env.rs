//! What `config env` generates (docs/spec/deploy.md#compose): `deploy/`, the marked block of `.env` and the bind folders,
//! from `bigbrotr.toml`, the operator's lines of `.env` and the names of the files in `secrets/`. `plan` decides every
//! byte and does nothing; `write` does it; `installed` compares it with what is there, for `config check`, `status` and
//! `doctor`. The install folder is the working folder, as in the `cli` service.

use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use bigbrotr_core::doc::ProblemType;
use bigbrotr_core::shell_word;
use bigbrotr_store::ops::backup::target::{Address, FILE_MOUNT};
use rustix::fs::{AtFlags, CWD, StatxFlags};
use sha2::{Digest, Sha256};

use super::dotenv::{Broken, DotEnv};
use super::owner::{self, Owner};
use crate::alerts::notify::{HEARTBEAT_FILE, NOTIFY_FILE};
use crate::alerts::rules_file::rules_file;
use crate::cli::{Class, Failure};
use crate::config::{CENSUS, GB, IDENTITY_NPUB, Split};

const ENV: &str = ".env";
const DEPLOY: &str = "deploy";
const COMPOSE: &str = "deploy/compose.yaml";
/// The operator's own Compose file (docs/spec/deploy.md#compose-override).
const OVERRIDE: &str = "compose.override.yaml";
/// The keys of the block of `.env`; the limits are `<LIMIT><SERVICE>`.
const FILES: &str = "COMPOSE_FILE";
/// The user of every service.
const UID: &str = "BIGBROTR_UID";
const GID: &str = "BIGBROTR_GID";
/// The public part of the identity key, the name that the read commands give to this installation.
const LIMIT: &str = "BIGBROTR_MEM_";
/// The lines of the operator that put Caddy in front of serve (docs/spec/deploy.md#compose-override).
const PROFILES: &str = "COMPOSE_PROFILES";
const DOMAIN: &str = "BIGBROTR_DOMAIN";
const PROXY: &str = "proxy";
const GENERATED: &str = "BIGBROTR_GENERATED";
/// The identity key of the installation, from the install folder.
pub(crate) const IDENTITY: &str = "secrets/identity_key";

/// The place of the install folder in the `cli` service.
const WORK: &str = "/work";
/// `config env` in a container of its own. It needs no Compose, which reads no file without the limits of the block.
const WITHOUT_COMPOSE: &str = concat!(
    "docker run --rm --user \"$(id -u):$(id -g)\" -v \"$PWD:/work\" -w /work ghcr.io/bigbrotr/bigbrotr:",
    env!("CARGO_PKG_VERSION"),
    " -c bigbrotr.toml config env"
);

/// The memory below which ClickHouse gets the overlay of docs/spec/deploy.md#sizing.
const SMALL: u64 = 16 * GB;
/// The mode of a data folder (docs/spec/deploy.md#data-folder).
const DATA_MODE: u32 = 0o700;
/// A file that holds the hash of a password is for its owner alone, as which ClickHouse runs.
const PRIVATE: u32 = 0o600;
const PUBLIC: u32 = 0o644;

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

/// `memory` of `bigbrotr.toml` and its parts.
pub(crate) type Shares = (u64, Split);

/// What a run reads, each file once.
struct Input {
    env: DotEnv,
    /// The hash of `bigbrotr.toml`, as `config check` prints it.
    toml: String,
    memory: u64,
    split: Split,
    /// The SHA-256 of the password in `secrets/ch_admin`, in hex.
    admin: String,
    /// The npub of `secrets/identity_key`; `None`: no key file.
    npub: Option<String>,
    notify: bool,
    heartbeat: bool,
    backup_credentials: bool,
    own_compose: bool,
}

/// The facts of the machine in the operator's lines of `.env`.
struct Machine {
    /// `BIGBROTR_DATA` without a `/` at its end.
    data: String,
    uid: u32,
    gid: u32,
    backup: Option<Address>,
    /// The profile `observe` is on.
    observe: bool,
}

/// Every byte that a run writes.
struct Plan {
    machine: Machine,
    /// In the order of the writes: `deploy/compose.yaml` names the files before it.
    files: Vec<Planned>,
    folders: Vec<Folder>,
    /// The whole `.env`, written last.
    env: String,
}

struct Planned {
    path: &'static str,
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
}

impl Installed {
    /// The refusal of one entry of `foreign`.
    pub(crate) fn owned_by(&self, (folder, owner): &(String, u32)) -> Refusal {
        foreign(folder, *owner, self.uid, self.gid)
    }
}

fn foreign(folder: &str, owner: u32, uid: u32, gid: u32) -> Refusal {
    Refusal::new(
        format!("the folder {folder} is owned by uid {owner}, not by BIGBROTR_UID {uid}"),
        chown(uid, gid, folder),
    )
}

fn chown(uid: u32, gid: u32, path: &str) -> String {
    format!("sudo chown -R {uid}:{gid} {}", shell_word(path))
}

/// Whether the file whose hash is `toml` is the `bigbrotr.toml` of the working folder, which the services mount. A file
/// that cannot be read here (a link of the host, seen from the container) does not say no.
fn of_this_folder(toml: &str) -> bool {
    fs::read("bigbrotr.toml").map_or(true, |bytes| crate::config::hash(&bytes) == toml)
}

/// The state of the install folder that the working folder is, for the file with the hash `toml` and the shares
/// `memory`. `None`:
/// it is none, because it has no `.env` that sets `BIGBROTR_DATA`, or the file checked is another one than its own.
pub(crate) fn installed(toml: &str, memory: Shares) -> Option<Result<Installed, Refusal>> {
    (is_install_folder() && of_this_folder(toml)).then(|| compare(&plan(read(toml, memory)?)?))
}

/// The working folder has a `.env` that sets `BIGBROTR_DATA`.
pub(crate) fn is_install_folder() -> bool {
    let Ok(env) = fs::read(ENV) else {
        return false;
    };
    let env = String::from_utf8_lossy(&env).into_owned();
    // A `.env` that cannot be read as one still says that this is an install folder.
    DotEnv::parse(env.clone()).map_or_else(
        |_| env.contains("BIGBROTR_DATA"),
        |env| env.get("BIGBROTR_DATA") != Ok(""),
    )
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
    let value = if is_install_folder() {
        let env = DotEnv::parse(fs::read_to_string(ENV).ok()?).ok()?;
        env.get(key).ok()?.to_owned()
    } else {
        std::env::var(key).ok()?
    };
    Some(value.trim().to_owned()).filter(|v| !v.is_empty())
}

/// The profile `proxy` puts Caddy, and with it TLS, in front of serve.
pub(crate) fn proxied() -> bool {
    line(PROFILES).is_some_and(|profiles| profile_on(&profiles, PROXY))
}

/// The public name of the installation, while Caddy answers on it.
pub(crate) fn public_name() -> Option<String> {
    line(DOMAIN).filter(|_| proxied())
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
                stale.push(format!("the folder {} is missing", folder.path));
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
    })
}

/// The bytes that a user of the host can still write on the file system of `path`, or of its nearest folder that is
/// there.
pub(crate) fn free(path: &Path) -> Option<u64> {
    let stat = rustix::fs::statvfs(nearest(path)?).ok()?;
    stat.f_bavail.checked_mul(stat.f_frsize)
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
fn read(toml: &str, (memory, split): Shares) -> Result<Input, Refusal> {
    let env = dot_env()?;
    let admin = Path::new("secrets/ch_admin");
    let password = |why: String| {
        Refusal::new(
            format!("the secret file {} cannot be used: {why}", admin.display()),
            "bigbrotr init --secrets writes a missing one; its file rules: docs/spec/security.md#secrets",
        )
    };
    let owner = owner_in(&env)?;
    let secret = owner.read(admin).map_err(|why| password(why.to_string()))?;
    let line = secret.line().map_err(|why| password(why.to_owned()))?;
    let key = Path::new(IDENTITY);
    let npub = crate::key::npub_of(key, owner).map_err(|why| {
        Refusal::new(
            format!("the secret file {IDENTITY} cannot be used: {why}"),
            "bigbrotr key import identity <file>, with your copy of the key; its file rules: \
             docs/spec/security.md#secrets",
        )
    })?;
    let there = |name: &str| Path::new("secrets").join(name).is_file();
    Ok(Input {
        env,
        toml: toml.to_owned(),
        memory,
        split,
        admin: sha256(line.as_bytes()),
        npub,
        notify: there("notify_url"),
        heartbeat: there("heartbeat_url"),
        backup_credentials: there("backup_credentials"),
        // Not `exists`: Compose reads a link that this container cannot follow.
        own_compose: fs::symlink_metadata(OVERRIDE).is_ok(),
    })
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
        let backup = match value("BIGBROTR_BACKUP_URL")? {
            "" => None,
            url => Some(Address::parse(url).map_err(|e| {
                Refusal::new(
                    e.to_string(),
                    "correct BIGBROTR_BACKUP_URL in .env (docs/spec/deploy.md#backup)",
                )
            })?),
        };
        let profiles = value(PROFILES)?;
        if profile_on(profiles, PROXY) && value(DOMAIN)?.trim().is_empty() {
            return Err(Refusal::new(
                format!("{PROFILES} of .env turns on {PROXY}, and {DOMAIN} is empty"),
                format!(
                    "write the public name of this installation in .env: {DOMAIN}=bigbrotr.example.org"
                ),
            ));
        }
        let observe = profile_on(profiles, "observe");
        Ok(Machine {
            data: data.to_owned(),
            uid: id(env, UID)?,
            gid: id(env, GID)?,
            backup,
            observe,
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
        let mut folders = vec![data("clickhouse"), data("postgres")];
        if self.observe {
            folders.push(data("prometheus"));
            // Prometheus reads your rules from it. It is yours: only made when it is missing.
            folders.push(Folder {
                path: "./local/observe".into(),
                mode: 0o755,
                owned: false,
            });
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
    let env_hash = hash(&input.env.own_lines());
    let file = |path, text: &str| Planned {
        path,
        text: text.to_owned(),
        mode: PUBLIC,
    };
    let small = input.memory < SMALL;
    let files = vec![
        file(
            "deploy/clickhouse/config.d/database.xml",
            include_str!("clickhouse/database.xml"),
        ),
        file(
            "deploy/clickhouse/config.d/listen.xml",
            include_str!("clickhouse/listen.xml"),
        ),
        file(
            "deploy/clickhouse/config.d/logs.xml",
            include_str!("clickhouse/logs.xml"),
        ),
        file(
            "deploy/clickhouse/config.d/memory.xml",
            if small {
                include_str!("clickhouse/memory.xml")
            } else {
                "<clickhouse></clickhouse>\n"
            },
        ),
        file(
            "deploy/clickhouse/config.d/storage.xml",
            &storage_xml(machine.backups().is_some()),
        ),
        Planned {
            path: "deploy/clickhouse/users.d/users.xml",
            text: include_str!("clickhouse/users.xml").replace("{admin}", &input.admin),
            mode: PRIVATE,
        },
        file(
            "deploy/observe/prometheus.yml",
            include_str!("prometheus.yml"),
        ),
        file("deploy/observe/rules/bigbrotr.yml", &rules_file()),
        // The mount point of local/observe: the mount around it is read-only, so Docker cannot make it there.
        file("deploy/observe/local/.keep", ""),
        file(COMPOSE, &compose_yaml(&input, &machine, &env_hash)),
    ];
    let env = input.env.with_block(&block(&input, &env_hash));
    Ok(Plan {
        folders: machine.folders(),
        machine,
        files,
        env,
    })
}

/// The first 8 hex digits of the SHA-256 of `text`, the form of the hash of `bigbrotr.toml`.
fn hash(text: &str) -> String {
    crate::config::hash(text.as_bytes())
}

/// The lines of the block of `.env`.
fn block(input: &Input, env_hash: &str) -> Vec<String> {
    let mut files = format!("compose.yaml:{COMPOSE}");
    if input.own_compose {
        let _ = write!(files, ":{OVERRIDE}");
    }
    let split = input.split;
    let limit = |service: &str, bytes: u64| format!("{LIMIT}{service}={bytes}");
    // An alert target counts by its name: its content is a credential, and maintain reads it by itself.
    let secrets = hash(&format!(
        "{}\nnotify_url {}\nheartbeat_url {}\nidentity_key {}\n",
        input.admin,
        input.notify,
        input.heartbeat,
        input.npub.as_deref().unwrap_or("none")
    ));
    let mut lines = vec![
        format!("{FILES}={files}"),
        format!(
            "{:<44}# the memory limits in bytes, from memory (config.md#shares)",
            limit("CLICKHOUSE", split.clickhouse)
        ),
        limit("POSTGRES", split.postgres),
        limit("COLLECT", split.collect),
        limit("CENSUS", CENSUS),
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
        input.toml
    ));
    lines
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

/// `text` as a YAML string that Compose passes on as it is.
fn quoted(text: &str) -> String {
    serde_json::Value::from(text).to_string().replace('$', "$$")
}

/// What `deploy/compose.yaml` adds to a service.
#[derive(Default)]
struct Service {
    environment: Vec<String>,
    secrets: Vec<&'static str>,
    volumes: Vec<String>,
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

/// `deploy/compose.yaml`: what depends on the installation and is no memory limit (docs/spec/deploy.md#compose-yaml).
fn compose_yaml(input: &Input, machine: &Machine, env_hash: &str) -> String {
    let [mut clickhouse, mut migrate, mut maintain, mut cli] = [(); 4].map(|()| Service::default());
    if let Some(folder) = machine.backups() {
        for service in [&mut clickhouse, &mut migrate, &mut maintain, &mut cli] {
            service.volumes.push(mount(folder, FILE_MOUNT));
        }
    }
    if matches!(machine.backup, Some(Address::S3 { .. })) {
        for service in [&mut migrate, &mut maintain] {
            service.secrets.push("backup_credentials");
        }
    }
    for (on, secret, variable) in [
        (input.notify, "notify_url", NOTIFY_FILE),
        (input.heartbeat, "heartbeat_url", HEARTBEAT_FILE),
    ] {
        if on {
            maintain.secrets.push(secret);
            maintain
                .environment
                .push(format!("{variable}: /run/secrets/{secret}"));
        }
    }
    // A data folder outside the install folder is mounted into the cli at its own path, where config env and config
    // check look for it. Not one below a mount that the cli has: Docker would make the place of the mount in it.
    let data = Path::new(&machine.data);
    if data.is_absolute() && ![WORK, FILE_MOUNT].iter().any(|m| data.starts_with(m)) {
        cli.volumes.push(mount(&machine.data, &machine.data));
    }

    let mut text = format!(
        "# {COMPOSE} · generated by bigbrotr config env {} · bigbrotr.toml {} · .env {env_hash} · do not edit\n",
        env!("CARGO_PKG_VERSION"),
        input.toml
    );
    let mut services = String::new();
    for (name, service) in [
        ("clickhouse", &clickhouse),
        ("migrate", &migrate),
        ("maintain", &maintain),
        ("cli", &cli),
    ] {
        let mut keys = String::new();
        let mut list = |key: &str, mark: &str, lines: &[String]| {
            if !lines.is_empty() {
                let _ = writeln!(keys, "    {key}:");
            }
            for line in lines {
                let _ = writeln!(keys, "      {mark}{line}");
            }
        };
        list("environment", "", &service.environment);
        let secrets: Vec<String> = service.secrets.iter().map(|s| (*s).to_owned()).collect();
        list("secrets", "- ", &secrets);
        list("volumes", "- ", &service.volumes);
        if !keys.is_empty() {
            let _ = write!(services, "  {name}:\n{keys}");
        }
    }
    text.push_str(if services.is_empty() {
        "services: {}\n"
    } else {
        "services:\n"
    });
    text.push_str(&services);
    if !maintain.secrets.is_empty() {
        text.push_str("secrets:\n");
        for secret in &maintain.secrets {
            let _ = writeln!(text, "  {secret}: {{file: ./secrets/{secret}}}");
        }
    }
    text
}

impl Planned {
    /// Whether the file is there with these bytes and no right beyond its mode.
    fn is_there(&self) -> bool {
        let path = Path::new(self.path);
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
            "secrets/ch_admin, identity_key, notify_url or heartbeat_url changed",
        ];
        let mut changed: Vec<String> = what
            .iter()
            .enumerate()
            .filter(|(i, _)| was.get(*i) != now.get(*i))
            .map(|(_, what)| (*what).to_owned())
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
            changed.extend(edited.map(|f| format!("{} is not the generated file", f.path)));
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
/// and checks `bigbrotr.toml` and gives its hash and its shares: under the lock, as every other read.
pub(crate) fn write(
    run: Run,
    file: impl Fn() -> Result<(String, Shares), Failure>,
) -> Result<Written, Failure> {
    let ready = || -> Result<(Plan, PathBuf, Written), Failure> {
        let (toml, memory) = file()?;
        if !of_this_folder(&toml) {
            return Err(Refusal::new(
                "the file of -c is not the bigbrotr.toml of this folder, which the services read",
                "bigbrotr -c ./bigbrotr.toml config env",
            )
            .into());
        }
        let mut input = read(&toml, memory)?;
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
        let path = Path::new(file.path);
        let done = path
            .parent()
            .map_or(Ok(()), |folder| owner.make(folder, 0o755))
            .and_then(|()| replace(path, file.text.as_bytes(), file.mode, owner));
        done.map_err(|e| not_written(file.path, &e, give(DEPLOY)))?;
        written.files.push(file.path.to_owned());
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
        for path in self.files.iter().map(|f| f.path).chain([ENV]) {
            let fix = format!("sudo -u '#{}' bigbrotr config env", machine.uid);
            no_link(path, fix)?;
        }
        let mut written = Written::default();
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
