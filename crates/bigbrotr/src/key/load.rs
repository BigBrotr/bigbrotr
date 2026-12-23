//! The one loader of the key files (docs/spec/security.md#secrets): `config check` and the start of a role read them
//! here, under the file rules, the key format and the one separation rule. A message names a file, a rule or an npub,
//! never a byte of a secret.

use std::path::{Path, PathBuf};

use bigbrotr_core::sign::{SecretKey, Signer};
use bigbrotr_store::migrations::secret::{Refused, read_secret};

use super::{npub, parse_key, shown};
use crate::config::Finding;

/// The folder of the Compose secrets in a role. The `cli` service has the same files in `BIGBROTR_SECRETS_DIR`.
const MOUNTED: &str = "/run/secrets";

/// A key file of an installation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyFile {
    Identity,
    /// The file of `[census.publish] key_file`.
    Publish,
    Probe,
}

impl KeyFile {
    pub(crate) const ALL: [KeyFile; 3] = [KeyFile::Identity, KeyFile::Publish, KeyFile::Probe];

    /// As `bigbrotr key new` takes it; the key of `key_file` is the user's own, which no command makes.
    pub(crate) fn word(self) -> &'static str {
        match self {
            KeyFile::Identity => "identity",
            KeyFile::Publish => "key_file",
            KeyFile::Probe => "probe",
        }
    }

    /// In a sentence.
    fn named(self) -> &'static str {
        match self {
            KeyFile::Identity => "the identity key",
            KeyFile::Publish => "the key of [census.publish] key_file",
            KeyFile::Probe => "the probe key",
        }
    }

    /// Where its file is: the path that its variable names, else the one that `bigbrotr key new` writes. A `key_file`
    /// under `/run/secrets`, the path that the census sees, is the file of that name in `BIGBROTR_SECRETS_DIR`.
    /// `None`: a `key_file` that is not set.
    pub(super) fn path(
        self,
        key_file: Option<&str>,
        env: impl Fn(&str) -> Option<String>,
    ) -> Option<PathBuf> {
        let set = |name: &str| env(name).filter(|value| !value.trim().is_empty());
        let folder =
            PathBuf::from(set("BIGBROTR_SECRETS_DIR").unwrap_or_else(|| MOUNTED.to_owned()));
        let made = |variable: &str, name: &str| {
            Some(set(variable).map_or_else(|| folder.join(name), PathBuf::from))
        };
        match self {
            KeyFile::Identity => made("BIGBROTR_IDENTITY_KEY_FILE", "identity_key"),
            KeyFile::Probe => made("BIGBROTR_PROBE_KEY_FILE", "probe_key"),
            KeyFile::Publish => key_file.map(|path| {
                Path::new(path)
                    .strip_prefix(MOUNTED)
                    .map_or_else(|_| path.into(), |name| folder.join(name))
            }),
        }
    }

    /// Why there is no key when no file is at `path`, and what makes one.
    fn missing(self, path: &Path) -> String {
        match self {
            KeyFile::Identity => {
                "BIGBROTR_IDENTITY_KEY_FILE names no file of it; make one: bigbrotr key new identity".into()
            }
            KeyFile::Probe => {
                "BIGBROTR_PROBE_KEY_FILE names no file of it; make one: bigbrotr key new probe".into()
            }
            KeyFile::Publish => format!(
                "there is no file {}; put it there, or remove key_file to sign with the identity key",
                shown(path)
            ),
        }
    }
}

/// A value of the file that needs a key.
#[derive(Debug)]
pub(crate) struct Need {
    pub(crate) file: KeyFile,
    /// The role that signs with it, and what for.
    pub(crate) role: &'static str,
    pub(crate) purpose: &'static str,
    /// The error of a key that cannot be used; its message is the value: `write_probe = true`.
    pub(crate) error: Finding,
}

impl Need {
    fn error(&self, why: &str) -> Finding {
        let mut error = self.error.clone();
        error.message = format!("{} needs {}, and {why}", error.message, self.file.named());
        error
    }
}

/// The keys that the values of a file need, and the `key_file` of the file.
#[derive(Debug, Default)]
pub(crate) struct Needs {
    pub(crate) all: Vec<Need>,
    pub(crate) key_file: Option<String>,
}

/// The keys that a role signs with; `Signer` shows its npub only.
#[derive(Debug, Default)]
pub(crate) struct Keys(Vec<(KeyFile, Signer)>);

impl Keys {
    /// Logs the npub of each key, so a new key is visible in the log of its role (docs/spec/census.md#keys).
    pub(crate) fn log(&self) {
        for (file, signer) in &self.0 {
            let npub = super::npub_text(signer.public_key());
            tracing::info!(key = file.word(), npub, "key loaded");
        }
    }

    /// The key of `file`, when a value of the role needs it.
    pub(crate) fn take(&mut self, file: KeyFile) -> Option<Signer> {
        let at = self.0.iter().position(|(held, _)| *held == file)?;
        Some(self.0.swap_remove(at).1)
    }
}

impl Needs {
    /// The keys that the values need, for a role: with none it opens no file.
    pub(crate) fn of_role(
        &self,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Keys, Vec<Finding>> {
        if self.all.is_empty() {
            return Ok(Keys::default());
        }
        self.load(env)
    }

    /// The keys that the values need, each from its file, once every two key files that are there hold two keys: a role
    /// also reads a key file that it does not sign with when it is given one, only to compare. `Err`: each value whose
    /// key cannot be used, and each two files with one key. A file that no value needs and that breaks a rule is no
    /// error: nothing signs with it.
    pub(crate) fn load(&self, env: impl Fn(&str) -> Option<String>) -> Result<Keys, Vec<Finding>> {
        let mut errors = Vec::new();
        let mut held: Vec<(KeyFile, SecretKey)> = Vec::new();
        for file in KeyFile::ALL {
            let Some(path) = file.path(self.key_file.as_deref(), &env) else {
                continue;
            };
            match read(file, &path) {
                Ok(key) => {
                    let equal = held.iter().filter(|(_, other)| *other == key);
                    errors.extend(equal.map(|(other, _)| self.one_key(*other, file, &key)));
                    held.push((file, key));
                }
                Err(why) => {
                    errors.extend(self.needing(file).map(|need| need.error(&why)));
                }
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        held.retain(|(file, _)| self.needing(*file).next().is_some());
        Ok(Keys(
            held.into_iter()
                .map(|(file, key)| (file, Signer::from(key)))
                .collect(),
        ))
    }

    fn needing(&self, file: KeyFile) -> impl Iterator<Item = &Need> {
        self.all.iter().filter(move |need| need.file == file)
    }

    /// The error of one key in two files, at the line of a value that needs one of them.
    fn one_key(&self, a: KeyFile, b: KeyFile, key: &SecretKey) -> Finding {
        let why = match b {
            KeyFile::Probe => {
                "a relay that allow-lists this installation would answer \"open\" to the probe; make a new one: \
                 bigbrotr key new probe"
            }
            _ => "remove key_file: with none the identity key signs",
        };
        let at = self.needing(b).chain(self.needing(a)).next();
        let mut error = at.map_or_else(
            || Finding {
                key: match b {
                    KeyFile::Probe => "census.write_probe".into(),
                    _ => "census.publish.key_file".into(),
                },
                line: None,
                column: None,
                rule: String::new(),
                message: String::new(),
            },
            |need| need.error.clone(),
        );
        error.rule = "key-separation".into();
        error.message = format!(
            "{} and {} are one key, {}: {why}",
            a.named(),
            b.named(),
            npub(key)
        );
        error
    }
}

/// The key of the file at `path`; `Err` says what is wrong with it and how to mend it.
fn read(file: KeyFile, path: &Path) -> Result<SecretKey, String> {
    let bad = |why: String| format!("{} cannot be used: {why}", shown(path));
    let secret = read_secret(path).map_err(|why| match why {
        Refused::Missing => file.missing(path),
        Refused::Mode(_) => bad(format!("{why}; run: chmod 600 {}", shown(path))),
        _ => bad(why.to_string()),
    })?;
    parse_key(secret.bytes())
        .map(|(key, _)| key)
        .map_err(|why| {
            bad(format!(
                "{why}; a key file holds one line, nsec1… or 64 hex characters"
            ))
        })
}
