//! The one loader of the key files (docs/spec/security.md#secrets): `config check` and the start of a role read them
//! here, under the file rules, the key format and the one separation rule. A message names a file, a rule or an npub,
//! never a byte of a secret.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use bigbrotr_core::PubKey;
use bigbrotr_core::nip19::{Input, decode};
use bigbrotr_core::shell_word;
use bigbrotr_core::sign::{Nip85Secret, RANK_ALGORITHM, SecretKey, Signer, derive_service_key};
use bigbrotr_store::migrations::secret::Refused;

use super::{npub_text, parse_key, shown};
use crate::config::{Finding, IDENTITY_NPUB};

/// The folder of the Compose secrets in a role. The `cli` service has the same files in `BIGBROTR_SECRETS_DIR`.
pub(crate) const MOUNTED: &str = "/run/secrets";

/// A key file of an installation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyFile {
    Identity,
    /// The file of `[census.publish] key_file`.
    Publish,
    Probe,
    /// The NIP-85 secret, which never signs: the service key of a view is derived from it
    /// (docs/spec/nip85.md#service-key).
    Nip85,
}

impl KeyFile {
    pub(crate) const ALL: [KeyFile; 4] = [
        KeyFile::Identity,
        KeyFile::Publish,
        KeyFile::Probe,
        KeyFile::Nip85,
    ];

    /// As `bigbrotr key new` takes it; the key of `key_file` is the user's own, which no command makes.
    pub(crate) fn word(self) -> &'static str {
        match self {
            KeyFile::Identity => "identity",
            KeyFile::Publish => "key_file",
            KeyFile::Probe => "probe",
            KeyFile::Nip85 => "nip85",
        }
    }

    /// In a sentence.
    fn named(self) -> &'static str {
        match self {
            KeyFile::Identity => "the identity key",
            KeyFile::Publish => "the key of [census.publish] key_file",
            KeyFile::Probe => "the probe key",
            KeyFile::Nip85 => "the NIP-85 secret",
        }
    }

    /// The variable that names its file, and the name that `bigbrotr key new` gives it in `secrets/`. `None`: `key_file`
    /// says which file it is.
    pub(crate) fn made(self) -> Option<(&'static str, &'static str)> {
        match self {
            KeyFile::Identity => Some(("BIGBROTR_IDENTITY_KEY_FILE", "identity_key")),
            KeyFile::Probe => Some(("BIGBROTR_PROBE_KEY_FILE", "probe_key")),
            KeyFile::Nip85 => Some(("BIGBROTR_NIP85_KEY_FILE", "nip85_key")),
            KeyFile::Publish => None,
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
        match self.made() {
            Some((variable, name)) => {
                Some(set(variable).map_or_else(|| folder.join(name), PathBuf::from))
            }
            None => key_file.map(|path| {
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
            KeyFile::Nip85 => {
                "BIGBROTR_NIP85_KEY_FILE names no file of it; make one: bigbrotr key new nip85".into()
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

/// The keys that the values of a file need, and what in the file says which keys they are.
#[derive(Debug, Default)]
pub(crate) struct Needs {
    pub(crate) all: Vec<Need>,
    pub(crate) key_file: Option<String>,
    /// The hash of `[rank] seeds`, which names the view of the service key; `None` with no seeds.
    pub(crate) view: Option<[u8; 32]>,
}

/// The keys that a role signs with; `Signer` shows its npub only. For `KeyFile::Nip85` it is the service key of the view.
#[derive(Debug, Default)]
pub(crate) struct Keys {
    signers: Vec<(KeyFile, Signer)>,
    nip85: Option<Nip85Secret>,
}

impl Keys {
    /// Logs the npub of each key, so a new key is visible in the log of its role (docs/spec/census.md#keys).
    pub(crate) fn log(&self) {
        for (file, signer) in &self.signers {
            let npub = super::npub_text(signer.public_key());
            tracing::info!(key = file.word(), npub, "key loaded");
        }
    }

    /// The key of `file`, when a value of the role needs it.
    pub(crate) fn take(&mut self, file: KeyFile) -> Option<Signer> {
        let at = self.signers.iter().position(|(held, _)| *held == file)?;
        Some(self.signers.swap_remove(at).1)
    }

    /// The secret of every service key, when a value of the role needs it: the one of the view that a change of the
    /// seeds ended signs its end (docs/spec/nip85.md#signing).
    pub(crate) fn nip85(&mut self) -> Option<Nip85Secret> {
        self.nip85.take()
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
    /// key cannot be used, and each two files with one key; the service key of the view counts as one of them. Two
    /// secrets of one npub are one key. A file that no value needs and that breaks a rule is no error: nothing signs
    /// with it.
    pub(crate) fn load(&self, env: impl Fn(&str) -> Option<String>) -> Result<Keys, Vec<Finding>> {
        let mut errors = Vec::new();
        let mut held: Vec<(KeyFile, PubKey)> = Vec::new();
        let mut signers: Vec<(KeyFile, Signer)> = Vec::new();
        let mut nip85 = None;
        for file in KeyFile::ALL {
            let Some(path) = file.path(self.key_file.as_deref(), &env) else {
                continue;
            };
            match read(file, &path) {
                Ok(key) => {
                    let mut apart = |key: PubKey, name: &str| {
                        let equal = held.iter().filter(|(_, other)| *other == key);
                        errors
                            .extend(equal.map(|(other, _)| self.one_key(*other, file, name, key)));
                    };
                    let public = key.public_key();
                    apart(public, file.named());
                    let signer = match file {
                        // The secret never signs: with no view there is no signer.
                        KeyFile::Nip85 => {
                            let view = self.view.as_ref();
                            let service = view.and_then(|view| service_key(&key, view));
                            if let Some(service) = &service {
                                apart(service.public_key(), "the service key of the ranking");
                            }
                            nip85 = self.needing(file).next().map(|_| Nip85Secret::from(&key));
                            service
                        }
                        _ => Some(Signer::from(key)),
                    };
                    held.push((file, public));
                    signers.extend(signer.map(|signer| (file, signer)));
                }
                Err(why) => {
                    errors.extend(self.needing(file).map(|need| need.error(&why)));
                }
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        signers.retain(|(file, _)| self.needing(*file).next().is_some());
        Ok(Keys { signers, nip85 })
    }

    fn needing(&self, file: KeyFile) -> impl Iterator<Item = &Need> {
        self.all.iter().filter(move |need| need.file == file)
    }

    /// The error of one key in two files, at the line of a value that needs one of them; `name`: the key of `b`.
    fn one_key(&self, a: KeyFile, b: KeyFile, name: &str, key: PubKey) -> Finding {
        let why = match b {
            KeyFile::Probe => {
                "a relay that allow-lists this installation would answer \"open\" to the probe; make a new one: \
                 bigbrotr key new probe"
            }
            KeyFile::Nip85 => {
                "an assertion of the ranking would speak for the other name; make a new secret: bigbrotr key new nip85"
            }
            _ => "remove key_file: with none the identity key signs",
        };
        let at = self.needing(b).chain(self.needing(a)).next();
        let mut error = at.map_or_else(
            || Finding {
                key: match b {
                    KeyFile::Probe => "census.write_probe".into(),
                    KeyFile::Nip85 => "rank.publish.enabled".into(),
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
            "{} and {name} are one key, {}: {why}",
            a.named(),
            npub_text(key)
        );
        error
    }
}

/// The service key of `view` by this build (docs/spec/nip85.md#service-key); `None` only when no counter byte gives a key,
/// which no input is known for.
pub(super) fn service_key(secret: &SecretKey, view: &[u8; 32]) -> Option<Signer> {
    derive_service_key(&Nip85Secret::from(secret), RANK_ALGORITHM, view).ok()
}

/// The public key of the identity key of this installation, when its file is there and passes the rules.
pub(crate) fn identity(env: impl Fn(&str) -> Option<String>) -> Option<PubKey> {
    let path = KeyFile::Identity.path(None, env)?;
    let key = read(KeyFile::Identity, &path).ok()?;
    Some(key.public_key())
}

/// The identity key, for a command that does what a role does with it; `Err`: why its file cannot be used.
pub(crate) fn identity_signer(env: impl Fn(&str) -> Option<String>) -> Result<Signer, String> {
    // Its path never misses.
    let path = KeyFile::Identity.path(None, env).unwrap_or_default();
    read(KeyFile::Identity, &path).map(Signer::from)
}

/// The public identity key as `config env` writes it into `.env`, for a role that does not hold the file.
pub(crate) fn identity_npub(env: impl Fn(&str) -> Option<String>) -> Option<PubKey> {
    match decode(env(IDENTITY_NPUB)?.trim()).ok()? {
        Input::Author(key) => Some(key),
        _ => None,
    }
}

/// The mode of `file`, as `0600`, with the `[census.publish] key_file` of the file; `None`: there is none.
pub(crate) fn file_mode(
    file: KeyFile,
    key_file: Option<&str>,
    env: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let path = file.path(key_file, env)?;
    let file = std::fs::metadata(path).ok()?;
    Some(super::mode(file.mode() & 0o777))
}

/// The key of the file at `path`; `Err` says what is wrong with it and how to mend it.
fn read(file: KeyFile, path: &Path) -> Result<SecretKey, String> {
    let bad = |why: String| format!("{} cannot be used: {why}", shown(path));
    let owner = crate::deploy::owner_of_key(path).map_err(|why| bad(why.what))?;
    let secret = owner.read(path).map_err(|why| match why {
        Refused::Missing => file.missing(path),
        Refused::Mode(_) => bad(format!(
            "{why}; run: chmod 600 {}",
            shell_word(&shown(path))
        )),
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
