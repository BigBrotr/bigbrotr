//! The files of `secrets/`: one secret each, for its owner alone. `apply` makes what is missing and never replaces one
//! that is there. No message shows a byte of one.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use bigbrotr_serve::tokens::{self, Scope};
use bigbrotr_store::migrations::access::USERS;

use super::{Refusal, SECRETS, sha256, user};
use crate::key::random;

pub(crate) const IDENTITY: &str = "identity_key";
pub(crate) const TOKENS: &str = "serve_tokens";
/// The password that PostgreSQL has in its own data since its first start: a new file would not be that one.
const POSTGRES: &str = "pg_bigbrotr";

/// The files of `secrets/` that have a use of their own.
pub(crate) const OWN: [&str; 15] = [
    "ch_admin",
    "ch_collect",
    "ch_census",
    "ch_reader",
    "ch_reader_public",
    POSTGRES,
    "pg_reader",
    "serve_cookie_key",
    TOKENS,
    IDENTITY,
    "probe_key",
    "nip85_key",
    "backup_credentials",
    "notify_url",
    "heartbeat_url",
];
/// How many of them every installation has; a person adds the others. The identity key is the tenth: `init` makes it, and
/// nothing makes another by itself, as people know the installation by it.
const EVERY: usize = 9;

/// `secrets/<name>`
pub(crate) fn path(name: &str) -> PathBuf {
    Path::new(SECRETS).join(name)
}

/// A person put it there, or `init` or `apply` made it. Also a link to a file that is not seen from here.
pub(crate) fn is_there(name: &str) -> bool {
    std::fs::symlink_metadata(path(name)).is_ok()
}

/// The files that every installation has and this folder has not.
pub(crate) fn missing() -> Vec<&'static str> {
    OWN[..EVERY]
        .iter()
        .copied()
        .filter(|name| !is_there(name))
        .collect()
}

/// What a new file `name` has in it.
pub(crate) fn new(name: &str) -> io::Result<Vec<u8>> {
    match name {
        IDENTITY => crate::key::new_file(),
        TOKENS => random::<24>().map(|bytes| {
            tokens::line(tokens::OPS, &bytes, tokens::UNLIMITED, Scope::Ops).into_bytes()
        }),
        _ => crate::key::random_line().map(String::into_bytes),
    }
}

/// What the files of the engines take from `secrets/`. No `Debug`: it has new secrets.
pub(crate) struct Read {
    /// The missing files that this run makes.
    pub(crate) new: Vec<(String, Vec<u8>)>,
    /// The SHA-256 of the password of each user of ClickHouse.
    pub(crate) passwords: BTreeMap<&'static str, String>,
    /// The public name of the identity key.
    pub(crate) npub: Option<String>,
}

impl Read {
    /// What the file `name` has, or gets by this run. Nothing of one that cannot be read: who needs it has refused it.
    pub(crate) fn bytes(&self, name: &str) -> Vec<u8> {
        let new = self.new.iter().find(|(made, _)| made == name);
        new.map_or_else(
            || std::fs::read(path(name)).unwrap_or_default(),
            |(_, bytes)| bytes.clone(),
        )
    }
}

/// Reads them, and makes the content of those that are missing. `has_record`: PostgreSQL has its data already.
pub(crate) fn read(has_record: bool) -> Result<Read, Refusal> {
    let owner = super::owner();
    let missing = missing();
    if has_record && missing.contains(&POSTGRES) {
        return Err(Refusal::new(
            format!("secrets/{POSTGRES} is missing, and the database here has its password"),
            format!("put your copy of it back: secrets/{POSTGRES}, mode 0600"),
        ));
    }
    let made = missing
        .into_iter()
        .map(|name| Ok((name.to_owned(), new(name)?)));
    let made: io::Result<Vec<_>> = made.collect();
    let new = made.map_err(|e| {
        Refusal::new(
            format!("the random source of the kernel cannot be read: {e}"),
            crate::settings::APPLY,
        )
    })?;
    let refused = |name: &str, why: String| {
        let (uid, gid) = user();
        let file = path(name).display().to_string();
        Refusal {
            what: format!("the secret file {file} cannot be used: {why}"),
            fix: vec![
                format!("sudo chown {uid}:{gid} {file}"),
                format!("chmod 600 {file}"),
            ],
        }
    };
    let mut passwords = BTreeMap::new();
    for user in ["admin"].into_iter().chain(USERS) {
        let name = format!("ch_{user}");
        let hash = match new.iter().find(|(made, _)| *made == name) {
            Some((_, line)) => sha256(line.trim_ascii_end()),
            None => {
                let secret = owner.read(&path(&name));
                let secret = secret.map_err(|why| refused(&name, why.to_string()))?;
                let line = secret
                    .line()
                    .map_err(|why| refused(&name, why.to_owned()))?;
                sha256(line.as_bytes())
            }
        };
        passwords.insert(user, hash);
    }
    if !new.iter().any(|(name, _)| name == TOKENS) {
        crate::open::read_of(&path(TOKENS), owner).map_err(|failure| Refusal {
            what: format!("{}: {}", failure.problem.title, failure.problem.detail),
            fix: failure.problem.fix,
        })?;
    }
    let npub = crate::key::npub_of(&path(IDENTITY), owner).map_err(|why| {
        Refusal::new(
            format!("the secret file secrets/{IDENTITY} cannot be used: {why}"),
            "bigbrotr key import identity <file>, with your copy of the key",
        )
    })?;
    Ok(Read {
        new,
        passwords,
        npub,
    })
}
