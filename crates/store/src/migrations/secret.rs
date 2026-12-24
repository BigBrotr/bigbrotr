//! The loader of a secret file under the file rules of docs/spec/security.md#secrets: a regular file, owned by the uid
//! that runs this process, mode 0400 or 0600, at most 4 KiB. The user step reads each `ch_<user>` through it; it is
//! public so that each reader of a secret file in the binary uses the same rules. A refusal names the rule that the
//! file breaks, never a byte of the file.

use std::fmt;
use std::fs::{Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::Path;

/// The most bytes of a secret file.
pub const MOST_BYTES: u64 = 4096;

/// `O_NONBLOCK` of Linux on x86_64 and aarch64, the platforms of docs/spec/deploy.md (`asm-generic/fcntl.h`). std names
/// no open flag, and the workspace takes no `libc` for one constant. On a FIFO put in place of the checked file after
/// the check, the open returns at once instead of waiting for a writer; a regular file reads the same with it.
pub(crate) const O_NONBLOCK: i32 = 0o4000;

/// A secret file as read. Its bytes have no `Display`, and `Debug` never shows them.
pub struct Secret {
    bytes: Vec<u8>,
    metadata: Metadata,
}

impl Secret {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The one line of UTF-8 text that a password file holds, without the newline that ends it. `Err` names the rule
    /// that the text breaks.
    pub fn line(&self) -> Result<&str, &'static str> {
        let text = std::str::from_utf8(&self.bytes).map_err(|_| "not UTF-8 text")?;
        let line = text.strip_suffix('\n').unwrap_or(text);
        if line.is_empty() {
            return Err("empty");
        }
        if line.contains('\n') {
            return Err("more than one line");
        }
        Ok(line)
    }

    /// The facts of the file that was read (its mode, its time of change), for a command that prints them.
    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// Why a secret file is not used. The text names the rule, never a byte of the file; an error of the system says only
/// its kind (`Permission denied (os error 13)`).
#[derive(Debug)]
pub enum Refused {
    Missing,
    /// A FIFO, a socket, a device or a folder at the path: never opened, so a FIFO never blocks the read.
    NotRegular(&'static str),
    Owner {
        owner: u32,
        uid: u32,
    },
    Mode(u32),
    Size,
    /// The path names another file at the open than at the check: the file was replaced in between.
    Replaced,
    /// Another error of the system on the path or the file: a folder this uid may not enter, a file it may not open.
    Unreadable(io::Error),
    /// The effective uid of this process, from /proc/self/status.
    NoUid(io::Error),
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
            Refused::Unreadable(e) => e.fmt(f),
            Refused::NoUid(e) => write!(
                f,
                "the uid of this process cannot be read from /proc/self/status: {e}"
            ),
        }
    }
}

/// The secret file `path` under the file rules. They hold on the path before the open, so a FIFO or a device there is
/// never opened and a file that this uid may not open is refused by its owner or its mode; and on the open file, which
/// must be the file checked, so a file swapped in between is refused before a byte is read. The read stops one byte
/// past the limit.
pub fn read_secret(path: &Path) -> Result<Secret, Refused> {
    let uid = euid()?;
    let checked = std::fs::metadata(path).map_err(io)?;
    read_checked(path, &checked, uid)
}

/// `read_secret` for a command that root runs on the host for the user `owner` of an installation (docs/spec/deploy.md#root):
/// the file has to belong to that user. No role uses it: each runs as the owner of its files.
pub fn read_secret_of(path: &Path, owner: u32) -> Result<Secret, Refused> {
    let checked = std::fs::metadata(path).map_err(io)?;
    read_checked(path, &checked, owner)
}

/// `read_secret` once `checked`, the facts of the path, is read.
fn read_checked(path: &Path, checked: &Metadata, uid: u32) -> Result<Secret, Refused> {
    rules(checked, uid)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open(path)
        .map_err(io)?;
    let opened = file.metadata().map_err(io)?;
    if (opened.dev(), opened.ino()) != (checked.dev(), checked.ino()) {
        return Err(Refused::Replaced);
    }
    rules(&opened, uid)?;
    Ok(Secret {
        bytes: most(file)?,
        metadata: opened,
    })
}

/// The type, the owner and the mode of one file that `uid` has to own.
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
    Ok(())
}

/// The bytes of `file`, at most `MOST_BYTES`: one byte past the limit tells a larger file, also one that grows while
/// it is read or that states no size (a file of /proc).
/// The bytes of a secret that `from` gives, at most `MOST_BYTES`.
pub fn most(from: impl Read) -> Result<Vec<u8>, Refused> {
    let mut bytes = Vec::new();
    from.take(MOST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if u64::try_from(bytes.len()).map_or(true, |n| n > MOST_BYTES) {
        return Err(Refused::Size);
    }
    Ok(bytes)
}

/// The effective uid of this process: the second number of the line `Uid:` of /proc/self/status (proc(5)). Not the
/// owner of /proc/self, which is root for a process that is not dumpable; std has no `geteuid`, and the workspace
/// forbids the unsafe of a `libc` call.
fn euid() -> Result<u32, Refused> {
    let status = std::fs::read_to_string("/proc/self/status").map_err(Refused::NoUid)?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|ids| ids.split_whitespace().nth(1))
        .and_then(|id| id.parse().ok())
        .ok_or_else(|| {
            Refused::NoUid(io::Error::new(
                ErrorKind::InvalidData,
                "no effective uid on the line Uid:",
            ))
        })
}

fn io(e: io::Error) -> Refused {
    match e.kind() {
        ErrorKind::NotFound => Refused::Missing,
        _ => Refused::Unreadable(e),
    }
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::SystemTime;

    use super::*;

    /// A marker that no refusal may hold: the bytes of each file of these tests.
    const MARKER: &[u8] = b"s3cret-marker\n";

    /// A new empty folder of this test.
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "bigbrotr-secret-{}-{name}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// `bytes` as the file `name` of `dir`, with `mode`.
    fn file(dir: &Path, name: &str, bytes: &[u8], mode: u32) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        std::fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
        path
    }

    fn fifo(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        assert!(
            Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        std::fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        path
    }

    /// The refusal of `path` as text, which never holds a byte of a file.
    fn refused(path: &Path) -> Refused {
        let why = read_secret(path).unwrap_err();
        assert!(
            !why.to_string().contains("s3cret") && !format!("{why:?}").contains("s3cret"),
            "{}: {why}",
            path.display()
        );
        why
    }

    // Property: a secret file passes only as a regular file of the running uid with mode 0400 or 0600 and at most
    // 4096 bytes, and its bytes are read whole; a group- or world-readable file, a file with a bit beyond 0600, a FIFO
    // (never opened: the test would block on it), a folder, a file of 4097 bytes and a missing file are refused, each
    // with the rule it breaks (hostile). Source of truth: docs/spec/security.md#secrets ("File rules"); the files
    // written here and the modes set on them.
    #[test]
    fn file_rules() {
        let dir = folder("rules");
        for mode in [0o600, 0o400] {
            let read = read_secret(&file(&dir, &format!("ok-{mode:o}"), MARKER, mode)).unwrap();
            assert_eq!(read.bytes(), MARKER);
            assert_eq!(read.metadata().mode() & 0o777, mode);
            assert_eq!(format!("{read:?}"), "Secret(..)");
        }
        let full = file(&dir, "full", &[b'x'; 4096], 0o600);
        assert_eq!(read_secret(&full).unwrap().bytes().len(), 4096);
        let mut large = MARKER.to_vec();
        large.resize(4097, b'x');
        for (path, want) in [
            (file(&dir, "group", MARKER, 0o640), "mode 0640: "),
            (file(&dir, "world", MARKER, 0o644), "mode 0644: "),
            (file(&dir, "others", MARKER, 0o604), "mode 0604: "),
            (file(&dir, "exec", MARKER, 0o700), "mode 0700: "),
            (file(&dir, "setuid", MARKER, 0o4600), "mode 4600: "),
            (fifo(&dir, "fifo"), "a FIFO, not a regular file"),
            (dir.clone(), "a folder, not a regular file"),
            (file(&dir, "large", &large, 0o600), "more than 4096 bytes"),
            (dir.join("missing"), "missing"),
        ] {
            let why = refused(&path).to_string();
            assert!(why.starts_with(want), "{}: {why}", path.display());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // Property: the line of a password file is its one line of UTF-8 text, then at most one newline; spaces belong to
    // it. An empty file, a second line and bytes that are no text are refused (hostile). Source of truth: the key file
    // format of docs/spec/security.md#secrets, read by hand.
    #[test]
    fn line_is_one_line() {
        let dir = folder("line");
        for (i, (bytes, want)) in [
            (&b"s3cret\n"[..], Ok("s3cret")),
            (b"s3cret", Ok("s3cret")),
            (b" a b ", Ok(" a b ")),
            (b"", Err("empty")),
            (b"\n", Err("empty")),
            (b"a\n\n", Err("more than one line")),
            (b"a\nb\n", Err("more than one line")),
            (b"\xff\xfe\n", Err("not UTF-8 text")),
        ]
        .into_iter()
        .enumerate()
        {
            let secret = read_secret(&file(&dir, &i.to_string(), bytes, 0o600)).unwrap();
            assert_eq!(secret.line(), want, "{bytes:?}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // Property (hostile): a symbolic link is followed, and the rules hold on the file it names: a link to a file of
    // mode 0600 is read; a link to a file of mode 0644, to a FIFO (never opened) and to no file are refused. Source of
    // truth: docs/spec/security.md#secrets ("a regular file"), the files and links written here.
    #[test]
    fn link_is_held_to_the_file_it_names() {
        let dir = folder("link");
        let link = |name: &str, target: &Path| {
            let path = dir.join(name);
            symlink(target, &path).unwrap();
            path
        };
        let good = link("good", &file(&dir, "secret", MARKER, 0o600));
        assert_eq!(read_secret(&good).unwrap().bytes(), MARKER);
        for (path, want) in [
            (
                link("world", &file(&dir, "w", MARKER, 0o644)),
                "mode 0644: ",
            ),
            (link("fifo", &fifo(&dir, "f")), "a FIFO, not a regular file"),
            (link("dangling", &dir.join("none")), "missing"),
        ] {
            let why = refused(&path).to_string();
            assert!(why.starts_with(want), "{}: {why}", path.display());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // Property (restricted): a file in a folder that the uid may not enter is refused with the error of the system,
    // which names no byte; a file that the uid may not open (mode 0000) is refused by the rule it breaks: its mode, or
    // its owner when another uid runs the process. The uid that the rules compare is the owner of a file this process
    // creates. Source of truth: the permissions of the folder and the file set here, and the owner that the kernel
    // gives a new file. Not as root, which may enter any folder.
    #[test]
    fn unreadable_is_refused() {
        let dir = folder("closed");
        let created = file(&dir, "mine", MARKER, 0o600);
        assert_eq!(euid().unwrap(), std::fs::metadata(&created).unwrap().uid());
        let closed = file(&dir, "closed", MARKER, 0o000);
        let why = refused(&closed);
        assert!(matches!(why, Refused::Mode(0)), "{why:?}");
        let meta = std::fs::metadata(&closed).unwrap();
        let why = read_checked(&closed, &meta, meta.uid() + 1).unwrap_err();
        assert!(matches!(why, Refused::Owner { .. }), "{why:?}");
        std::fs::set_permissions(&dir, Permissions::from_mode(0o000)).unwrap();
        let inside = refused(&created);
        std::fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(
            matches!(&inside, Refused::Unreadable(e) if e.kind() == ErrorKind::PermissionDenied),
            "{inside:?}"
        );
        assert_eq!(inside.to_string(), "Permission denied (os error 13)");
    }

    // Property (restricted): a file of another uid is refused with both uids named. Source of truth:
    // docs/spec/security.md#secrets ("owned by the running uid"); the owner of the file written here. Tests run as one
    // uid, so the other one is the uid that the rules compare against.
    #[test]
    fn other_owner_is_refused() {
        let dir = folder("owner");
        let path = file(&dir, "secret", MARKER, 0o600);
        let meta = std::fs::metadata(&path).unwrap();
        let other = meta.uid() + 1;
        let why = read_checked(&path, &meta, other).unwrap_err();
        assert!(
            matches!(why, Refused::Owner { owner, uid } if owner == meta.uid() && uid == other),
            "{why:?}"
        );
        assert_eq!(
            why.to_string(),
            format!(
                "owned by uid {}, not by uid {other}, which runs bigbrotr",
                meta.uid()
            )
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // Property (race): a file whose mode changes from 0600 to 0644 after the check of its path is the same file at the
    // open, and is refused by the mode it has then. Source of truth: docs/spec/security.md#secrets ("not readable by
    // group or others"); the modes set here.
    #[test]
    fn mode_changed_after_the_check_is_refused() {
        let dir = folder("chmod");
        let path = file(&dir, "secret", MARKER, 0o600);
        let checked = std::fs::metadata(&path).unwrap();
        std::fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
        let why = read_checked(&path, &checked, checked.uid()).unwrap_err();
        assert!(matches!(why, Refused::Mode(0o644)), "{why:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // Property (race): the path names another file at the open than at the check, a regular file or a FIFO put there
    // in between, and the read is refused before a byte is read; the FIFO does not block the open (no writer ever
    // opens it, so a blocking open would never return). Source of truth: the facts of the files written here; FIFO
    // open semantics of fifo(7) ("open for read-only with O_NONBLOCK succeeds even if no one has opened on the write
    // side yet").
    #[test]
    fn swap_is_refused() {
        let dir = folder("swap");
        let checked = file(&dir, "checked", MARKER, 0o600);
        let meta = std::fs::metadata(&checked).unwrap();
        let uid = meta.uid();
        for swapped in [file(&dir, "swapped", b"other\n", 0o600), fifo(&dir, "fifo")] {
            let why = read_checked(&swapped, &meta, uid).unwrap_err();
            assert!(matches!(why, Refused::Replaced), "{why:?}");
            assert_eq!(why.to_string(), "replaced while it was read");
        }
        assert_eq!(read_checked(&checked, &meta, uid).unwrap().bytes(), MARKER);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
