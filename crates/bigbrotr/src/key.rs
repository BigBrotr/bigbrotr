//! The key files (docs/spec/security.md#secrets), each read by the one loader of the secret files
//! (`migrations::secret`): `parse_key`, the key file format (docs/spec/census.md#keys); `load`, the keys that the
//! values of `bigbrotr.toml` need; and the commands `key show`, `key new` and `key import identity`
//! (docs/spec/cli.md#key). No output, error or log holds a byte of a secret: a key is shown as its npub, a file by its
//! path and its mode.

mod load;

use std::fmt;
use std::fs::{File, OpenOptions, Permissions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use bigbrotr_core::PubKey;
use bigbrotr_core::doc::ProblemType;
use bigbrotr_core::nip19::{self, Input, nsec};
use bigbrotr_core::shell_word;
use bigbrotr_core::sign::{RANK_ALGORITHM, SecretKey, Signer};
use bigbrotr_jobs::io::in_cli_service;
use bigbrotr_store::migrations::secret::{Refused, most, read_secret};
use rustix::fs::OFlags;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::cli::{
    Action, COPY_OR_GIVE, Class, Confirm, Failure, Global, KeyCmd, NewKey, Out, Style, out_of_sight,
};
use crate::date::{Date, unix_ms};
use crate::deploy::owner::Owner;
use crate::render::form::minute;
use crate::render::inert::inert;
use crate::render::screen::{Screen, WIDTH, width, words};
pub(crate) use load::{
    KeyFile, Keys, MOUNTED, Need, Needs, file_mode, identity, identity_npub, identity_signer,
};

/// The one mode of a file that a key command writes.
const KEY_MODE: u32 = 0o600;

const OFF_HOST: &str = "keep a copy off this host: it is never in a backup";
/// The warning of a replaced identity key that no question gave.
const ALLOW_LISTED: &str =
    "relays that allow-listed the old key (paid or member relays) must be told the new npub";
/// How a role reads a new key: only the content of a file changed, so Compose alone would make no container again.
const RESTART: &str =
    "restart the roles that use it: docker compose up -d --force-recreate collect census";
/// The same for the first or another probe key. `config env` stopped at `write_probe = true` while there was no key.
const PROBE_ON: &str = "start the probe with it: \
     bigbrotr config env && docker compose up -d --force-recreate census";
const PROBE_OFF: &str = "the census uses it once [census] write_probe = true";
/// The same for the NIP-85 secret.
const NIP85_ON: &str = "publish with it: \
     bigbrotr config env && docker compose up -d --force-recreate maintain";
const NIP85_OFF: &str = "publishing starts only with [rank.publish] enabled = true";
/// The warning of a replaced NIP-85 secret.
const NEW_SERVICE: &str =
    "every service key is new: readers of the old one must change their kind 10040";
const NEVER_SIGNS: &str = "it never signs";

/// The form of a key file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form {
    Nsec,
    Hex,
}

impl Form {
    fn as_str(self) -> &'static str {
        match self {
            Form::Nsec => "nsec",
            Form::Hex => "hex",
        }
    }
}

/// Why a key file is not in the key format. The text names the rule, never a byte of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BadKey {
    NotText,
    Empty,
    Lines,
    Space,
    Npub,
    MixedCase,
    HexLength(usize),
    Neither,
    Nsec(nip19::Bad),
    Range,
}

impl fmt::Display for BadKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BadKey::NotText => f.write_str("not UTF-8 text"),
            BadKey::Empty => f.write_str("empty"),
            BadKey::Lines => f.write_str("more than one line"),
            BadKey::Space => f.write_str("a space or a control character in the line"),
            BadKey::Npub => {
                f.write_str("an npub, a public key: the file holds the secret key, nsec1… or 64 hex characters")
            }
            BadKey::MixedCase => f.write_str("upper and lower case letters in one key"),
            BadKey::HexLength(n) => write!(f, "{n} hex characters, not 64"),
            BadKey::Neither => f.write_str("neither nsec1… nor 64 hex characters"),
            BadKey::Nsec(bad) => write!(f, "an nsec1… that does not decode: {bad}"),
            BadKey::Range => {
                f.write_str("64 hex characters that are no secret key: zero, or not below the order of secp256k1")
            }
        }
    }
}

/// The key of a key file (docs/spec/security.md#secrets, "Key file format"): one line, `nsec1…` (NIP-19) or 64 hex
/// characters in one case, then at most one newline; nothing else.
pub(crate) fn parse_key(bytes: &[u8]) -> Result<(SecretKey, Form), BadKey> {
    let text = std::str::from_utf8(bytes).map_err(|_| BadKey::NotText)?;
    let line = text.strip_suffix('\n').unwrap_or(text);
    if line.is_empty() {
        return Err(BadKey::Empty);
    }
    if line.contains('\n') {
        return Err(BadKey::Lines);
    }
    if line.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(BadKey::Space);
    }
    let starts = |prefix: &[u8]| {
        line.as_bytes()
            .get(..prefix.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
    };
    if starts(b"npub1") {
        return Err(BadKey::Npub);
    }
    if starts(b"nsec1") {
        return nsec::decode(line)
            .map(|k| (k, Form::Nsec))
            .map_err(BadKey::Nsec);
    }
    if !line.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(BadKey::Neither);
    }
    if line.bytes().any(|b| b.is_ascii_lowercase()) && line.bytes().any(|b| b.is_ascii_uppercase())
    {
        return Err(BadKey::MixedCase);
    }
    if line.len() != 64 {
        return Err(BadKey::HexLength(line.len()));
    }
    let mut key = [0u8; 32];
    for (byte, [high, low]) in key.iter_mut().zip(line.as_bytes().as_chunks::<2>().0) {
        *byte = (nibble(*high) << 4) | nibble(*low);
    }
    SecretKey::from_bytes(key)
        .map(|k| (k, Form::Hex))
        .ok_or(BadKey::Range)
}

/// The value of one hex digit, which the caller has checked.
fn nibble(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        _ => b - b'A' + 10,
    }
}

/// `N` bytes of the kernel's random source.
pub(crate) fn random<const N: usize>() -> std::io::Result<[u8; N]> {
    let mut bytes = [0u8; N];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// A new password or MAC key as its secret file has it: 32 random bytes in hex, one line.
pub(crate) fn random_line() -> std::io::Result<String> {
    let hex = |bytes: [u8; 32]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    random().map(|bytes| hex(bytes) + "\n")
}

/// A new secret key from 32 random bytes; a number outside the range of a key (one draw in about 2^128) draws again.
fn random_key() -> std::io::Result<SecretKey> {
    loop {
        if let Some(key) = SecretKey::from_bytes(random()?) {
            return Ok(key);
        }
    }
}

/// The bytes of a key file with a new key, in the form that `key new` writes.
pub(crate) fn new_file() -> std::io::Result<Vec<u8>> {
    random_key().map(|key| file_of(&key).into_bytes())
}

fn file_of(key: &SecretKey) -> String {
    let mut text = nsec::encode(key);
    text.push('\n');
    text
}

/// Why a key file was not written. Each case changed nothing.
#[derive(Debug)]
pub(crate) enum NotWritten {
    /// An old copy of the same day is in the way: it is never overwritten.
    OldExists(PathBuf),
    /// The key file is a symbolic link: the old copy would be the link, not the key, and its mode would change a file
    /// outside the folder.
    Link,
    Io(&'static str, std::io::Error),
}

/// Writes `bytes` as the key file `path` with mode 0600 and keeps a file already there as `<name>.old-<today>`, mode
/// 0600 (docs/spec/security.md#secrets). The bytes go to a new file in the same folder first, written to disk, and a
/// rename puts it in place, so `path` holds the old key or the new one, whole, at every instant. The old copy is a
/// hard link, which fails when the name exists: two replacements of one day never lose a key. Returns the old copy,
/// which keeps its owner; the new file goes to `owner`.
pub(crate) fn install(
    path: &Path,
    bytes: &[u8],
    today: Date,
    owner: Owner,
) -> Result<Option<PathBuf>, NotWritten> {
    let place = owner
        .place(path)
        .map_err(|e| NotWritten::Io("open the folder of the key file", e))?;
    let named = path;
    let path = place.path();
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let name = path.file_name().map_or_else(
        || "identity_key".into(),
        |n| n.to_string_lossy().into_owned(),
    );
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(NotWritten::Link);
    }
    // Random, not the pid: in the `cli` container bigbrotr is always pid 1, so the file of a killed run would block
    // every later one. A file of that name is never deleted first: it may be the new file of a run going on now.
    let tag =
        random::<8>().map_err(|e| NotWritten::Io("read the random source of the kernel", e))?;
    let tag: String = tag.iter().map(|b| format!("{b:02x}")).collect();
    let temp = dir.join(format!(".{name}.new-{tag}"));
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(KEY_MODE)
        .open(&temp)
        .map_err(|e| NotWritten::Io("make a new file beside the key file", e))?;
    let result = (|| {
        // A umask can only take bits away; this sets the mode whatever the umask.
        let mut file = written;
        file.set_permissions(Permissions::from_mode(KEY_MODE))
            .and_then(|()| file.write_all(bytes))
            .and_then(|()| owner.give(&file))
            .and_then(|()| file.sync_all())
            .map_err(|e| NotWritten::Io("write the new key file", e))?;
        let old_name = format!("{name}.old-{today}");
        let old = dir.join(&old_name);
        let kept = match std::fs::hard_link(path, &old) {
            Ok(()) => Some(old),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                return Err(NotWritten::OldExists(named.with_file_name(old_name)));
            }
            Err(e) => return Err(NotWritten::Io("keep the old key file", e)),
        };
        if let Err(e) = std::fs::rename(&temp, path) {
            if let Some(old) = &kept {
                let _ = std::fs::remove_file(old);
            }
            return Err(NotWritten::Io("put the new key file in place", e));
        }
        // The new file is in place, so what follows changes no outcome: the old file, now its inode's one name, gets
        // mode 0600 (it may have had 0400), and the folder goes to disk; a failure of either is said, not undone.
        let tidy = kept
            .as_ref()
            .map_or(Ok(()), |old| {
                let how = i32::try_from(OFlags::NOFOLLOW.bits()).unwrap_or_default();
                let old = OpenOptions::new().read(true).custom_flags(how).open(old)?;
                old.set_permissions(Permissions::from_mode(KEY_MODE))
            })
            .and_then(|()| File::open(dir).and_then(|d| d.sync_all()));
        if let Err(e) = tidy {
            tracing::warn!(error = %e, "the old key file or the folder was not finished");
        }
        Ok(kept.map(|_| named.with_file_name(old_name)))
    })();
    if result.is_err() {
        // The new file never took the name, so nothing changed; it holds a key, so it goes.
        let _ = std::fs::remove_file(&temp);
    }
    result
}

// docs/spec/cli.md#key.
/// `bigbrotr.keys/1`: the keys of this installation, npubs and files only.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub(crate) struct ShowDoc {
    format: ShowFormat,
    ok: bool,
    /// The keys of this installation.
    keys: Vec<KeyLine>,
    /// What to know about the keys.
    notes: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
enum ShowFormat {
    #[serde(rename = "bigbrotr.keys/1")]
    V1,
}

/// One key.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct KeyLine {
    /// `identity`, `key_file` (the key of `[census.publish] key_file`, only when it is set), `probe` or `nip85`.
    name: String,
    /// `null` when there is no key file; the three fields of the file are then `null` too. For `nip85`, whose secret
    /// never signs, the service key of the current view, `null` with no view.
    npub: Option<String>,
    /// For the file of `nip85`: the view of `npub`, or why there is none.
    view: Option<String>,
    /// The path of the file, relative to the working folder when it lies inside it (`secrets/identity_key`).
    file: Option<String>,
    /// The permission bits, as `0600`.
    mode: Option<String>,
    /// The last write of the file.
    written_ms: Option<i64>,
    /// `export` for the identity key, and the roles that use the key with the values of `bigbrotr.toml`; `[]` when none
    /// does.
    used_by: Vec<String>,
    /// What each of `used_by` uses the key for.
    used_for: Vec<String>,
}

/// `bigbrotr.key.new/1` and `bigbrotr.key.import/1`: the key file written.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub(crate) struct WrittenDoc<F> {
    format: F,
    ok: bool,
    /// `identity`, `probe` or `nip85`.
    name: String,
    /// For `nip85`, whose secret never signs, the service key of the current view, `null` with no view.
    npub: Option<String>,
    /// For `nip85`: the view of `npub`, or why there is none.
    view: Option<String>,
    /// The file of the key.
    file: String,
    /// The permission bits of the written file: `0600`.
    mode: String,
    /// The form of the key in the file: `nsec` or `hex`.
    form: String,
    /// The permission bits of the imported file, as checked; `null` for a new key and for one from standard input.
    source_mode: Option<String>,
    /// The old file kept beside it; `null` when there was none.
    old_file: Option<String>,
    /// The files that `config env` wrote after it, so `.env` names the new key; `[]` for a key file outside an install
    /// folder.
    generated: Vec<String>,
    /// What to know about the key.
    notes: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub(crate) enum NewFormat {
    #[serde(rename = "bigbrotr.key.new/1")]
    V1,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub(crate) enum ImportFormat {
    #[serde(rename = "bigbrotr.key.import/1")]
    V1,
}

/// `bigbrotr key …`: on the files of `BIGBROTR_SECRETS_DIR`, the `secrets/` folder of the install folder in the `cli`
/// service (docs/spec/deploy.md#cli-secrets).
pub(crate) fn command(cmd: KeyCmd, global: &Global, out: &Out) -> u8 {
    let secrets = bigbrotr_store::ops::Facts::default().secrets;
    let identity = secrets.join("identity_key");
    let done = match cmd {
        KeyCmd::Show => show(global, out),
        KeyCmd::New { key, confirm } => match key {
            NewKey::Identity => new(&IDENTITY, &identity, confirm.as_deref(), global, out),
            NewKey::Probe => {
                let path = secrets.join("probe_key");
                new(&PROBE, &path, confirm.as_deref(), global, out)
            }
            NewKey::Nip85 => {
                let path = secrets.join("nip85_key");
                new(&NIP85, &path, confirm.as_deref(), global, out)
            }
        },
        KeyCmd::Import { file, .. } => import(&identity, &file, global, out),
    };
    crate::ended(done, out)
}

/// What stands for the key of `file` in a document: its npub, or for the NIP-85 secret, which never signs, the service key
/// of the view of `[rank] seeds` and a text that names the view, or why there is none. `needs`: `None` with an error in
/// the file.
fn shown_key(
    file: KeyFile,
    key: &SecretKey,
    needs: Option<&Needs>,
) -> (Option<String>, Option<String>) {
    if file != KeyFile::Nip85 {
        return (Some(npub(key)), None);
    }
    let Some(needs) = needs else {
        let why = "the service key of the current view is not known: bigbrotr.toml has an error";
        return (None, Some(why.to_owned()));
    };
    let Some((view, service)) = needs
        .view
        .and_then(|view| Some((view, load::service_key(key, &view)?)))
    else {
        return (
            None,
            Some("no service key: [rank] seeds is empty".to_owned()),
        );
    };
    let hash = |bytes: &[u8]| -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() };
    let view = format!(
        "service key of the current view (algorithm {RANK_ALGORITHM}, seeds {}…{})",
        hash(&view[..2]),
        hash(&view[30..])
    );
    (Some(npub_text(service.public_key())), Some(view))
}

fn show(global: &Global, out: &Out) -> Result<u8, Failure> {
    let read = crate::config::needs(&global.config).ok();
    let wrong = read.is_none();
    let none = Needs::default();
    let needs = read.as_ref().unwrap_or(&none);
    let mut keys = Vec::new();
    for file in KeyFile::ALL {
        let Some(path) = file.path(needs.key_file.as_deref(), |name| std::env::var(name).ok())
        else {
            continue;
        };
        let used = || needs.all.iter().filter(|need| need.file == file);
        let mut line = KeyLine {
            name: file.word().into(),
            npub: None,
            view: None,
            file: None,
            mode: None,
            written_ms: None,
            used_by: used().map(|need| need.role.to_owned()).collect(),
            used_for: used().map(|need| need.purpose.to_owned()).collect(),
        };
        if file == KeyFile::Identity {
            line.used_by.insert(0, EXPORT.0.to_owned());
            line.used_for.insert(0, EXPORT.1.to_owned());
        }
        match crate::deploy::owner_of_key(&path)?.read(&path) {
            Ok(secret) => {
                let (key, _) =
                    parse_key(secret.bytes()).map_err(|why| bad_format(&path, why, file))?;
                let written = secret
                    .metadata()
                    .modified()
                    .map_err(|e| unusable(&path, Refused::Unreadable(e)))?;
                (line.npub, line.view) = shown_key(file, &key, read.as_ref());
                line.file = Some(shown(&path));
                line.mode = Some(mode(secret.metadata().mode() & 0o777));
                line.written_ms = Some(unix_ms(written));
            }
            // An installation always has an identity; the others are made when a value asks for them.
            Err(Refused::Missing) if file != KeyFile::Identity => {}
            Err(why) => return Err(unusable(&path, why)),
        }
        keys.push(line);
    }
    let mut notes = vec![OFF_HOST.to_owned()];
    if wrong {
        notes.push(format!(
            "the roles that use the keys are not known: {} has an error (bigbrotr config check)",
            global.config.display()
        ));
    }
    let doc = ShowDoc {
        format: ShowFormat::V1,
        ok: true,
        keys,
        notes,
    };
    Ok(out.document(&doc, |style| show_text(&doc, style)))
}

/// A key that `key new` makes.
struct Made {
    file: KeyFile,
    /// In a sentence, after "the" and "new".
    called: &'static str,
    title: &'static str,
    command: &'static str,
    effect: &'static str,
    /// What a person types to confirm.
    asks: &'static str,
    /// What the question says of a key that is replaced.
    replaced: &'static str,
}

const IDENTITY: Made = Made {
    file: KeyFile::Identity,
    called: "identity key",
    title: "key new identity",
    command: "bigbrotr key new identity",
    effect: "replaces the identity of this installation",
    asks: "\"identity\"",
    replaced: "Relays that allow-listed it (paid or member relays) must be told the new npub. NIP-66 events then come \
               from a new author.",
};
const PROBE: Made = Made {
    file: KeyFile::Probe,
    called: "probe key",
    title: "key new probe",
    command: "bigbrotr key new probe",
    effect: "replaces the probe key of this installation",
    asks: "\"probe\"",
    replaced: "Relays that allow-listed it must be told the new npub. Its probe events stay under the old one.",
};
const NIP85: Made = Made {
    file: KeyFile::Nip85,
    called: "NIP-85 secret",
    title: "key new nip85",
    command: "bigbrotr key new nip85",
    effect: "replaces the NIP-85 secret of this installation",
    asks: "\"nip85\"",
    replaced: "A new secret changes every service key: readers of the ranking must change their kind 10040.",
};

fn new(
    made: &Made,
    path: &Path,
    given: Option<&str>,
    global: &Global,
    out: &Out,
) -> Result<u8, Failure> {
    let today = crate::date::today();
    let owner = crate::deploy::owner_of_key(path)?;
    let name = made.file.word();
    let needs = crate::config::needs(&global.config).ok();
    // The first key of another file replaces nothing, and `init` made the first identity key.
    if made.file == KeyFile::Identity || given.is_some() || std::fs::symlink_metadata(path).is_ok()
    {
        let action = Action {
            title: made.title,
            effect: made.effect,
            command: made.command,
            name,
            also: None,
            asks: made.asks,
        };
        if action.confirm(given)? == Confirm::Ask {
            action.ask(out, |_| question(made, path, today, owner, needs.as_ref()))?;
        }
    }
    let key = random_key().map_err(|e| {
        Failure::internal(
            "the random source of the kernel cannot be read".into(),
            format!("/dev/urandom: {e}; nothing was changed"),
        )
    })?;
    let old =
        install(path, file_of(&key).as_bytes(), today, owner).map_err(|e| not_written(path, e))?;
    let mut notes = Vec::new();
    if given.is_some() && old.is_some() {
        // No question said it (docs/spec/security.md#secrets: `key new` warns of the relays to tell).
        let nip85 = made.file == KeyFile::Nip85;
        notes.push(if nip85 { NEW_SERVICE } else { ALLOW_LISTED }.to_owned());
    }
    let on = needs
        .as_ref()
        .is_some_and(|needs| needs.all.iter().any(|need| need.file == made.file));
    let then = match (made.file, on) {
        (KeyFile::Probe, true) => &[OFF_HOST, PROBE_ON][..],
        (KeyFile::Probe, false) => &[OFF_HOST, PROBE_OFF],
        (KeyFile::Nip85, true) => &[OFF_HOST, NIP85_ON],
        (KeyFile::Nip85, false) => &[OFF_HOST, NIP85_OFF],
        _ => &[OFF_HOST, RESTART],
    };
    notes.extend(then.iter().map(|note| (*note).to_owned()));
    let (npub, view) = shown_key(made.file, &key, needs.as_ref());
    let doc = WrittenDoc {
        format: NewFormat::V1,
        ok: true,
        name: name.into(),
        npub,
        view,
        file: shown(path),
        mode: mode(KEY_MODE),
        form: Form::Nsec.as_str().into(),
        source_mode: None,
        old_file: old.as_deref().map(shown),
        generated: named(global, path, &key, old.as_deref())?,
        notes,
    };
    Ok(out.document(&doc, |style| written_text(&doc, "new", style)))
}

fn import(path: &Path, from: &Path, global: &Global, out: &Out) -> Result<u8, Failure> {
    // The format and the file rules of the file to import first, then the copy (docs/spec/security.md#secrets).
    let (bytes, source_mode) = source(from).map_err(|why| unusable(from, why))?;
    let (key, form) = parse_key(&bytes).map_err(|why| bad_format(from, why, KeyFile::Identity))?;
    let owner = crate::deploy::owner_of_key(path)?;
    let old =
        install(path, &bytes, crate::date::today(), owner).map_err(|e| not_written(path, e))?;
    let doc = WrittenDoc {
        format: ImportFormat::V1,
        ok: true,
        name: "identity".into(),
        npub: Some(npub(&key)),
        view: None,
        file: shown(path),
        mode: mode(KEY_MODE),
        form: form.as_str().into(),
        source_mode,
        old_file: old.as_deref().map(shown),
        generated: named(global, path, &key, old.as_deref())?,
        // The key came from a file that the user has: the copy exists.
        notes: vec![RESTART.into()],
    };
    Ok(out.document(&doc, |style| written_text(&doc, "imported", style)))
}

/// The bytes of the key to import and the mode of its file. `-` is standard input, which has no mode and the same limit.
fn source(from: &Path) -> Result<(Vec<u8>, Option<String>), Refused> {
    if from.as_os_str() != "-" {
        let secret = read_secret(from)?;
        let mode = mode(secret.metadata().mode() & 0o777);
        return Ok((secret.bytes().to_vec(), Some(mode)));
    }
    let bytes = most(std::io::stdin().lock())?;
    Ok((bytes, None))
}

/// The question of `key new` on a terminal (docs/spec/cli.md#key): the key it replaces, by its npub, and who must be
/// told.
fn question(made: &Made, path: &Path, today: Date, owner: Owner, needs: Option<&Needs>) -> String {
    let file = shown(path);
    let called = made.called;
    let what = match owner.read(path).map(|s| parse_key(s.bytes())) {
        Err(Refused::Missing) => {
            return below(&format!("Make the {called} of this installation?"), &[file]);
        }
        Ok(Ok((key, _))) => {
            let (npub, view) = shown_key(made.file, &key, needs);
            view.into_iter().chain(npub).collect()
        }
        Ok(Err(why)) => vec![format!("{file}: {why}")],
        Err(why) => vec![format!("{file}: {why}")],
    };
    let told = words(&format!("{} The old file stays as", made.replaced), WIDTH).join("\n");
    below(
        &format!("Replace the {called} of this installation?"),
        &what,
    ) + &below(&told, &[format!("{file}.old-{today}")])
}

/// `text`, and under it values that are never cut: an npub fits, a path of the operator can be longer than the line.
fn below(text: &str, values: &[String]) -> String {
    let values: String = values.iter().map(|value| format!("  {value}\n")).collect();
    format!("{text}\n{values}")
}

/// The column of the facts of a key.
const AT: usize = 10;

/// The command that uses the identity key with every configuration, and what for.
const EXPORT: (&str, &str) = ("export", "signs each folder");

/// What stands in place of the roles of a key that no role uses with the values of the file.
fn unused(name: &str) -> &'static str {
    match name {
        "identity" => "used by no role: [collect] auth and [census.publish] enabled are off",
        "probe" => "used by no role: [census] write_probe is off",
        "nip85" => "used by no role: [rank.publish] enabled is off",
        _ => "used by no role: [census.publish] enabled is off",
    }
}

fn show_text(doc: &ShowDoc, style: &Style) -> String {
    let mut s = Screen::new(style, AT);
    for key in &doc.keys {
        let name = inert(&key.name);
        let used: Vec<String> = key
            .used_by
            .iter()
            .zip(&key.used_for)
            .map(|(role, purpose)| format!("{role} ({purpose})"))
            .collect();
        let by_no_role = key.used_by.iter().all(|by| by == EXPORT.0);
        let mut uses = Vec::new();
        if !used.is_empty() {
            uses.push(inert(&format!("used by {}", used.join(", "))));
        }
        if by_no_role {
            uses.push(unused(&key.name).to_owned());
        }
        // In a pipe the second field is a key, or says that there is none.
        let npub = key.npub.as_deref().map_or("none".to_owned(), inert);
        let Some(file) = &key.file else {
            let made = match key.name.as_str() {
                "probe" => "made by: bigbrotr key new probe, when [census] write_probe = true",
                "nip85" => "made by: bigbrotr key new nip85",
                _ => "the file that [census.publish] key_file names is not there",
            };
            if !style.tty {
                s.row(&name, &[vec![npub, made.into()]]);
                continue;
            }
            s.row(&name, &[vec![npub]]);
            s.answered();
            if !style.quiet {
                s.whole("", made);
            }
            continue;
        };
        let mode = key.mode.as_deref().unwrap_or("not known");
        if !style.tty {
            let fields = [Some(file), key.mode.as_ref(), key.view.as_ref()];
            let fields = fields.into_iter().flatten().map(|field| inert(field));
            let all = std::iter::once(npub)
                .chain(fields)
                .chain([uses.join("; ")])
                .collect();
            s.row(&name, &[all]);
            continue;
        }
        s.row(&name, &[vec![npub]]);
        s.answered();
        if style.quiet {
            continue;
        }
        if let Some(view) = &key.view {
            s.whole("", &inert(view));
        }
        s.whole("", &inert(&format!("{file}, mode {mode}")));
        if key.view.is_some() {
            s.whole("", NEVER_SIGNS);
        }
        if let Some(written) = key.written_ms {
            s.whole("", &format!("written {} UTC", minute(written)));
        }
        for line in &uses {
            s.whole("", line);
        }
        for note in doc.notes.iter().filter(|_| key.name == "identity") {
            s.whole("", &inert(note));
        }
    }
    s.end()
}

/// The lines of `key new` and of `key import` (docs/spec/cli.md#key): `how` is `new` or `imported`, and an import has
/// the form of the key and the mode of its file.
fn written_text<F>(doc: &WrittenDoc<F>, how: &str, style: &Style) -> String {
    let mut s = Screen::new(style, AT);
    let npub = doc.npub.as_deref().unwrap_or("none");
    if !style.tty {
        let old = doc.old_file.as_deref().unwrap_or("");
        let fields = [npub, &doc.file, &doc.mode, old].map(inert);
        s.row(&inert(&doc.name), &[fields.to_vec()]);
        return s.end();
    }
    let done = match &doc.view {
        Some(_) => format!("{how} {}", NIP85.called),
        None => format!("{how} {} key {npub}", doc.name),
    };
    s.done(doc.ok, &inert(&done));
    if let Some(view) = &doc.view {
        s.row("", &[vec![inert(view)]]);
        s.row("", &[doc.npub.iter().map(|npub| inert(npub)).collect()]);
    }
    if how == "imported" {
        let source = match &doc.source_mode {
            Some(mode) => format!("mode {mode}"),
            None => "from standard input".to_owned(),
        };
        s.whole(
            "checked",
            &inert(&format!("{}, one line, {source}", doc.form)),
        );
    }
    s.whole("file", &inert(&format!("{}, mode {}", doc.file, doc.mode)));
    if doc.view.is_some() {
        s.whole("", NEVER_SIGNS);
    }
    if let Some(old) = &doc.old_file {
        s.whole("old file", &inert(old));
    }
    if !doc.generated.is_empty() {
        s.whole("wrote", &inert(&doc.generated.join(", ")));
    }
    for note in &doc.notes {
        // A command that the line does not hold stands whole on the next one.
        match note.split_once(": ") {
            Some((say, command)) if width(note) + AT > WIDTH => {
                s.whole("", &inert(&format!("{say}:")));
                s.whole("", &inert(command));
            }
            _ => s.whole("", &inert(note)),
        }
    }
    s.end()
}

/// Runs `config env` for the new `key`, so `.env` names it: the files that it wrote. The key is in place whatever the
/// result, which a failure says with what was kept.
fn named(
    global: &Global,
    path: &Path,
    key: &SecretKey,
    old: Option<&Path>,
) -> Result<Vec<String>, Failure> {
    crate::deploy::after_key(global, path).map_err(|failure| {
        let problem = *failure.problem;
        let kept = old.map_or_else(String::new, |old| {
            format!(", the old one is kept as {}", shown(old))
        });
        let mut fix = problem.fix;
        fix.push("bigbrotr config env".into());
        Failure::new(
            Class::Runtime,
            ProblemType::Config,
            format!(
                "the new key is written, but .env does not name it: {}",
                problem.title
            ),
            format!(
                "{} holds {}{kept}; config env: {}",
                shown(path),
                npub(key),
                problem.detail
            ),
            fix,
        )
    })
}

/// The signer of the key file at `path`, which belongs to `owner`; `None` when there is none. `Err` says why it cannot be
/// used.
pub(crate) fn signer_of(path: &Path, owner: Owner) -> Result<Option<Signer>, String> {
    let secret = match owner.read(path) {
        Ok(secret) => secret,
        Err(Refused::Missing) => return Ok(None),
        Err(why) => return Err(why.to_string()),
    };
    let (key, _) = parse_key(secret.bytes()).map_err(|why| why.to_string())?;
    Ok(Some(Signer::from(key)))
}

/// The npub of the same file.
pub(crate) fn npub_of(path: &Path, owner: Owner) -> Result<Option<String>, String> {
    let signer = signer_of(path, owner)?;
    Ok(signer.map(|signer| npub_text(signer.public_key())))
}

fn npub(key: &SecretKey) -> String {
    npub_text(key.public_key())
}

pub(crate) fn npub_text(key: PubKey) -> String {
    nip19::encode(&Input::Author(key))
}

fn mode(bits: u32) -> String {
    format!("{bits:04o}")
}

/// A path as the person typed it in the install folder: relative to the working folder when it lies inside it
/// (`secrets/identity_key` in the `cli` service, whose working folder is the install folder).
pub(crate) fn shown(path: &Path) -> String {
    std::env::current_dir()
        .ok()
        .and_then(|cwd| path.strip_prefix(cwd).ok().map(Path::to_path_buf))
        .unwrap_or_else(|| path.to_path_buf())
        .display()
        .to_string()
}

/// A secret file that breaks a file rule: exit 2 with the reason, the file named, nothing changed.
fn unusable(path: &Path, why: Refused) -> Failure {
    let sight = match why {
        Refused::Missing => out_of_sight(in_cli_service(), path, COPY_OR_GIVE),
        _ => None,
    };
    let fix = match why {
        Refused::Missing => {
            "bigbrotr key new identity, or bigbrotr key import identity <file>".to_owned()
        }
        Refused::Mode(_) => format!("chmod 600 {}", shell_word(&path.display().to_string())),
        _ => "write it again as a file of one line, of at most 4 KiB, that only you can read"
            .to_owned(),
    };
    let [name, whole] = named_path(path);
    let mut detail = format!("{whole}: {why}; nothing was changed");
    if let Some(sight) = sight {
        detail.push_str(&format!("\n{sight}"));
    }
    Failure::config(
        format!("the secret file {name} cannot be used"),
        detail,
        vec![fix],
    )
}

/// The file as a title names it, and with its whole path; `-` is standard input. A key typed in the place of the file
/// is not printed again (docs/spec/security.md#secrets).
fn named_path(path: &Path) -> [String; 2] {
    let text = path.to_string_lossy();
    if text == "-" {
        return ["standard input", "standard input"].map(str::to_owned);
    }
    if parse_key(text.as_bytes()).is_ok() || text.to_ascii_lowercase().contains("nsec1") {
        let said = "the key typed as the file (give the name of a file, or - for standard input)";
        return ["typed on the command line", said].map(str::to_owned);
    }
    [shown(path), path.display().to_string()]
}

/// A key file that breaks the key format: exit 2 with the rule, never a byte of the file.
fn bad_format(path: &Path, why: BadKey, file: KeyFile) -> Failure {
    let fix = match file {
        KeyFile::Publish => "write the key of [census.publish] key_file in that form".to_owned(),
        made => format!("bigbrotr key new {}", made.word()),
    };
    let [name, whole] = named_path(path);
    Failure::config(
        format!("{name} is not a key file"),
        format!(
            "{whole}: {why}; a key file holds one line, nsec1… or 64 hex characters; nothing was changed"
        ),
        vec![fix],
    )
}

fn not_written(path: &Path, e: NotWritten) -> Failure {
    match e {
        NotWritten::OldExists(old) => Failure::usage(
            format!("{} was replaced today already", shown(path)),
            format!(
                "{} exists, and an old key file is never overwritten; nothing was changed",
                shown(&old)
            ),
            vec![format!("move {} off this host first", shown(&old))],
        ),
        NotWritten::Link => Failure::usage(
            format!("the key file {} is a symbolic link", shown(path)),
            "a new key file would take the place of the link, so the old copy would be the link, not the key; \
             nothing was changed"
                .into(),
            vec![format!(
                "put the key file itself at {}, then run the command again",
                shown(path)
            )],
        ),
        NotWritten::Io(step, e) => Failure::usage(
            format!("the key file {} was not written", shown(path)),
            format!("{step}: {e}; nothing was changed"),
            vec![format!(
                "check that the uid of bigbrotr may write {}",
                path.parent()
                    .map_or_else(|| ".".into(), |d| d.display().to_string())
            )],
        ),
    }
}

#[cfg(test)]
pub(crate) mod tests;
