//! Files and folders of the host, as a command in a container of it sees them.

use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use bigbrotr_store::disk::Volume;
use bigbrotr_store::save::FILE_MOUNT;
use rustix::fs::{AtFlags, CWD, StatxFlags};

use super::owner::Owner;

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
pub(crate) fn followed(path: &Path) -> Option<PathBuf> {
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
        .mode(super::PRIVATE)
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
