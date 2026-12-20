//! The small simulated machine of the load test (`--machine ssd|hdd`, tests/load/machine.yaml): the stack runs on 4
//! cores, with `memory = "8GB"` and the block IO of its data volumes throttled to a small-SSD or an HDD profile, so
//! the rows are measured on the hardware the product says it supports, beside the numbers of the development host.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

use super::stack::Stack;

/// The cores of the machine.
pub const CORES: usize = 4;
/// `memory` of its `bigbrotr.toml`.
pub const MEMORY: &str = "8GB";

/// A disk profile: bytes and operations a second, read and write (start values, tests/load/machine.yaml).
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Machine {
    /// A small SATA SSD: 400 MB/s and 20,000 IOPS each way.
    Ssd,
    /// One 7,200 rpm disk: 160 MB/s and 150 IOPS each way.
    Hdd,
}

impl Machine {
    /// `(read_bps, write_bps, read_iops, write_iops)`.
    pub fn limits(self) -> (u64, u64, u64, u64) {
        match self {
            Machine::Ssd => (400_000_000, 400_000_000, 20_000, 20_000),
            Machine::Hdd => (160_000_000, 160_000_000, 150, 150),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Machine::Ssd => "ssd",
            Machine::Hdd => "hdd",
        }
    }

    /// `setup.machine` of the report.
    pub fn setup(self, cores: &str, disk: &str) -> Value {
        let (rb, wb, ri, wi) = self.limits();
        json!({
            "profile": self.name(), "cores": cores, "memory": MEMORY, "disk": disk,
            "read_bps": rb, "write_bps": wb, "read_iops": ri, "write_iops": wi,
        })
    }
}

/// The cores of a cpuset list (`16-23`, `0,2-3`), in order; an empty list or one that does not parse is `None`.
pub fn cores_of(list: &str) -> Option<Vec<usize>> {
    let mut out = Vec::new();
    for part in list.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (a, b) = part.split_once('-').unwrap_or((part, part));
        let (a, b): (usize, usize) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
        if a > b {
            return None;
        }
        out.extend(a..=b);
    }
    (!out.is_empty()).then_some(out)
}

/// The split of `cores` (the cpuset of the run, every core of the host when none is set): the last `CORES` for the
/// containers, the others for the harness, which plays the network. Fewer than `CORES + 1` cores is an error.
pub fn split(cores: &[usize]) -> io::Result<(String, String)> {
    if cores.len() <= CORES {
        return Err(io::Error::other(format!(
            "--machine needs more than {CORES} cores: {} given",
            cores.len()
        )));
    }
    let list = |c: &[usize]| c.iter().map(usize::to_string).collect::<Vec<_>>().join(",");
    let at = cores.len() - CORES;
    Ok((list(&cores[at..]), list(&cores[..at])))
}

/// The block device of the folder `dir` as Docker takes it (`/dev/block/MAJ:MIN`), the whole disk when the folder is
/// on a partition (cgroup v2 limits whole disks only).
pub fn disk_of(dir: &Path) -> io::Result<String> {
    let out = Command::new("stat")
        .args(["-c", "%Hd:%Ld"])
        .arg(dir)
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!("stat {}", dir.display())));
    }
    let dev = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let sys = PathBuf::from("/sys/dev/block").join(&dev);
    let whole = if sys.join("partition").exists() {
        std::fs::read_to_string(sys.join("../dev"))?
            .trim()
            .to_owned()
    } else {
        dev
    };
    Ok(format!("/dev/block/{whole}"))
}

/// The stack on the machine `m`: tests/load/machine.yaml beside `compose`, the disk of the Docker root folder, the
/// containers on `containers` (a cpuset list). Returns the stack and the `setup.machine` of the report.
pub fn apply(
    mut stack: Stack,
    compose: &Path,
    m: Machine,
    containers: &str,
) -> io::Result<(Stack, Value)> {
    let root = Command::new("docker")
        .args(["info", "--format", "{{.DockerRootDir}}"])
        .stdin(Stdio::null())
        .output()?;
    if !root.status.success() {
        return Err(io::Error::other("docker info"));
    }
    let disk = disk_of(Path::new(String::from_utf8_lossy(&root.stdout).trim()))?;
    let file = compose
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("machine.yaml");
    stack = stack.and_file(&file);
    let (rb, wb, ri, wi) = m.limits();
    for (name, v) in [
        ("BB_LOAD_DISK", disk.clone()),
        ("BB_LOAD_READ_BPS", rb.to_string()),
        ("BB_LOAD_WRITE_BPS", wb.to_string()),
        ("BB_LOAD_READ_IOPS", ri.to_string()),
        ("BB_LOAD_WRITE_IOPS", wi.to_string()),
        ("BB_LOAD_CPUS", containers.to_owned()),
    ] {
        stack.set_env(name, v);
    }
    Ok((stack, m.setup(containers, &disk)))
}

/// The cores of the run: `BB_LOAD_CPUS` when set, else every core of the host.
pub fn run_cores() -> io::Result<Vec<usize>> {
    if let Some(list) = std::env::var("BB_LOAD_CPUS")
        .ok()
        .filter(|l| !l.trim().is_empty())
    {
        return cores_of(&list).ok_or_else(|| io::Error::other(format!("BB_LOAD_CPUS: {list}")));
    }
    let n = std::thread::available_parallelism().map_or(1, usize::from);
    Ok((0..n).collect())
}

/// Moves every thread of this process onto `cores` (a cpuset list) with `taskset`, so the harness, which plays the
/// network, takes no core of the machine.
pub fn pin_harness(cores: &str) -> io::Result<()> {
    let status = Command::new("taskset")
        .args(["-a", "-p", "-c", cores, &std::process::id().to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!("taskset -a -p -c {cores}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    // Property: a cpuset list reads as its cores; the machine takes the last 4 of them and leaves the others to the
    // harness; 4 cores or fewer, a range that falls, or a word, is refused. Source of truth: the lists written here.
    #[test]
    fn the_machine_takes_the_last_four_cores() {
        assert_eq!(cores_of("16-23").unwrap(), (16..=23).collect::<Vec<_>>());
        assert_eq!(cores_of("0, 2-3").unwrap(), [0, 2, 3]);
        assert!(cores_of("3-1").is_none() && cores_of("a").is_none() && cores_of("").is_none());
        let (machine, harness) = split(&cores_of("16-23").unwrap()).unwrap();
        assert_eq!(
            (machine.as_str(), harness.as_str()),
            ("20,21,22,23", "16,17,18,19")
        );
        assert!(split(&cores_of("0-3").unwrap()).is_err());
        assert_eq!(split(&cores_of("0-4").unwrap()).unwrap().1, "0");
    }

    // Property: the folder of this test is on a block device that /dev/block names, and that device is a whole disk.
    // Source of truth: /sys/dev/block of the kernel.
    #[test]
    fn the_disk_of_a_folder_is_a_whole_disk() {
        let disk = disk_of(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        let dev = disk.strip_prefix("/dev/block/").unwrap();
        assert!(Path::new("/sys/dev/block").join(dev).exists(), "{disk}");
        assert!(
            !Path::new("/sys/dev/block")
                .join(dev)
                .join("partition")
                .exists(),
            "{disk}"
        );
    }
}
