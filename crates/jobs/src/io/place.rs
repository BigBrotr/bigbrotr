//! Whether the files of a path outlive the command (docs/spec/cli.md#import, "Which path"). The `cli` service of
//! `compose.yaml` runs a command in a container that ends with it and sees the install folder alone.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use super::Error;

/// The working folder of the `cli` service, where the install folder is. A data folder of the host below this path cannot be
/// mounted at its own path; a host empties `/run` at each start, so no person has one there.
pub const INSTALL: &str = "/run/bigbrotr";
/// The file systems of the container itself.
const OWN: [&str; 4] = ["/", "/tmp", "/dev", "/dev/shm"];
/// The most links that a path goes through, as the kernel has it.
const LINKS_MAX: usize = 40;

/// The command runs in the `cli` service, which sees the install folder alone: its working folder is `INSTALL`, that of
/// a static binary or a CI runner is not.
pub fn in_cli_service() -> bool {
    std::env::current_dir().is_ok_and(|here| here == Path::new(INSTALL))
}

/// Refuses `path` when the command runs in the `cli` service and the path is on a file system of the container.
pub(super) fn check(path: &Path, command: &str) -> Result<(), Error> {
    if !in_cli_service() {
        return Ok(());
    }
    let own: BTreeSet<u64> = OWN.iter().filter_map(|p| device(Path::new(p))).collect();
    let Some(path) = outside(&Path::new(INSTALL).join(path), &own) else {
        return Ok(());
    };
    // A folder over `/`, `/tmp` or `/dev` of the container would hide the files that the command needs.
    let volume = path
        .parent()
        .filter(|p| p.parent().is_some() && !["/tmp", "/dev"].iter().any(|own| p.starts_with(own)))
        .map(Path::display);
    let mut reason = "this command runs in a container that sees only the install folder\n\
                      put the folder there"
        .to_owned();
    let mut fix = String::new();
    if let Some(volume) = volume {
        reason.push_str(&format!(
            ", or open its disk: in compose.override.yaml\n  \
             services: {{cli: {{volumes: [\"{volume}:{volume}\"]}}}}\nthen:"
        ));
        fix = format!("bigbrotr config env\n{command}");
    }
    Err(Error::Place {
        path: path.display().to_string(),
        reason,
        fix,
    })
}

fn device(path: &Path) -> Option<u64> {
    fs::metadata(path).ok().map(|meta| meta.dev())
}

/// `path` after its links, when the nearest folder of it that exists is on a device of `own`. A link can point to
/// nothing: its target is the place where the file would be.
fn outside(path: &Path, own: &BTreeSet<u64>) -> Option<PathBuf> {
    let real = resolved(path);
    let nearest = real.ancestors().find_map(device);
    nearest
        .is_some_and(|dev| own.contains(&dev))
        .then_some(real)
}

/// `path` with each link of it replaced by its target, and with no `.` and `..`; the part behind the last folder that
/// exists stays as it is.
fn resolved(path: &Path) -> PathBuf {
    let mut left: Vec<PathBuf> = parts(path);
    let mut real = PathBuf::from("/");
    let mut links = 0;
    while let Some(part) = left.pop() {
        if part == Path::new("..") {
            real.pop();
            continue;
        }
        let next = real.join(part);
        match fs::read_link(&next) {
            Ok(target) if links < LINKS_MAX => {
                links += 1;
                if target.is_absolute() {
                    real = PathBuf::from("/");
                }
                left.extend(parts(&target));
            }
            _ => real = next,
        }
    }
    real
}

/// The names of a path, the last one first.
fn parts(path: &Path) -> Vec<PathBuf> {
    path.components()
        .rev()
        .filter(|c| matches!(c, Component::Normal(_) | Component::ParentDir))
        .map(|c| PathBuf::from(c.as_os_str()))
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::collections::BTreeSet;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::Path;

    use super::{device, outside, resolved};

    // Property: a path is judged by the place where its files are or would be: after each link of it, also one that
    // points to nothing or through another, and by the nearest folder of it that exists. Source of truth: the folders
    // and the links made here, on the device of this folder and on the one of `/proc`.
    #[test]
    fn the_place_of_a_path() {
        let name = format!("bigbrotr-place-{}", std::process::id());
        let root = std::env::temp_dir().join(name);
        fs::create_dir_all(root.join("exports")).unwrap();
        let root = root.canonicalize().unwrap();
        for (link, target) in [
            ("inside", "exports"),
            ("up", "exports/../exports"),
            ("out", "/proc/none/x"),
            ("twice", "out"),
            ("loop", "loop"),
        ] {
            symlink(target, root.join(link)).unwrap();
        }
        for (path, real) in [
            ("exports/new/may", root.join("exports/new/may")),
            ("./exports/./../exports", root.join("exports")),
            ("inside/new", root.join("exports/new")),
            ("up/new", root.join("exports/new")),
            ("out/may", "/proc/none/x/may".into()),
            ("twice/may", "/proc/none/x/may".into()),
            ("/proc/../proc/none", "/proc/none".into()),
            ("loop/may", root.join("loop/may")),
        ] {
            assert_eq!(resolved(&root.join(path)), real, "{path}");
        }
        let own = BTreeSet::from([device(Path::new("/proc")).unwrap()]);
        for (path, there) in [
            ("exports/new/may", None),
            ("inside/new", None),
            ("out", Some("/proc/none/x")),
            ("/proc/none", Some("/proc/none")),
        ] {
            let real = outside(&root.join(path), &own);
            assert_eq!(real.as_deref(), there.map(Path::new), "{path}");
        }
        fs::remove_dir_all(&root).unwrap();
    }
}
