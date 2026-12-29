//! The facts of this machine that `init` and `config check` compare the answers with (docs/spec/config.md#detection):
//! the cores, the memory, and the disk of a folder. They choose nothing. A test reads them under another root than `/`.
//! How fast the disk and the processor are is measured in `probe`.

use std::fs;
use std::path::{Path, PathBuf};

use bigbrotr_store::disk::Volume;

use crate::deploy::env::{free, mount_of, nearest, seen, volume};

pub(crate) mod probe;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Memory {
    pub(crate) total: u64,
    /// `MemAvailable`. The limit of the cgroup of this process is that of its container, not of the machine.
    pub(crate) available: u64,
}

/// The disk of a folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Disk {
    /// `/dev/nvme0n1p2`; the name of the pool or the share for a file system with no device of its own.
    pub(crate) device: String,
    pub(crate) file_system: String,
    /// `NVMe` or `SSD`; `None` when Linux does not say that it is one, as for a virtual disk.
    pub(crate) kind: Option<&'static str>,
    pub(crate) free: u64,
}

/// A folder on the file system of the data folder: a program reads the free space there, also when no engine can say it
/// (docs/spec/flow.md#disk). A service that holds none of the data has an empty one, the `cli` the data folder itself.
const DISK_FOLDER: &str = "BIGBROTR_DISK_DIR";

/// The folder that `DISK_FOLDER` names. A process that writes to ClickHouse looks there for the disk that it syncs
/// (docs/spec/flow.md#one-sync): the proof finds out whether it is on that disk.
pub(crate) fn disk_folder() -> Option<PathBuf> {
    let folder = std::env::var_os(DISK_FOLDER).filter(|path| !path.is_empty())?;
    Some(PathBuf::from(folder))
}

/// The file system of the data folder now; `None` in a process that has no such folder, or not that of the host.
pub(crate) fn data_volume() -> Option<Volume> {
    let folder = disk_folder()?;
    seen(&folder).then(|| volume(&folder)).flatten()
}

pub(crate) fn cores() -> u64 {
    std::thread::available_parallelism().map_or(1, |n| u64::try_from(n.get()).unwrap_or(u64::MAX))
}

/// The memory of the machine whose `proc/meminfo` is under `root`; `None` when it cannot be read.
pub(crate) fn memory(root: &Path) -> Option<Memory> {
    let info = fs::read_to_string(root.join("proc/meminfo")).ok()?;
    let line = |name: &str| -> Option<u64> {
        let line = info.lines().find_map(|l| l.strip_prefix(name))?;
        let kb: u64 = line.split_whitespace().next()?.parse().ok()?;
        kb.checked_mul(1024)
    };
    Some(Memory {
        total: line("MemTotal:")?,
        available: line("MemAvailable:")?,
    })
}

/// The number in the file `name` of the cgroup of this process (cgroup v2); `None` for `max`, which is no limit, and
/// where there is no such file.
pub(crate) fn cgroup(root: &Path, name: &str) -> Option<u64> {
    let text = fs::read_to_string(cgroup_folder(root).join(name)).ok();
    number(text.as_deref())
}

/// The folder of the cgroup of this process.
pub(crate) fn cgroup_folder(root: &Path) -> PathBuf {
    let own = fs::read_to_string(root.join("proc/self/cgroup")).ok();
    root.join(cgroup_dir(own.as_deref()))
}

/// A cgroup file of one number; `max`, no limit, is none.
fn number(text: Option<&str>) -> Option<u64> {
    text?.trim().parse().ok()
}

/// The folder of the cgroup v2 of a process whose `/proc/self/cgroup` is `cgroup`, from the root: `sys/fs/cgroup` and
/// the path of its `0::` line; inside a container with its own cgroup namespace that path is `/`.
fn cgroup_dir(cgroup: Option<&str>) -> PathBuf {
    let path = cgroup
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("0::")))
        .unwrap_or("/");
    Path::new("sys/fs/cgroup").join(path.trim_start_matches('/'))
}

/// The disk of `folder`, or of the nearest folder above it that is there. `None`: the folder is one of the host that is
/// not mounted here.
pub(crate) fn disk(folder: &Path) -> Option<Disk> {
    if !seen(folder) {
        return None;
    }
    let mount = Mount::of(nearest(folder)?)?;
    Some(Disk {
        kind: kind(Path::new("/"), &mount),
        device: mount.source,
        file_system: mount.file_system,
        free: free(folder)?,
    })
}

/// The name of the working folder on the host: in a container the last name of the folder that is mounted here. `None`
/// when the mount does not say it.
pub(crate) fn folder_name() -> Option<String> {
    let here = std::env::current_dir().ok()?;
    let mount = Mount::of(&here)?;
    // Below its mount point the folder has its own name here too.
    let of = if Path::new(&mount.point) == here {
        Path::new(&mount.root)
    } else {
        here.as_path()
    };
    of.file_name()?.to_str().map(str::to_owned)
}

/// A line of `/proc/self/mountinfo` (proc_pid_mountinfo(5)).
#[derive(Debug, PartialEq, Eq)]
struct Mount {
    /// `<major>:<minor>`.
    number: String,
    /// The folder of the file system that is mounted.
    root: String,
    point: String,
    file_system: String,
    source: String,
}

impl Mount {
    /// The mount on which `folder` is.
    fn of(folder: &Path) -> Option<Mount> {
        let mounts = fs::read_to_string("/proc/self/mountinfo").ok()?;
        Mount::find(&mounts, mount_of(folder)?)
    }

    fn find(mounts: &str, id: u64) -> Option<Mount> {
        mounts.lines().find_map(|line| {
            let (mount, of) = line.split_once(" - ")?;
            let mut mount = mount.split(' ');
            let mut of = of.split(' ');
            if mount.next()?.parse() != Ok(id) {
                return None;
            }
            Some(Mount {
                number: mount.nth(1)?.to_owned(),
                root: plain(mount.next()?),
                point: plain(mount.next()?),
                file_system: plain(of.next()?),
                source: plain(of.next()?),
            })
        })
    }
}

/// A path of mountinfo with its spaces, tabs, line ends and backslashes, which Linux writes as `\` and three octal
/// digits.
fn plain(path: &str) -> String {
    [
        ("\\040", " "),
        ("\\011", "\t"),
        ("\\012", "\n"),
        ("\\134", "\\"),
    ]
    .iter()
    .fold(path.to_owned(), |path, (octal, c)| path.replace(octal, c))
}

/// The kind of the disk by its name and the flag `rotational`. Linux sets the flag on every virtual disk of virtio too,
/// so a disk that turns by this flag is one of no known kind.
fn kind(root: &Path, mount: &Mount) -> Option<&'static str> {
    let name = mount.source.strip_prefix("/dev/")?;
    if name.starts_with("nvme") {
        return Some("NVMe");
    }
    let flag = fs::read_to_string(whole_disk(root, mount)?.join("queue/rotational")).ok()?;
    (flag.trim() == "0").then_some("SSD")
}

/// The folder of the disk of `mount` in `/sys`. A partition has no queue of its own: it is a folder in that of its disk.
/// `None`: a file system with no disk of this machine, as one of the network.
fn whole_disk(root: &Path, mount: &Mount) -> Option<PathBuf> {
    let block = fs::canonicalize(root.join("sys/dev/block").join(&mount.number)).ok()?;
    let mut of = block.ancestors().take(2);
    of.find(|disk| disk.join("queue").is_dir())
        .map(Path::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of its own that stands for `/`, with `files`.
    fn root(files: &[(&str, &str)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("bigbrotr-machine-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (path, text) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        root
    }

    const MEMINFO: &str =
        "MemTotal:       62500000 kB\nMemFree:         1000000 kB\nMemAvailable:   56835938 kB\n";

    // Property: the memory of the machine is what meminfo says, whatever limit the cgroup of this process has, which is
    // that of its container; a meminfo without its lines gives no answer. The limit is the number in the folder of the
    // process: `max` and a cgroup without the file are none, and a cgroup v1 names no folder. Source of truth: the
    // formats of proc_meminfo(5) and of the cgroup v2 documentation of Linux, written by hand: 62,500,000 kB = 64.0 GB.
    #[test]
    fn memory_of_the_machine_and_of_the_cgroup() {
        let of = |files: &[(&str, &str)]| {
            let root = root(&[&[("proc/meminfo", MEMINFO)], files].concat());
            let all = memory(&root).unwrap();
            assert_eq!((all.total, all.available), (64_000_000_000, 58_200_000_512));
            cgroup(&root, "memory.max")
        };
        let limit = "sys/fs/cgroup/memory.max";
        assert_eq!(of(&[]), None);
        assert_eq!(of(&[(limit, "max\n")]), None);
        assert_eq!(of(&[(limit, "3400000000\n")]), Some(3_400_000_000));
        let own = "sys/fs/cgroup/system.slice/docker-1.scope/memory.max";
        let of_docker = ("proc/self/cgroup", "0::/system.slice/docker-1.scope\n");
        assert_eq!(of(&[of_docker, (own, "7\n"), (limit, "9\n")]), Some(7));
        let v1 = ("proc/self/cgroup", "12:memory:/docker/1\n");
        assert_eq!(of(&[v1, (limit, "9\n")]), Some(9));
        assert_eq!(memory(&root(&[("proc/meminfo", "MemTotal: x kB\n")])), None);
        assert_eq!(memory(&root(&[])), None);
    }

    // Property: a line of mountinfo gives the device, the file system and the mounted folder, also with optional fields
    // and an escaped space, and the kind of a disk is NVMe by its name, SSD by the flag of its disk or of the disk of its
    // partition, and unknown for a disk that turns, a virtual one and a file system with no device. Source of truth:
    // proc_pid_mountinfo(5) and the layout of /sys/dev/block, written by hand.
    #[test]
    fn disk_of_a_mount() {
        let mounts = "24 1 8:16 / / rw shared:1 - ext4 /dev/sda1 rw\n\
                      1018 1009 8:17 /srv/u/my\\040relays /run/bigbrotr rw,noatime - xfs /dev/sdb1 rw,attr2\n";
        let mount = Mount::find(mounts, 1018).unwrap();
        assert_eq!(mount.root, "/srv/u/my relays");
        assert_eq!(
            (mount.point.as_str(), mount.number.as_str()),
            ("/run/bigbrotr", "8:17")
        );
        assert_eq!(
            (mount.file_system.as_str(), mount.source.as_str()),
            ("xfs", "/dev/sdb1")
        );
        assert_eq!(Mount::find(mounts, 1), None);

        let root = root(&[
            ("sys/block/sdb/queue/rotational", "0\n"),
            ("sys/block/sdb/sdb1/partition", "1\n"),
            ("sys/block/vda/queue/rotational", "1\n"),
        ]);
        fs::create_dir_all(root.join("sys/dev/block")).unwrap();
        for (number, disk) in [("8:17", "sdb/sdb1"), ("8:16", "sdb"), ("254:0", "vda")] {
            let link = root.join("sys/dev/block").join(number);
            std::os::unix::fs::symlink(format!("../../block/{disk}"), link).unwrap();
        }
        let of = |number: &str, source: &str| {
            let mount = Mount {
                number: number.into(),
                source: source.into(),
                ..Mount::find(mounts, 24).unwrap()
            };
            kind(&root, &mount)
        };
        assert_eq!(of("8:17", "/dev/sdb1"), Some("SSD"));
        assert_eq!(of("8:16", "/dev/sdb"), Some("SSD"));
        assert_eq!(of("254:0", "/dev/vda"), None);
        assert_eq!(of("259:2", "/dev/nvme0n1p2"), Some("NVMe"));
        assert_eq!(of("0:40", "tank/data"), None);
        assert_eq!(of("9:9", "/dev/sdz"), None);
    }

    // Property: the facts of the machine that runs this test are there. Source of truth: the free bytes of statvfs(3)
    // of the same folder, and the kernel, which has at least one core.
    #[test]
    fn this_machine() {
        assert!(cores() >= 1);
        let memory = memory(Path::new("/")).unwrap();
        assert!(memory.available > 0 && memory.available <= memory.total);
        let disk = disk(&std::env::temp_dir().join("not/there")).unwrap();
        assert!(!disk.file_system.is_empty() && disk.free > 0);
        let here = std::env::current_dir().unwrap();
        assert_eq!(
            folder_name().as_deref(),
            here.file_name().and_then(|n| n.to_str())
        );
    }
}
