//! The key files (docs/spec/security.md#secrets), each read by the one loader of the secret files
//! (`migrations::secret`): `parse_key`, the key file format (docs/spec/census.md#keys); and the commands `key show`,
//! `key new identity` and `key import identity` (docs/spec/cli.md#key). No output, error or log holds a byte of a
//! secret: a key is shown as its npub, a file by its path and its mode.

use std::fmt;
use std::fs::{File, OpenOptions, Permissions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use bigbrotr_core::doc::ProblemType;
use bigbrotr_core::nip19::{self, Input, nsec};
use bigbrotr_core::sign::SecretKey;
use bigbrotr_jobs::io::in_cli_service;
use bigbrotr_store::migrations::secret::{Refused, most, read_secret};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::cli::{
    Action, COPY_OR_GIVE, Class, Confirm, Failure, Global, KeyCmd, NewKey, Out, Style, out_of_sight,
};
use crate::date::{Date, unix_ms};
use crate::render::form::minute;
use crate::render::inert::inert;
use crate::render::screen::Screen;

/// The one mode of a file that a key command writes.
const KEY_MODE: u32 = 0o600;

/// What the identity key is for, and the release whose roles use it (docs/spec/census.md#keys).
const IDENTITY_USES: [&str; 2] = ["AUTH", "NIP-66"];
const USED_FROM: &str = "v0.5";
const OFF_HOST: &str = "keep a copy off this host: it is never in a backup";
/// The warning of a replaced identity key that no question gave.
const ALLOW_LISTED: &str =
    "relays that allow-listed the old key (paid or member relays) must be told the new npub";
/// The last note of a new or an imported key: a role reads its key at its start, and Compose sees no change in a file
/// that has only new content (docs/spec/deploy.md#secrets).
const RESTART: &str = "then: docker compose up -d --force-recreate collect census";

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
/// hard link, which fails when the name exists: two replacements of one day never lose a key. Returns the old copy.
pub(crate) fn install(
    path: &Path,
    bytes: &[u8],
    today: Date,
) -> Result<Option<PathBuf>, NotWritten> {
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
            .and_then(|()| file.sync_all())
            .map_err(|e| NotWritten::Io("write the new key file", e))?;
        let old = dir.join(format!("{name}.old-{today}"));
        let kept = match std::fs::hard_link(path, &old) {
            Ok(()) => Some(old),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                return Err(NotWritten::OldExists(old));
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
                std::fs::set_permissions(old, Permissions::from_mode(KEY_MODE))
            })
            .and_then(|()| File::open(dir).and_then(|d| d.sync_all()));
        if let Err(e) = tidy {
            tracing::warn!(error = %e, "the old key file or the folder was not finished");
        }
        Ok(kept)
    })();
    if result.is_err() {
        // The new file never took the name, so nothing changed; it holds a key, so it goes.
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// `bigbrotr.keys/1`: the keys of this installation, npubs and files only (docs/spec/cli.md#key).
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub(crate) struct ShowDoc {
    format: ShowFormat,
    ok: bool,
    keys: Vec<KeyLine>,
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
    /// `identity`.
    name: String,
    npub: String,
    /// The path of the file, relative to the working folder when it lies inside it (`secrets/identity_key`).
    file: String,
    /// The permission bits, as `0600`.
    mode: String,
    /// The last write of the file.
    written_ms: i64,
    /// The roles that use the key; `[]` before v0.5.
    used_by: Vec<String>,
    /// What the key does for the roles that use it.
    used_for: Vec<String>,
    /// The release from which a role uses the key; `null` once one does.
    used_from: Option<String>,
}

/// `bigbrotr.key.new/1` and `bigbrotr.key.import/1`: the key file written.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub(crate) struct WrittenDoc<F> {
    format: F,
    ok: bool,
    /// `identity`.
    name: String,
    npub: String,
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

/// A key file that a value of `bigbrotr.toml` can need.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyFile {
    Identity,
    Probe,
}

impl KeyFile {
    /// As `bigbrotr key new` takes it.
    pub(crate) fn word(self) -> &'static str {
        match self {
            KeyFile::Identity => "identity",
            KeyFile::Probe => "probe",
        }
    }

    /// The variable that names the file to a role.
    pub(crate) fn variable(self) -> &'static str {
        match self {
            KeyFile::Identity => "BIGBROTR_IDENTITY_KEY_FILE",
            KeyFile::Probe => "BIGBROTR_PROBE_KEY_FILE",
        }
    }
}

/// Whether this installation has the key file: the one that its variable names, else the one that `bigbrotr key new`
/// writes. `env` reads a variable.
pub(crate) fn exists(file: KeyFile, env: impl Fn(&str) -> Option<String>) -> bool {
    let set = |name: &str| env(name).filter(|value| !value.trim().is_empty());
    let path = set(file.variable()).map_or_else(
        || {
            let folder = set("BIGBROTR_SECRETS_DIR").unwrap_or_else(|| "/run/secrets".to_owned());
            Path::new(&folder).join(format!("{}_key", file.word()))
        },
        PathBuf::from,
    );
    path.is_file()
}

/// `bigbrotr key …`: on the files of `BIGBROTR_SECRETS_DIR`, the `secrets/` folder of the install folder in the `cli`
/// service (docs/spec/deploy.md#cli-secrets).
pub(crate) fn command(cmd: KeyCmd, global: &Global, out: &Out) -> u8 {
    let identity = bigbrotr_store::ops::Facts::default()
        .secrets
        .join("identity_key");
    let done = match cmd {
        KeyCmd::Show => show(&identity, out),
        KeyCmd::New {
            key: NewKey::Probe, ..
        } => Err(Failure::unbuilt("key new probe")),
        KeyCmd::New { confirm, .. } => new(&identity, confirm.as_deref(), global, out),
        KeyCmd::Import { file, .. } => import(&identity, &file, global, out),
    };
    crate::ended(done, out)
}

fn show(path: &Path, out: &Out) -> Result<u8, Failure> {
    let secret = read_secret(path).map_err(|why| unusable(path, why))?;
    let (key, _) = parse_key(secret.bytes()).map_err(|why| bad_format(path, why))?;
    let written = secret
        .metadata()
        .modified()
        .map_err(|e| unusable(path, Refused::Unreadable(e)))?;
    let doc = ShowDoc {
        format: ShowFormat::V1,
        ok: true,
        keys: vec![KeyLine {
            name: "identity".into(),
            npub: npub(&key),
            file: shown(path),
            mode: mode(secret.metadata().mode() & 0o777),
            written_ms: unix_ms(written),
            used_by: Vec::new(),
            used_for: IDENTITY_USES.map(str::to_owned).to_vec(),
            used_from: Some(USED_FROM.into()),
        }],
        notes: vec![OFF_HOST.into()],
    };
    Ok(out.document(&doc, |style| show_text(&doc, style)))
}

fn new(path: &Path, given: Option<&str>, global: &Global, out: &Out) -> Result<u8, Failure> {
    let today = crate::date::today();
    let action = Action {
        title: "key new identity",
        effect: "replaces the identity of this installation",
        command: "bigbrotr key new identity",
        name: "identity",
        also: None,
        asks: "\"identity\"",
    };
    if action.confirm(given)? == Confirm::Ask {
        action.ask(out, |_| question(path, today))?;
    }
    let key = random_key().map_err(|e| {
        Failure::internal(
            "the random source of the kernel cannot be read".into(),
            format!("/dev/urandom: {e}; nothing was changed"),
        )
    })?;
    let old = install(path, file_of(&key).as_bytes(), today).map_err(|e| not_written(path, e))?;
    let mut notes = Vec::new();
    if given.is_some() && old.is_some() {
        // No question said it (docs/spec/security.md#secrets: `key new` warns of the relays to tell).
        notes.push(ALLOW_LISTED.to_owned());
    }
    notes.extend([OFF_HOST, RESTART].map(str::to_owned));
    let doc = WrittenDoc {
        format: NewFormat::V1,
        ok: true,
        name: "identity".into(),
        npub: npub(&key),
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
    let (key, form) = parse_key(&bytes).map_err(|why| bad_format(from, why))?;
    let old = install(path, &bytes, crate::date::today()).map_err(|e| not_written(path, e))?;
    let doc = WrittenDoc {
        format: ImportFormat::V1,
        ok: true,
        name: "identity".into(),
        npub: npub(&key),
        file: shown(path),
        mode: mode(KEY_MODE),
        form: form.as_str().into(),
        source_mode,
        old_file: old.as_deref().map(shown),
        generated: named(global, path, &key, old.as_deref())?,
        // The key came from a file off this host: the copy exists.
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

/// The question of `key new identity` on a terminal (docs/spec/cli.md#key): the key it replaces, by its npub, and who
/// must be told.
fn question(path: &Path, today: Date) -> String {
    let file = shown(path);
    let what = match read_secret(path).map(|s| parse_key(s.bytes())) {
        Err(Refused::Missing) => {
            return below("Make the identity key of this installation?", &file);
        }
        Ok(Ok((key, _))) => npub(&key),
        Ok(Err(why)) => format!("{file}: {why}"),
        Err(why) => format!("{file}: {why}"),
    };
    below("Replace the identity key of this installation?", &what)
        + &below(
            "Relays that allow-listed it (paid or member relays) must be told the new npub.\n\
             NIP-66 events then come from a new author. The old file stays as",
            &format!("{file}.old-{today}"),
        )
}

/// `text`, and under it a value that is never cut: an npub fits, a path of the operator can be longer than the line.
fn below(text: &str, value: &str) -> String {
    format!("{text}\n  {value}\n")
}

/// The column of the facts of a key.
const AT: usize = 10;

fn show_text(doc: &ShowDoc, style: &Style) -> String {
    let mut s = Screen::new(style, AT);
    for k in &doc.keys {
        let used = if k.used_by.is_empty() {
            format!(
                "used from {} ({})",
                k.used_from.as_deref().unwrap_or("a later release"),
                k.used_for.join(", ")
            )
        } else {
            format!(
                "used by {} ({})",
                k.used_by.join(", "),
                k.used_for.join(", ")
            )
        };
        if !style.tty {
            s.row(
                &inert(&k.name),
                &[[&k.npub, &k.file, &k.mode, &used]
                    .map(|v| inert(v))
                    .to_vec()],
            );
            continue;
        }
        s.row(&inert(&k.name), &[vec![inert(&k.npub)]]);
        if !style.quiet {
            s.whole("", &inert(&format!("{}, mode {}", k.file, k.mode)));
            s.whole(
                "",
                &inert(&format!("written {} UTC, {used}", minute(k.written_ms))),
            );
        }
        s.answered();
    }
    for note in doc.notes.iter().filter(|_| style.tty) {
        s.whole("", &inert(note));
    }
    s.end()
}

/// The lines of `key new` and of `key import` (docs/spec/cli.md#key): `how` is `new` or `imported`, and an import has
/// the form of the key and the mode of its file.
fn written_text<F>(doc: &WrittenDoc<F>, how: &str, style: &Style) -> String {
    let mut s = Screen::new(style, AT);
    if !style.tty {
        let old = doc.old_file.clone().unwrap_or_default();
        s.row(
            &inert(&doc.name),
            &[[&doc.npub, &doc.file, &doc.mode, &old]
                .map(|v| inert(v))
                .to_vec()],
        );
        return s.end();
    }
    s.done(
        doc.ok,
        &inert(&format!("{how} {} key {}", doc.name, doc.npub)),
    );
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
    if let Some(old) = &doc.old_file {
        s.whole("old file", &inert(old));
    }
    if !doc.generated.is_empty() {
        s.whole("wrote", &inert(&doc.generated.join(", ")));
    }
    for note in &doc.notes {
        s.whole("", &inert(note));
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

/// The npub of the key file at `path`; `None` when there is none. `Err` says why it cannot be used.
pub(crate) fn npub_of(path: &Path) -> Result<Option<String>, String> {
    let secret = match read_secret(path) {
        Ok(secret) => secret,
        Err(Refused::Missing) => return Ok(None),
        Err(why) => return Err(why.to_string()),
    };
    let (key, _) = parse_key(secret.bytes()).map_err(|why| why.to_string())?;
    Ok(Some(npub(&key)))
}

fn npub(key: &SecretKey) -> String {
    nip19::encode(&Input::Author(key.public_key()))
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
        Refused::Mode(_) => format!("chmod 600 {}", path.display()),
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

/// The file as a title names it, and with its whole path; `-` is standard input.
fn named_path(path: &Path) -> [String; 2] {
    match path.as_os_str() == "-" {
        true => ["standard input", "standard input"].map(str::to_owned),
        false => [shown(path), path.display().to_string()],
    }
}

/// A key file that breaks the key format: exit 2 with the rule, never a byte of the file.
fn bad_format(path: &Path, why: BadKey) -> Failure {
    let [name, whole] = named_path(path);
    Failure::config(
        format!("{name} is not a key file"),
        format!(
            "{whole}: {why}; a key file holds one line, nsec1… or 64 hex characters; nothing was changed"
        ),
        vec!["bigbrotr key new identity".into()],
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
