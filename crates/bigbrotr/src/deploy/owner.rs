//! The owner of what a command makes in an install folder (docs/spec/deploy.md#root). No service runs as root, so what
//! root makes there goes to the user of the services.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::fchown;
use std::path::{Path, PathBuf};

use bigbrotr_store::migrations::secret::{Refused, Secret, read_secret, read_secret_of};
use rustix::fs::{AtFlags, CWD, Gid, Mode, OFlags, Uid, chownat, mkdirat, openat, unlinkat};
use rustix::io::Errno;

/// The user and the group of the image (`USER` of the `Dockerfile`).
const IMAGE: (u32, u32) = (65_532, 65_532);

/// How a folder on the way is opened: to go through it, not to read it.
const FOLDER: OFlags = OFlags::PATH.union(OFlags::DIRECTORY).union(OFlags::CLOEXEC);

pub(crate) fn is_root() -> bool {
    rustix::process::geteuid().is_root()
}

/// The user and the group of a new installation: of the person who runs `init`, or of the image when that is root.
pub(crate) fn of_a_new_installation() -> (u32, u32) {
    if is_root() {
        return IMAGE;
    }
    (
        rustix::process::geteuid().as_raw(),
        rustix::process::getegid().as_raw(),
    )
}

/// The user and the group that get what this process makes; `None`: it keeps it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Owner(Option<(u32, u32)>);

impl Owner {
    /// In an installation whose `.env` names `uid` and `gid`.
    pub(crate) fn of(uid: u32, gid: u32) -> Owner {
        Owner((is_root() && uid != 0).then_some((uid, gid)))
    }

    /// Root: what a test makes cannot be given to it.
    #[cfg(test)]
    pub(crate) fn root() -> Owner {
        Owner(Some((0, 0)))
    }

    pub(crate) fn is_another(self) -> bool {
        self.0.is_some()
    }

    /// The first symbolic link on the way to `path`, itself included, where root works for another user: that user can
    /// make one, and it could name any place of the host. So root follows none.
    pub(crate) fn link(self, path: &Path) -> Option<PathBuf> {
        let is_link = |p: &&Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_symlink());
        let links = path.ancestors().filter(is_link);
        links
            .last()
            .filter(|_| self.is_another())
            .map(Path::to_owned)
    }

    /// Gives a file that this process made and holds open.
    pub(crate) fn give(self, file: &File) -> io::Result<()> {
        match self.0 {
            Some((uid, gid)) => fchown(file, Some(uid), Some(gid)),
            None => Ok(()),
        }
    }

    /// Makes the folder `path` and the missing ones above it, and gives those that it made, or leaves none of them.
    pub(crate) fn make(self, path: &Path, mode: u32) -> io::Result<()> {
        let mut made = Vec::new();
        let done = self.open(path, |at, name| {
            match mkdirat(at, name, Mode::from_raw_mode(mode)) {
                Ok(()) => made.push((at.try_clone()?, name.to_owned())),
                // Of another process, since the look for it.
                Err(Errno::EXIST) => return Ok(()),
                Err(e) => return Err(e.into()),
            }
            let Some((uid, gid)) = self.0 else {
                return Ok(());
            };
            let (uid, gid) = (Uid::from_raw(uid), Gid::from_raw(gid));
            let new = openat(at, name, FOLDER | OFlags::NOFOLLOW, Mode::empty())?;
            Ok(chownat(new, "", Some(uid), Some(gid), AtFlags::EMPTY_PATH)?)
        });
        if done.is_err() {
            for (at, name) in made.iter().rev() {
                let _ = unlinkat(at, name.as_os_str(), AtFlags::REMOVEDIR);
            }
        }
        done.map(|_| ())
    }

    /// The place of the file `path`, there or not, whose folder is there.
    pub(crate) fn place(self, path: &Path) -> io::Result<Place> {
        let (Some(name), true) = (path.file_name(), self.is_another()) else {
            return Ok(Place {
                path: path.to_owned(),
                _folder: None,
            });
        };
        let folder = self.open(path.parent().unwrap_or(Path::new("")), |_, _| {
            Err(ErrorKind::NotFound.into())
        })?;
        let held = format!("/proc/self/fd/{}", folder.as_raw_fd());
        Ok(Place {
            path: Path::new(&held).join(name),
            _folder: Some(folder),
        })
    }

    /// Opens the folder `path` from one folder on its way to the next; `missing` makes one that is not there.
    fn open(
        self,
        path: &Path,
        mut missing: impl FnMut(&OwnedFd, &OsStr) -> io::Result<()>,
    ) -> io::Result<OwnedFd> {
        let mut how = FOLDER;
        if self.is_another() {
            how |= OFlags::NOFOLLOW;
        }
        let mut walk = || {
            let mut at = openat(CWD, ".", how, Mode::empty())?;
            for part in path.components() {
                let name = part.as_os_str();
                let mut next = openat(&at, name, how, Mode::empty());
                if matches!(next, Err(Errno::NOENT)) {
                    missing(&at, name)?;
                    next = openat(&at, name, how, Mode::empty());
                }
                at = next?;
            }
            Ok(at)
        };
        walk().map_err(|e: io::Error| match self.link(path) {
            Some(link) => not_followed(&link),
            None => e,
        })
    }

    /// The bytes of a file of the installation, of which this process then gives a copy to its user.
    pub(crate) fn bytes(self, path: &Path) -> io::Result<Vec<u8>> {
        let Some(link) = self.link(path) else {
            let how = if self.is_another() {
                OFlags::NOFOLLOW
            } else {
                OFlags::empty()
            };
            let mut bytes = Vec::new();
            File::from(openat(
                CWD,
                self.place(path)?.path(),
                how | OFlags::CLOEXEC,
                Mode::empty(),
            )?)
            .read_to_end(&mut bytes)?;
            return Ok(bytes);
        };
        Err(not_followed(&link))
    }

    /// A secret file of the installation: it belongs to the user that reads it, or that root works for.
    pub(crate) fn read(self, path: &Path) -> Result<Secret, Refused> {
        match self.0 {
            Some((uid, _)) => read_secret_of(path, uid),
            None => read_secret(path),
        }
    }
}

fn not_followed(link: &Path) -> io::Error {
    io::Error::other(format!(
        "{} is a symbolic link, which root does not follow here",
        link.display()
    ))
}

/// Where a file of the installation is made. Its folder is held open where root works for another user, so a link that
/// takes its name later leads nothing out of it.
pub(crate) struct Place {
    path: PathBuf,
    _folder: Option<OwnedFd>,
}

impl Place {
    /// The file, as this process reaches it now.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Property: when the new owner is refused, `make` leaves no folder that it made and each that was there, and gives an
    /// error. Source of truth: the kernel, which lets no user but root give a file away.
    #[test]
    fn refused_owner_leaves_no_folder() {
        let dir = std::env::temp_dir().join(format!("owner-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let e = Owner::root().make(&dir.join("a/b/c"), 0o700).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::PermissionDenied);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        Owner::default().make(&dir.join("a/b/c"), 0o700).unwrap();
        assert!(dir.join("a/b/c").is_dir());
        Owner::root().make(&dir.join("a/b"), 0o700).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Property: where root works for another user, nothing is made below a link of the installation, also not below one
    /// that takes the place of a folder that is open already; the user itself follows its own links. Source of truth: the
    /// folder that the link names, which stays empty.
    #[test]
    fn root_follows_no_link() {
        let dir = std::env::temp_dir().join(format!("owner-link-{}", std::process::id()));
        let (own, other) = (dir.join("own"), dir.join("other"));
        fs::create_dir_all(own.join("deploy")).unwrap();
        fs::create_dir_all(&other).unwrap();
        std::os::unix::fs::symlink(&other, own.join("data")).unwrap();
        let held = Owner::root().place(&own.join("deploy/file")).unwrap();
        fs::rename(own.join("deploy"), own.join("before")).unwrap();
        std::os::unix::fs::symlink(&other, own.join("deploy")).unwrap();
        fs::write(held.path(), "").unwrap();
        assert!(own.join("before/file").is_file());
        for e in [
            Owner::root()
                .make(&own.join("data/clickhouse"), 0o700)
                .unwrap_err(),
            Owner::root()
                .make(&own.join("deploy/roles/a"), 0o700)
                .unwrap_err(),
            Owner::root().place(&own.join("data/file")).err().unwrap(),
        ] {
            assert!(e.to_string().contains(" is a symbolic link"), "{e}");
        }
        assert_eq!(fs::read_dir(&other).unwrap().count(), 0);
        Owner::default()
            .make(&own.join("data/clickhouse"), 0o700)
            .unwrap();
        assert!(other.join("clickhouse").is_dir());
        fs::remove_dir_all(&dir).unwrap();
    }
}
