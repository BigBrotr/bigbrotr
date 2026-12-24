//! The probe of the host (docs/spec/deploy.md#host-probe): the synced writes a second of the disk of the data folder
//! and the signature checks a second of a core. `init` runs it before its questions, `doctor --probe` after its checks.
//! The same numbers are judged in one place, `Measured::judge`, against the need of the configured relays.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::hint::black_box;
use std::io;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bigbrotr_core::verify;
use bigbrotr_core::{EventId, PubKey};
use bigbrotr_store::ops::doctor::{
    DiskSpeed, DiskState, Finding, HostProbe, MemoryRoom, ProcessorSpeed, Severity,
};

use super::{Memory, Mount, whole_disk};
use crate::config::{Config, Cpus, Derived, size};
use crate::deploy::env::{nearest, seen};
use crate::host::{Signals, Stopped};
use crate::render::form::{gb1, ratio, thousands};

/// The one file of a probe, in the data folder. A probe that was killed leaves it to the next one.
const FILE: &str = ".bigbrotr-probe";
/// What each write syncs, at the same place of the file, so the probe never takes more of the disk than this.
const BLOCK: [u8; 4096] = [0x42; 4096];
/// The synced writes a second that a disk has to give (start value). An HDD of 7,200 turns a minute gives at most 120,
/// one a turn, and a small SSD about 1,000: the limit is 1.7 times the one and a fifth of the other.
const NEEDED: u64 = 200;
/// Where a probe ends: after 2,000 writes, or after `SHORT` once the disk is known as good or busy, where more writes
/// would only load it more; one with no sign of a faster disk than an HDD has 10 s to show it.
const END: End = End {
    writes: 2_000,
    time: Duration::from_secs(10),
};
const SHORT: Duration = Duration::from_secs(2);
/// The stretch of `best_per_s`: a loaded SSD has one between two stalls, an HDD has none.
const CALM: Duration = Duration::from_millis(500);
/// The operations of a disk for one synced write: its block, and the journal of the file system.
const PER_WRITE: u64 = 3;
/// The signature checks run in short batches, of about 1 ms: the fastest is the speed of the core, whatever other
/// programs and the limit of a container take from the others.
const BATCH: u64 = 16;
const BATCHES: usize = 64;
/// The end of the batches on a host that gives the probe almost no time.
const BATCHES_END: Duration = Duration::from_secs(2);
/// A write from this long on is worth a word also on a disk that gives what is needed.
pub(crate) const STALL_MS: u64 = 1_000;

/// What a person on a terminal reads while the probe runs.
pub(crate) const RUNS: &str = "measuring the disk and the processor, 2 to 10 seconds";

/// What a probe measured, before the relays are known.
pub(crate) struct Measured {
    /// The data folder, as `.env` names it.
    folder: String,
    disk: Result<Disk, Unmeasured>,
    /// Of one core.
    signatures_per_s: u64,
    memory: Option<Memory>,
}

/// What the configured relays need of the host.
pub(crate) struct Need {
    signatures_per_s: u64,
    /// The part of the processor that collect may use, in hundredths of a core.
    collect: u64,
    /// `memory` of the file, the computed need, and the need with the text index.
    memory: u64,
    computed: u64,
    with_index: u64,
}

/// The writes and the time after which a probe ends.
#[derive(Clone, Copy)]
struct End {
    writes: usize,
    time: Duration,
}

/// The writes of a probe and what else the disk did meanwhile.
#[derive(Debug, Default)]
struct Disk {
    writes: Writes,
    others_per_s: Option<u64>,
}

/// Why the disk was not measured.
#[derive(Debug)]
enum Unmeasured {
    /// A folder of the host that this container has not.
    NotHere,
    /// A link to a folder that is not there.
    DeadLink,
    /// Another probe measures the folder: two at once would each see half of the disk.
    Taken,
    /// No write ended in the time of the probe.
    NoAnswer,
    Refused(io::Error),
}

/// A part of the host that does not carry the relays, or that was not measured.
pub(crate) struct Short {
    key: &'static str,
    /// What is there and what is needed, then what it means; whole sentences.
    says: String,
    /// The ways forward of an installation.
    fix: Vec<String>,
    /// The way forward of `init`, before anything is written; a whole sentence.
    before: String,
}

impl Short {
    pub(crate) fn finding(self) -> Finding {
        Finding {
            key: self.key.to_owned(),
            severity: Severity::Warning,
            detail: self.says,
            fix: self.fix,
        }
    }

    /// The warning of `init`.
    pub(crate) fn sentence(&self) -> String {
        format!("{} {}", self.says, self.before)
    }
}

impl Need {
    /// On a machine of `cores` cores.
    pub(crate) fn of(config: &Config, derived: &Derived, cores: u64) -> Need {
        Need {
            signatures_per_s: derived.new_events_per_s(),
            collect: Cpus::of(config.cores.of(cores)).collect,
            memory: derived.memory,
            computed: derived.need,
            with_index: derived.memory_need(),
        }
    }

    /// The checks a second of collect, on cores that do `per_core` each.
    fn collect_per_s(&self, per_core: u64) -> u64 {
        per_core.saturating_mul(self.collect) / 100
    }
}

/// Measures the host for the data folder `folder`, in 0.1 to 10 s. From its start on SIGINT and SIGTERM end the process
/// here, also after the probe: a process that has taken a signal over once never gets its default back.
pub(crate) fn measure(folder: &str) -> Measured {
    let left = Left::default();
    let folder_here = Path::new(folder);
    // With no handler a signal ends the process as before, and the next probe removes the file.
    let _ = ends_clean(&left);
    Measured {
        signatures_per_s: signatures(),
        disk: probe(folder_here, &left, END),
        memory: super::memory(Path::new("/")),
        folder: folder.to_owned(),
    }
}

impl Measured {
    /// The document of the numbers against `need`, and each part that falls short; `need` is `None` with no valid file.
    pub(crate) fn judge(&self, need: Option<&Need>) -> (HostProbe, Vec<Short>) {
        let mut short = Vec::new();
        let mut not_measured = Vec::new();
        let folder = &self.folder;
        let disk = match &self.disk {
            Ok(disk) => {
                let speed = disk.speed();
                short.extend(slow_disk(folder, &speed));
                Some(speed)
            }
            Err(why) => {
                let says = format!("the disk of {folder} was not measured: {}", why.says());
                not_measured.push(says.clone());
                short.push(Short {
                    key: "probe.disk",
                    says: says + ".",
                    fix: vec![why.fix(folder)],
                    before: match why {
                        Unmeasured::NotHere => format!("After the start: {}.", why.fix(folder)),
                        _ => "After the start: ./bigbrotr doctor --probe.".to_owned(),
                    },
                });
                None
            }
        };
        let processor = ProcessorSpeed {
            signatures_per_core_per_s: self.signatures_per_s,
            collect_per_s: need.map(|n| n.collect_per_s(self.signatures_per_s)),
            needed_per_s: need.map(|n| n.signatures_per_s),
        };
        short.extend(need.and_then(|need| slow_processor(self.signatures_per_s, need)));
        let memory = self.memory.map(|m| MemoryRoom {
            total_bytes: m.total,
            available_bytes: m.available,
            needed_bytes: need.map(|n| n.with_index),
        });
        if memory.is_none() {
            not_measured.push("the memory: /proc/meminfo cannot be read".to_owned());
        }
        not_measured.push("the network: see bigbrotr status while collect runs".to_owned());
        let probe = HostProbe {
            disk,
            processor,
            memory,
            not_measured,
        };
        (probe, short)
    }

    /// The disk is as slow as an HDD, and no other program is the cause.
    pub(crate) fn is_on_a_slow_disk(&self) -> bool {
        self.disk
            .as_ref()
            .is_ok_and(|disk| disk.speed().state == DiskState::TooSlow)
    }

    /// The memory of this machine against the relays of its file. `init` compares its answers itself, one by one.
    pub(crate) fn memory_short(&self, need: &Need) -> Option<Short> {
        let total = self.memory?.total;
        let (says, fix) = if need.memory > total {
            (
                format!(
                    "memory = \"{}\" is above the {} GB of RAM of this machine.",
                    size::text(need.memory),
                    gb1(total)
                ),
                "a smaller memory in bigbrotr.toml, or a machine with more",
            )
        } else if need.computed > need.memory {
            (
                format!(
                    "the configured relays need {} GB and memory = \"{}\": the relays beyond the live sockets get one \
                     revisit a day.",
                    gb1(need.computed),
                    size::text(need.memory)
                ),
                "bigbrotr config check: names the longest list that this memory carries",
            )
        } else if need.with_index > need.memory {
            (
                format!(
                    "the configured relays need {} GB with the text index and memory = \"{}\": the text index can \
                     stop by itself; collection goes on.",
                    gb1(need.with_index),
                    size::text(need.memory)
                ),
                "a larger memory in bigbrotr.toml, or enabled = false in its [search]",
            )
        } else {
            return None;
        };
        Some(Short {
            key: "probe.memory",
            says,
            fix: vec![fix.to_owned()],
            before: String::new(),
        })
    }
}

/// A disk under the need: busy with other programs, or as slow as an HDD.
fn slow_disk(folder: &str, disk: &DiskSpeed) -> Option<Short> {
    let given = match disk.synced_writes_per_s {
        0 => "less than one synced write".to_owned(),
        1 => "1 synced write".to_owned(),
        n => format!("{n} synced writes"),
    };
    let needed = disk.needed_per_s;
    let (says, fix, before) = match disk.state {
        DiskState::Ok => return None,
        DiskState::Busy => {
            let others = match disk.others_per_s.filter(|n| *n >= NEEDED) {
                Some(n) => format!(
                    "Other programs use it now, with {} operations a second",
                    thousands(n)
                ),
                None => format!(
                    "In its best half second it gave {}, so something else holds it",
                    thousands(disk.best_per_s)
                ),
            };
            (
                format!(
                    "the disk of {folder} is slow now: {given} a second, and BigBrotr needs {needed}. {others}. A disk \
                     that stays this slow is as slow as an HDD, which is not supported."
                ),
                "bigbrotr doctor --probe: measure again when the other programs are quiet, the engines of BigBrotr \
                 among them"
                    .to_owned(),
                "To measure again: ./bigbrotr doctor --probe.",
            )
        }
        DiskState::TooSlow => (
            format!(
                "the disk of {folder} is too slow: {given} a second, and BigBrotr needs {needed}. It is an HDD or as \
                 slow as one: an HDD is not supported, and a disk this slow is the usual cause of slowness."
            ),
            format!(
                "move the data folder to an SSD: {}",
                crate::site::here("disk#move")
            ),
            "On an SSD elsewhere: --data <dir>.",
        ),
    };
    Some(Short {
        key: "probe.disk",
        says,
        fix: vec![fix],
        before: before.to_owned(),
    })
}

/// A processor that checks the new events of the relays slower than they can come.
fn slow_processor(per_core: u64, need: &Need) -> Option<Short> {
    let most = need.collect_per_s(per_core);
    if most >= need.signatures_per_s {
        return None;
    }
    Some(Short {
        key: "probe.processor",
        says: format!(
            "the processor is slow for these relays: collect can check {} signatures a second with its {} cores, and \
             live and history bring up to {}. Live comes first, and history takes longer.",
            thousands(most),
            ratio(need.collect, 100),
            thousands(need.signatures_per_s)
        ),
        fix: vec!["more cores, or a lower bandwidth in [resources] of bigbrotr.toml".to_owned()],
        before: "More cores, or a lower bandwidth in [resources].".to_owned(),
    })
}

impl Unmeasured {
    fn says(&self) -> String {
        match self {
            Unmeasured::NotHere => "this container has not this folder of the host".to_owned(),
            Unmeasured::DeadLink => "it is a link to a folder that is not there".to_owned(),
            Unmeasured::Taken => "another probe of this folder runs now".to_owned(),
            Unmeasured::NoAnswer => format!(
                "no synced write of 4 KiB ended in {} s, so the disk fails or other programs hold it",
                END.time.as_secs()
            ),
            Unmeasured::Refused(e) => format!("the probe cannot write in it: {e}"),
        }
    }

    fn fix(&self, folder: &str) -> String {
        match self {
            // The container of the commands has the install folder and what is in it.
            Unmeasured::NotHere if Path::new(folder).is_absolute() => {
                let mount = bigbrotr_core::shell_word(&format!("{folder}:{folder}")).into_owned();
                format!("docker compose run --rm -v {mount} cli doctor --probe")
            }
            Unmeasured::NotHere | Unmeasured::DeadLink => {
                "name the folder itself in BIGBROTR_DATA of .env, then: bigbrotr config env".to_owned()
            }
            Unmeasured::Taken => {
                "bigbrotr doctor --probe: again when the other probe has ended, in 10 s at most".to_owned()
            }
            Unmeasured::NoAnswer => {
                "docker compose ps: when nothing works on the disk and it stays so, read the kernel log of the host"
                    .to_owned()
            }
            Unmeasured::Refused(e) if e.kind() == io::ErrorKind::StorageFull => {
                format!("free space on the disk of {folder}, then: bigbrotr doctor --probe")
            }
            Unmeasured::Refused(_) => format!(
                "run it as the user of the installation, who owns the folder: ls -ld {}",
                bigbrotr_core::shell_word(folder)
            ),
        }
    }
}

impl Disk {
    fn state(&self) -> DiskState {
        // The signs of a faster disk than an HDD: 200 a second for half a second, or as many for other programs.
        let enough = |per_s: u64| per_s >= NEEDED;
        if enough(self.writes.per_s()) {
            DiskState::Ok
        } else if self.others_per_s.is_some_and(enough) || enough(self.writes.best_per_s()) {
            DiskState::Busy
        } else {
            DiskState::TooSlow
        }
    }

    fn speed(&self) -> DiskSpeed {
        DiskSpeed {
            synced_writes_per_s: self.writes.per_s(),
            needed_per_s: NEEDED,
            state: self.state(),
            best_per_s: self.writes.best_per_s(),
            longest_ms: millis(self.writes.longest),
            others_per_s: self.others_per_s,
        }
    }

    fn is_measured(&self, end: End) -> bool {
        let writes = &self.writes;
        writes.ends.len() >= end.writes
            || writes.time >= end.time
            || (writes.time >= SHORT && self.state() != DiskState::TooSlow)
    }
}

fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

/// Synced writes, one after the other.
#[derive(Debug, Default)]
struct Writes {
    /// When each write ended, from the start of the first.
    ends: Vec<Duration>,
    /// All of the time, with a last write that did not end.
    time: Duration,
    longest: Duration,
}

impl Writes {
    fn add(&mut self, took: Duration) {
        self.held(took);
        self.ends.push(self.time);
    }

    /// A write that has not ended after `for_now`.
    fn held(&mut self, for_now: Duration) {
        self.time += for_now;
        self.longest = self.longest.max(for_now);
    }

    /// The writes that ended.
    fn count(&self) -> u64 {
        u64::try_from(self.ends.len()).unwrap_or(u64::MAX)
    }

    fn per_s(&self) -> u64 {
        rate(self.count(), self.time)
    }

    /// The most writes that began and ended in one stretch of `CALM`, as a rate; the rate of the whole where that is
    /// more.
    fn best_per_s(&self) -> u64 {
        // The writes before the stretch, and when its first write began: the end of the last one before it.
        let (mut before, mut began) = (0, Duration::ZERO);
        let mut earlier = self.ends.iter();
        let mut most = 0;
        for (end, count) in self.ends.iter().zip(1..) {
            while *end - began > CALM {
                began = *earlier.next().unwrap_or(end);
                before += 1;
            }
            most = most.max(count - before);
        }
        rate(most, CALM).max(self.per_s())
    }
}

/// `count` in `time`, a second.
fn rate(count: u64, time: Duration) -> u64 {
    let nanos = time.as_nanos().max(1);
    u64::try_from(u128::from(count) * 1_000_000_000 / nanos).unwrap_or(u64::MAX)
}

/// The disk by the writes of `results`, until they are enough, at most for the time of `end`: a write that a full queue
/// holds ends when it ends, and the probe does not wait for it. `others`: the operations a second of other programs up
/// to now, beside so many writes of the probe.
fn watch(
    results: &Receiver<io::Result<Duration>>,
    others: impl Fn(u64) -> Option<u64>,
    end: End,
) -> Result<Disk, Unmeasured> {
    let started = Instant::now();
    let mut disk = Disk::default();
    while !disk.is_measured(end) {
        let writes = &mut disk.writes;
        match results.recv_timeout(end.time.saturating_sub(started.elapsed())) {
            Ok(result) => writes.add(result.map_err(Unmeasured::Refused)?),
            Err(_) if writes.ends.is_empty() => return Err(Unmeasured::NoAnswer),
            Err(_) => writes.held(end.time.saturating_sub(writes.time)),
        }
        disk.others_per_s = others(disk.writes.count());
    }
    Ok(disk)
}

/// The folder that the probe writes in: the data folder, or, before it is there, the nearest one above it, on the disk
/// that it will be on.
fn place(folder: &Path) -> Result<&Path, Unmeasured> {
    if !seen(folder) {
        return Err(Unmeasured::NotHere);
    }
    if folder.is_symlink() && !folder.exists() {
        return Err(Unmeasured::DeadLink);
    }
    nearest(folder).ok_or(Unmeasured::NotHere)
}

fn probe(folder: &Path, left: &Left, end: End) -> Result<Disk, Unmeasured> {
    let at = place(folder)?;
    let folder = File::open(at).map_err(Unmeasured::Refused)?;
    // The lock goes with the process, so a probe that was killed holds none. A network disk may have no locks: that
    // folder is measured without one.
    if let Err(TryLockError::WouldBlock) = folder.try_lock() {
        return Err(Unmeasured::Taken);
    }
    let path = at.join(FILE);
    match fs::remove_file(&path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(Unmeasured::Refused(e)),
        _ => {}
    }
    let file = left.make(path).map_err(Unmeasured::Refused)?;
    let measured = measured(file, Operations::of(at), end);
    drop(left.remove());
    measured
}

/// Writes into `file` in a thread of its own and watches it until `end`.
fn measured(file: File, operations: Option<Operations>, end: End) -> Result<Disk, Unmeasured> {
    let before = operations.as_ref().and_then(Operations::done);
    let started = Instant::now();
    let (results, watched) = mpsc::channel();
    let writes = move || {
        let mut goes_on = true;
        while goes_on {
            let begun = Instant::now();
            let result = file.write_all_at(&BLOCK, 0).and_then(|()| file.sync_all());
            goes_on = result.is_ok();
            // Nobody watches any more: the probe has ended.
            goes_on &= results.send(result.map(|()| begun.elapsed())).is_ok();
        }
    };
    std::thread::Builder::new()
        .spawn(writes)
        .map_err(Unmeasured::Refused)?;
    let others = |writes: u64| {
        let done = operations.as_ref()?.done()?.saturating_sub(before?);
        let own = PER_WRITE.saturating_mul(writes);
        Some(rate(done.saturating_sub(own), started.elapsed()))
    };
    watch(&watched, others, end)
}

/// The counter of the reads and writes of a disk (Documentation/block/stat.rst of Linux).
struct Operations(PathBuf);

impl Operations {
    /// Of the whole disk under `folder`; `None` for a file system with no disk of its own, as one of the network.
    fn of(folder: &Path) -> Option<Operations> {
        let disk = whole_disk(Path::new("/"), &Mount::of(folder)?)?;
        Some(Operations(disk.join("stat")))
    }

    fn done(&self) -> Option<u64> {
        let text = fs::read_to_string(&self.0).ok()?;
        let field = |n| text.split_whitespace().nth(n)?.parse::<u64>().ok();
        field(0)?.checked_add(field(4)?)
    }
}

/// The file of the probe that runs, as the end of the process finds it.
#[derive(Clone, Default)]
struct Left(Arc<Mutex<Option<PathBuf>>>);

impl Left {
    fn lock(&self) -> MutexGuard<'_, Option<PathBuf>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn make(&self, path: PathBuf) -> io::Result<File> {
        let mut left = self.lock();
        // Never a file that is there: what a link of this name points to is not of the probe.
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        *left = Some(path);
        Ok(file)
    }

    /// Removes the file, when there is one. Who keeps the guard lets no other be made.
    fn remove(&self) -> MutexGuard<'_, Option<PathBuf>> {
        let mut left = self.lock();
        if let Some(path) = left.take() {
            let _ = fs::remove_file(path);
        }
        left
    }
}

/// From now on SIGINT and SIGTERM remove the file of `left` and end the process, with the code that a shell gives for
/// them.
fn ends_clean(left: &Left) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let mut signals = {
        let _runtime = runtime.enter();
        Signals::new()?
    };
    let left = left.clone();
    let ends = move || {
        let stopped = runtime.block_on(signals.next());
        let _kept = left.remove();
        std::process::exit(match stopped {
            Stopped::Interrupt => 130,
            Stopped::Term => 143,
        });
    };
    std::thread::Builder::new().spawn(ends).map(drop)
}

/// The signature checks that a core does in a second.
fn signatures() -> u64 {
    let started = Instant::now();
    let mut fastest = Duration::MAX;
    for _ in 0..BATCHES {
        let begun = Instant::now();
        for _ in 0..BATCH {
            // The check itself is what is measured, and it does not read what it gave before.
            let _ = black_box(verify::signature(&SIGNED, &SIGNER, black_box(&SIGNATURE)));
        }
        fastest = fastest.min(begun.elapsed());
        if started.elapsed() >= BATCHES_END {
            break;
        }
    }
    rate(BATCH, fastest)
}

/// The test vector 1 of BIP-340.
const SIGNER: PubKey = PubKey([
    0xdf, 0xf1, 0xd7, 0x7f, 0x2a, 0x67, 0x1c, 0x5f, 0x36, 0x18, 0x37, 0x26, 0xdb, 0x23, 0x41, 0xbe,
    0x58, 0xfe, 0xae, 0x1d, 0xa2, 0xde, 0xce, 0xd8, 0x43, 0x24, 0x0f, 0x7b, 0x50, 0x2b, 0xa6, 0x59,
]);
const SIGNED: EventId = EventId([
    0x24, 0x3f, 0x6a, 0x88, 0x85, 0xa3, 0x08, 0xd3, 0x13, 0x19, 0x8a, 0x2e, 0x03, 0x70, 0x73, 0x44,
    0xa4, 0x09, 0x38, 0x22, 0x29, 0x9f, 0x31, 0xd0, 0x08, 0x2e, 0xfa, 0x98, 0xec, 0x4e, 0x6c, 0x89,
]);
const SIGNATURE: [u8; 64] = [
    0x68, 0x96, 0xbd, 0x60, 0xee, 0xae, 0x29, 0x6d, 0xb4, 0x8a, 0x22, 0x9f, 0xf7, 0x1d, 0xfe, 0x07,
    0x1b, 0xde, 0x41, 0x3e, 0x6d, 0x43, 0xf9, 0x17, 0xdc, 0x8d, 0xcf, 0x8c, 0x78, 0xde, 0x33, 0x41,
    0x89, 0x06, 0xd1, 0x1a, 0xc9, 0x76, 0xab, 0xcc, 0xb2, 0x0b, 0x09, 0x12, 0x92, 0xbf, 0xf4, 0xea,
    0x89, 0x7e, 0xfc, 0xb6, 0x39, 0xea, 0x87, 0x1c, 0xfa, 0x95, 0xf6, 0xde, 0x33, 0x9e, 0x4b, 0x0a,
];

#[cfg(test)]
pub(crate) mod tests;
