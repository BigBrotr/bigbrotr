//! The owner of what a command makes in an install folder (docs/spec/deploy.md#root). No service runs as root, so what
//! root makes there goes to the user of the services.

use std::fs::{self, DirBuilder, File};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{DirBuilderExt, fchown, lchown};
use std::path::Path;

use bigbrotr_store::migrations::secret::{Refused, Secret, read_secret, read_secret_of};

/// The user and the group of the image (`USER` of the `Dockerfile`).
const IMAGE: (u32, u32) = (65_532, 65_532);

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

    /// Whether `path` is a symbolic link on which this process must not write: the user that root works for can make one.
    pub(crate) fn refuses(self, path: &Path) -> bool {
        self.is_another() && fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink())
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
        let mut missing: Vec<&Path> = path
            .ancestors()
            .take_while(|p| !p.as_os_str().is_empty() && !p.is_dir())
            .collect();
        let mut made = Vec::new();
        let done = (|| {
            while let Some(folder) = missing.pop() {
                match DirBuilder::new().mode(mode).create(folder) {
                    Ok(()) => made.push(folder),
                    // Of another process, since the look above.
                    Err(e) if e.kind() == ErrorKind::AlreadyExists && folder.is_dir() => continue,
                    Err(e) => return Err(e),
                }
                if let Some((uid, gid)) = self.0 {
                    lchown(folder, Some(uid), Some(gid))?;
                }
            }
            Ok(())
        })();
        if done.is_err() {
            for folder in made.into_iter().rev() {
                let _ = fs::remove_dir(folder);
            }
        }
        done
    }

    /// A secret file of the installation: it belongs to the user that reads it, or that root works for.
    pub(crate) fn read(self, path: &Path) -> Result<Secret, Refused> {
        match self.0 {
            Some((uid, _)) => read_secret_of(path, uid),
            None => read_secret(path),
        }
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
}
