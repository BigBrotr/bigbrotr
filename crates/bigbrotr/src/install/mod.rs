//! An installation is a folder: `bigbrotr.toml` and `secrets/` are a person's, and `bigbrotr apply` makes the rest from
//! them. `made` says what each file has in it, `apply` writes them and stops before a surprise, and here stands what
//! other commands ask about the folder.

pub(crate) mod apply;
pub(crate) mod host;
pub(crate) mod made;
pub(crate) mod owner;
pub(crate) mod secrets;
mod template;
#[cfg(test)]
mod tests;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use bigbrotr_core::service::Service;
use bigbrotr_core::shell_word;
use bigbrotr_store::applied;
use bigbrotr_store::ops::doctor::WrongFolder;
use bigbrotr_store::save::{COPIED, COPIES};
use sha2::{Digest, Sha256};

use self::owner::Owner;
use crate::cli::Failure;
use crate::settings::{self, File, Finding, Settings};

/// The file of a person.
pub(crate) const FILE: &str = "bigbrotr.toml";
pub(crate) const SECRETS: &str = "secrets";
/// What `apply` made, beside `COMPOSE` and the command `WRAPPER`.
pub(crate) const MADE: &str = "deploy";
pub(crate) const COMPOSE: &str = "compose.yaml";
/// A person's own changes of it, which Docker Compose reads by itself.
pub(crate) const OVERRIDE: &str = "compose.override.yaml";
pub(crate) const WRAPPER: &str = "bigbrotr";
pub(crate) const README: &str = "README.md";
/// The settings as the services read them: no comment of a person, as `serve` is reached from outside.
pub(crate) const RUNNING: &str = "deploy/settings/bigbrotr.toml";
/// In its folder: the hash of each service, a line for each.
const HASHES: &str = "applied";

/// For the owner alone, as which every service runs: a hash of a password, a relay with a secret path.
pub(crate) const PRIVATE: u32 = 0o600;
pub(crate) const PUBLIC: u32 = 0o644;
const PROGRAM: u32 = 0o755;

/// Given by `./bigbrotr` to a command in the service `reader`, which does not see the folder: bigbrotr.toml is another
/// than the one of the last `apply`.
pub(crate) const EDITED: &str = "BIGBROTR_EDITED";

/// Why nothing was written. It shows no value that can hold a secret.
#[derive(Debug)]
pub(crate) struct Refusal {
    pub(crate) what: String,
    /// The steps to take, in their order.
    pub(crate) fix: Vec<String>,
}

impl Refusal {
    pub(crate) fn new(what: impl Into<String>, fix: impl Into<String>) -> Refusal {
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

/// The copy of `FILE` that the last `apply` used. A backup holds it, and the next `apply` compares with it.
pub(crate) fn last() -> PathBuf {
    Path::new(COPIES).join(COPIED)
}

/// The settings of the last `apply`; `None`: there was none, or this program cannot read its file.
pub(crate) fn last_settings() -> Option<Settings> {
    let file = File::read(&last());
    (!file.is_missing).then(|| file.sound().ok()).flatten()
}

/// The working folder is an installation.
pub(crate) fn is_here() -> bool {
    Path::new(FILE).is_file() && Path::new(MADE).is_dir()
}

/// The SHA-256 of `bytes` in lower case, as `sha256sum` writes it.
pub(crate) fn sha256(bytes: &[u8]) -> String {
    let mut text = String::new();
    for byte in Sha256::digest(bytes) {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// The user and the group of the installation: who has its `secrets/`, or for a new one who makes it.
pub(crate) fn user() -> (u32, u32) {
    use std::os::unix::fs::MetadataExt;
    let of_folder = std::fs::metadata(SECRETS).ok();
    let of_folder = of_folder
        .map(|m| (m.uid(), m.gid()))
        .filter(|(uid, _)| *uid != 0);
    of_folder.unwrap_or_else(owner::of_a_new_installation)
}

/// Whom this process gives what it makes here.
pub(crate) fn owner() -> Owner {
    let (uid, gid) = user();
    Owner::of(uid, gid)
}

/// Whose the key file `path` is, and whom `bigbrotr key` gives it.
pub(crate) fn owner_of_key(path: &Path) -> Owner {
    match is_of_here(path) {
        true => owner(),
        false => Owner::default(),
    }
}

/// `path` is a file in `secrets/` of the installation here, there or not.
pub(crate) fn is_of_here(path: &Path) -> bool {
    let real = |path: &Path| std::fs::canonicalize(path).ok();
    let folder = path.parent().and_then(real);
    is_here() && folder.is_some() && folder == real(Path::new(SECRETS))
}

/// The hash of each service, as the last `apply` wrote them beside the settings at `settings`.
fn hashes(settings: &Path) -> Vec<(String, String)> {
    let text = std::fs::read_to_string(settings.with_file_name(HASHES)).unwrap_or_default();
    let lines = text.lines().filter_map(|line| line.split_once(' '));
    lines
        .map(|(name, hash)| (name.to_owned(), hash.to_owned()))
        .collect()
}

/// The settings that the services run on, for `status` and `doctor`, and whether bigbrotr.toml has changed since.
/// `None`: no `apply` made this file.
pub(crate) fn file(path: &Path) -> Option<applied::File> {
    let hashes = hashes(path);
    if hashes.is_empty() {
        return None;
    }
    let file = File::read(path);
    let of = |service: Service| {
        let one = hashes.iter().find(|(name, _)| name == service.name());
        one.map_or(String::new(), |(_, hash)| hash.clone())
    };
    Some(applied::File {
        path: path.display().to_string(),
        hash: (!file.is_missing).then(|| sha256(file.text.as_bytes())),
        error: file.errors.first().map(|error| error.message.clone()),
        installed: Some(applied::Installed {
            collect: of(Service::Collect),
            census: of(Service::Census),
            serve: of(Service::Serve),
            maintain: of(Service::Maintain),
            clickhouse: of(Service::Clickhouse),
            postgres: of(Service::Postgres),
            current: !is_edited(),
        }),
    })
}

fn is_edited() -> bool {
    if is_here() {
        return std::fs::read(FILE).ok() != std::fs::read(last()).ok();
    }
    crate::env(EDITED).is_some()
}

/// The folders in which a service cannot write, because they belong to another user, for `doctor`.
pub(crate) fn wrong_folders() -> Vec<WrongFolder> {
    let Some(settings) = last_settings().filter(|_| is_here()) else {
        return Vec::new();
    };
    let folders = made::folders(&settings);
    let user = user();
    let wrong = folders.iter().filter_map(|folder| {
        let refusal = folder.foreign(user)?;
        Some(WrongFolder {
            path: folder.path.clone(),
            detail: refusal.what,
            fix: refusal.fix,
        })
    });
    wrong.collect()
}

/// The command that gives `path` to the user of the installation.
fn chown((uid, gid): (u32, u32), path: &str) -> String {
    format!("sudo chown -R {uid}:{gid} {}", shell_word(path))
}

/// What `apply` and `init` say of a file with errors: all of them, and that nothing was written.
pub(crate) fn refused(path: &Path, errors: &[Finding]) -> Failure {
    let mut failure = settings::refused(path, errors);
    failure.problem.detail.push_str("\nnothing was written");
    failure
}
