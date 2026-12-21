//! The secret files and the key files (docs/spec/security.md#secrets): `read_secret`, the one loader of a secret file
//! under the file rules; `parse_key`, the key file format (docs/spec/census.md#keys); and the commands `key show`,
//! `key new identity` and `key import identity` (docs/spec/cli.md#key). No output, error or log holds a byte of a
//! secret: a key is shown as its npub, a file by its path and its mode.

use std::fmt::{self, Write as _};
use std::fs::{File, Metadata, OpenOptions, Permissions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use bigbrotr_core::nip19::{self, Input, nsec};
use bigbrotr_core::sign::SecretKey;
use schemars::JsonSchema;
use serde::Serialize;

use crate::cli::{Failure, KeyCmd, Out, Style, confirm};
use crate::date::{Date, unix_ms};
use crate::render::form::{DOT, clock, day};

/// The most bytes of a secret file (docs/spec/security.md#secrets, "File rules").
pub(crate) const MOST_BYTES: u64 = 4096;

/// The one mode of a file that a key command writes.
const KEY_MODE: u32 = 0o600;

/// What the identity key is for, and the release whose roles use it (docs/spec/census.md#keys).
const IDENTITY_USES: [&str; 2] = ["AUTH", "NIP-66"];
const USED_FROM: &str = "v0.5";
const OFF_HOST: &str = "keep a copy off this host: it is never in a backup";
/// The warning of a replaced identity key that no question gave.
const ALLOW_LISTED: &str =
    "relays that allow-listed the old key (paid or member relays) must be told the new npub";
/// The notes of a new key (docs/spec/cli.md#key): a key that no role reads yet is read at the next start of a role.
const NEW_NOTES: [&str; 2] = [
    "keep a copy off this host",
    "restart the roles that use it: docker compose up -d",
];

/// A secret file as read: its bytes, which have no `Display` and which `Debug` never shows, and the facts of the
/// file that a command prints.
pub(crate) struct Secret {
    bytes: Vec<u8>,
    /// The permission bits: 0o400 or 0o600.
    pub(crate) mode: u32,
    pub(crate) modified: SystemTime,
}

impl Secret {
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// Why a secret file is not used. The text names the rule that the file breaks, never a byte of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    Missing,
    /// A FIFO, a socket, a device or a folder. A FIFO in place at the check is never opened, so the check does not
    /// block on it; only the owner of the folder could swap one in before the open.
    NotRegular(&'static str),
    Owner {
        owner: u32,
        uid: u32,
    },
    Mode(u32),
    Size,
    /// The path names another file at the open than at the check: the file was replaced in between.
    Replaced,
    Unreadable(ErrorKind),
    /// The uid of this process: the owner of `/proc/self`.
    NoUid(ErrorKind),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::Missing => f.write_str("missing"),
            Refused::NotRegular(what) => write!(f, "{what}, not a regular file"),
            Refused::Owner { owner, uid } => {
                write!(
                    f,
                    "owned by uid {owner}, not by uid {uid}, which runs bigbrotr"
                )
            }
            Refused::Mode(mode) => write!(
                f,
                "mode {mode:04o}: a secret file has mode 0400 or 0600, readable by its owner only"
            ),
            Refused::Size => write!(f, "more than {MOST_BYTES} bytes"),
            Refused::Replaced => f.write_str("replaced while it was read"),
            Refused::Unreadable(kind) => write!(f, "cannot be read: {kind}"),
            Refused::NoUid(kind) => write!(
                f,
                "the uid of this process cannot be read from /proc/self: {kind}"
            ),
        }
    }
}

/// The secret file `path` under the file rules: a regular file, owned by the uid that runs this process, mode 0400 or
/// 0600, at most 4 KiB. The rules hold on the path before the open, so a FIFO or a device is never opened, and on the
/// open file, which must be the file checked: a file swapped in between is refused, never read.
pub(crate) fn read_secret(path: &Path) -> Result<Secret, Refused> {
    // The owner of /proc/self is the effective uid of this process (proc(5)); std has no getuid, and the crate
    // forbids the unsafe of a libc call.
    let uid = std::fs::metadata("/proc/self")
        .map_err(|e| Refused::NoUid(e.kind()))?
        .uid();
    let checked = std::fs::metadata(path).map_err(io)?;
    read_checked(path, &checked, uid)
}

/// `read_secret` once `checked`, the facts of the path, is read.
fn read_checked(path: &Path, checked: &Metadata, uid: u32) -> Result<Secret, Refused> {
    rules(checked, uid)?;
    let file = File::open(path).map_err(io)?;
    let opened = file.metadata().map_err(io)?;
    if (opened.dev(), opened.ino()) != (checked.dev(), checked.ino()) {
        return Err(Refused::Replaced);
    }
    rules(&opened, uid)?;
    let mut bytes = Vec::new();
    // One byte past the limit tells a file that grew after the check.
    file.take(MOST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if u64::try_from(bytes.len()).map_or(true, |n| n > MOST_BYTES) {
        return Err(Refused::Size);
    }
    Ok(Secret {
        bytes,
        mode: opened.mode() & 0o777,
        modified: opened.modified().map_err(io)?,
    })
}

/// The file rules on the facts of one file, for the process of `uid`.
fn rules(meta: &Metadata, uid: u32) -> Result<(), Refused> {
    let kind = meta.file_type();
    if !kind.is_file() {
        return Err(Refused::NotRegular(if kind.is_fifo() {
            "a FIFO"
        } else if kind.is_socket() {
            "a socket"
        } else if kind.is_block_device() || kind.is_char_device() {
            "a device"
        } else if kind.is_dir() {
            "a folder"
        } else {
            "no file"
        }));
    }
    if meta.uid() != uid {
        return Err(Refused::Owner {
            owner: meta.uid(),
            uid,
        });
    }
    let mode = meta.mode() & 0o7777;
    if mode != 0o400 && mode != 0o600 {
        return Err(Refused::Mode(mode));
    }
    if meta.len() > MOST_BYTES {
        return Err(Refused::Size);
    }
    Ok(())
}

fn io(e: std::io::Error) -> Refused {
    match e.kind() {
        ErrorKind::NotFound => Refused::Missing,
        kind => Refused::Unreadable(kind),
    }
}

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
fn random<const N: usize>() -> std::io::Result<[u8; N]> {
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

/// `bigbrotr.key.show/1`: the keys of this installation, npubs and files only (docs/spec/cli.md#key).
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct ShowDoc {
    format: ShowFormat,
    ok: bool,
    keys: Vec<KeyLine>,
    notes: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
enum ShowFormat {
    #[serde(rename = "bigbrotr.key.show/1")]
    V1,
}

/// One key.
#[derive(Debug, Serialize, JsonSchema)]
struct KeyLine {
    /// `identity`.
    name: String,
    npub: String,
    /// The path of the file, relative to the working folder when it lies inside it (`secrets/identity_key`).
    file: String,
    /// The permission bits, as `0600`.
    mode: String,
    /// The last write of the file, RFC 3339 in UTC.
    written_at: String,
    /// The roles that use the key; `[]` before v0.5.
    used_by: Vec<String>,
    /// What the key does for the roles that use it.
    used_for: Vec<String>,
    /// The release from which a role uses the key; `null` once one does.
    used_from: Option<String>,
}

/// `bigbrotr.key.new/1` and `bigbrotr.key.import/1`: the key file written.
#[derive(Debug, Serialize, JsonSchema)]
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
    /// The permission bits of the imported file, as checked; `null` for a new key.
    source_mode: Option<String>,
    /// The old file kept beside it; `null` when there was none.
    old_file: Option<String>,
    notes: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) enum NewFormat {
    #[serde(rename = "bigbrotr.key.new/1")]
    V1,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) enum ImportFormat {
    #[serde(rename = "bigbrotr.key.import/1")]
    V1,
}

/// `bigbrotr key …`: on the files of `BIGBROTR_SECRETS_DIR`, the `secrets/` folder of the install folder in the `cli`
/// service (docs/spec/deploy.md#cli-secrets).
pub(crate) fn command(cmd: KeyCmd, out: &Out) -> u8 {
    let identity = bigbrotr_store::ops::Facts::default()
        .secrets
        .join("identity_key");
    let done = match cmd {
        KeyCmd::Show => show(&identity, out),
        KeyCmd::New { confirm, .. } => new(&identity, confirm.as_deref(), out),
        KeyCmd::Import { file, .. } => import(&identity, &file, out),
    };
    crate::ended(done, out)
}

fn show(path: &Path, out: &Out) -> Result<u8, Failure> {
    let secret = read_secret(path).map_err(|why| unusable(path, why))?;
    let (key, _) = parse_key(secret.bytes()).map_err(|why| bad_format(path, why))?;
    let doc = ShowDoc {
        format: ShowFormat::V1,
        ok: true,
        keys: vec![KeyLine {
            name: "identity".into(),
            npub: npub(&key),
            file: shown(path),
            mode: mode(secret.mode),
            written_at: rfc3339(unix_ms(secret.modified)),
            used_by: Vec::new(),
            used_for: IDENTITY_USES.map(str::to_owned).to_vec(),
            used_from: Some(USED_FROM.into()),
        }],
        notes: vec![OFF_HOST.into()],
    };
    Ok(out.document(&doc, |style| show_text(&doc, style)))
}

fn new(path: &Path, given: Option<&str>, out: &Out) -> Result<u8, Failure> {
    const COMMAND: &str = "key new identity";
    const EFFECT: &str = "replaces the identity of this installation";
    confirm(COMMAND, EFFECT, "identity", given)?;
    let today = Date::today();
    if given.is_none() {
        let answer = out.ask(|_| question(path, today), "Type \"identity\" to confirm: ");
        let Some(answer) = answer else {
            return Err(Failure::usage(
                "key new identity needs the key name to go on".into(),
                "the input ended before an answer; nothing was changed".into(),
                vec!["--confirm=identity".into()],
            ));
        };
        confirm(COMMAND, EFFECT, "identity", Some(&answer))?;
    }
    let key = random_key().map_err(|e| {
        Failure::internal(
            "the random source of the kernel cannot be read".into(),
            format!("/dev/urandom: {e}; nothing was changed"),
        )
    })?;
    let mut text = nsec::encode(&key);
    text.push('\n');
    let old = install(path, text.as_bytes(), today).map_err(|e| not_written(path, e))?;
    let mut notes = Vec::new();
    if given.is_some() && old.is_some() {
        // No question said it (docs/spec/security.md#secrets: `key new` warns of the relays to tell).
        notes.push(ALLOW_LISTED.to_owned());
    }
    notes.extend(NEW_NOTES.map(str::to_owned));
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
        notes,
    };
    Ok(out.document(&doc, |style| written_text(&doc, style)))
}

fn import(path: &Path, from: &Path, out: &Out) -> Result<u8, Failure> {
    // The format and the file rules of the file to import first, then the copy (docs/spec/security.md#secrets).
    let secret = read_secret(from).map_err(|why| unusable(from, why))?;
    let (key, form) = parse_key(secret.bytes()).map_err(|why| bad_format(from, why))?;
    let old = install(path, secret.bytes(), Date::today()).map_err(|e| not_written(path, e))?;
    let doc = WrittenDoc {
        format: ImportFormat::V1,
        ok: true,
        name: "identity".into(),
        npub: npub(&key),
        file: shown(path),
        mode: mode(KEY_MODE),
        form: form.as_str().into(),
        source_mode: Some(mode(secret.mode)),
        old_file: old.as_deref().map(shown),
        // The key came from a file off this host: the copy exists.
        notes: Vec::new(),
    };
    Ok(out.document(&doc, |style| written_text(&doc, style)))
}

/// The question of `key new identity` on a terminal (docs/spec/cli.md#key): the key it replaces, by its npub, and who
/// must be told.
fn question(path: &Path, today: Date) -> String {
    let file = shown(path);
    match read_secret(path) {
        Err(Refused::Missing) => format!("Make the identity key of this installation as {file}?\n"),
        current => {
            let what = match current.map(|s| parse_key(s.bytes())) {
                Ok(Ok((key, _))) => format!("the identity key {}", npub(&key)),
                Ok(Err(why)) => format!("the key file {file} ({why})"),
                Err(why) => format!("the key file {file} ({why})"),
            };
            format!(
                "Replace {what}?\nRelays that allow-listed it (paid or member relays) must be told the new npub. \
                 NIP-66 events\nthen come from a new author. The old file stays as {file}.old-{today}.\n"
            )
        }
    }
}

fn show_text(doc: &ShowDoc, style: &Style) -> String {
    let mut s = String::new();
    for k in &doc.keys {
        let used = if k.used_by.is_empty() {
            format!(
                "used from {} ({})",
                k.used_from.as_deref().unwrap_or("a later release"),
                k.used_for.join(", ")
            )
        } else {
            format!("used by: {}", k.used_by.join(", "))
        };
        if style.tty {
            let _ = writeln!(
                s,
                "{:<10}{}{DOT}{}, mode {}{DOT}{used}",
                k.name, k.npub, k.file, k.mode
            );
            if !style.quiet {
                for note in &doc.notes {
                    let _ = writeln!(s, "{:<10}{note}", "");
                }
            }
        } else {
            let _ = writeln!(s, "{}\t{}\t{}\t{}\t{used}", k.name, k.npub, k.file, k.mode);
        }
    }
    s
}

/// The lines of `key new` and of `key import` (docs/spec/cli.md#key): an import has the mode of its source file and
/// names the old file, which the question of `key new` named before.
fn written_text<F>(doc: &WrittenDoc<F>, style: &Style) -> String {
    let mut s = String::new();
    if !style.tty {
        let _ = writeln!(
            s,
            "{}\t{}\t{}\t{}\t{}",
            doc.name,
            doc.npub,
            doc.file,
            doc.mode,
            doc.old_file.as_deref().unwrap_or("")
        );
        return s;
    }
    let _ = match &doc.source_mode {
        Some(source) => {
            let old = doc.old_file.as_deref().map_or_else(String::new, |o| {
                let name = Path::new(o)
                    .file_name()
                    .map_or(o.into(), |n| n.to_string_lossy());
                format!(" (old file kept as {name})")
            });
            writeln!(
                s,
                "{} checked: {}, one line, mode {source}{DOT}{}{DOT}{}{old}",
                style.ok(),
                doc.form,
                doc.npub,
                doc.file
            )
        }
        None => writeln!(
            s,
            "{} new {} key {}{DOT}{}, mode {}",
            style.ok(),
            doc.name,
            doc.npub,
            doc.file,
            doc.mode
        ),
    };
    if !style.quiet && !doc.notes.is_empty() {
        let _ = writeln!(s, "  {}", doc.notes.join(DOT));
    }
    s
}

fn npub(key: &SecretKey) -> String {
    nip19::encode(&Input::Author(key.public_key()))
}

fn mode(bits: u32) -> String {
    format!("{bits:04o}")
}

fn rfc3339(ms: i64) -> String {
    format!("{}T{}Z", day(ms), clock(ms))
}

/// A path as the person typed it in the install folder: relative to the working folder when it lies inside it
/// (`secrets/identity_key` in the `cli` service, whose working folder is the install folder).
fn shown(path: &Path) -> String {
    std::env::current_dir()
        .ok()
        .and_then(|cwd| path.strip_prefix(cwd).ok().map(Path::to_path_buf))
        .unwrap_or_else(|| path.to_path_buf())
        .display()
        .to_string()
}

/// A secret file that breaks a file rule: exit 2 with the reason, the file named, nothing changed.
fn unusable(path: &Path, why: Refused) -> Failure {
    let fix = match why {
        Refused::Missing => {
            "bigbrotr key new identity, or bigbrotr key import identity <file>".to_owned()
        }
        Refused::Mode(_) => format!("chmod 600 {}", path.display()),
        _ => "see the file rules: docs/spec/security.md#secrets".to_owned(),
    };
    Failure::config(
        format!("the secret file {} cannot be used", shown(path)),
        format!("{}: {why}; nothing was changed", path.display()),
        vec![fix],
    )
}

/// A key file that breaks the key format: exit 2 with the rule, never a byte of the file.
fn bad_format(path: &Path, why: BadKey) -> Failure {
    Failure::config(
        format!("{} is not a key file", shown(path)),
        format!(
            "{}: {why}; a key file holds one line, nsec1… or 64 hex characters; nothing was changed",
            path.display()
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
mod tests;
