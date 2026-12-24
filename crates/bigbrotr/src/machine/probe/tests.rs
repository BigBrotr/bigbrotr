//! The probe on folders of its own, and its numbers with times that a test gives (docs/spec/deploy.md#host-probe).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::{Command, Stdio};

use rustix::process::{Pid, Signal, kill_process};

use super::*;
use crate::config::GB;

impl Measured {
    /// A host whose disk ended the writes `took`, with `others` operations a second of other programs.
    pub(crate) fn of(folder: &str, took: &[Duration], others: Option<u64>) -> Measured {
        let mut writes = Writes::default();
        for took in took {
            writes.add(*took);
        }
        Measured {
            folder: folder.to_owned(),
            disk: Ok(Disk {
                writes,
                others_per_s: others,
            }),
            signatures_per_s: 14_200,
            memory: Some(Memory {
                total: 64 * GB,
                available: 58_200_000_000,
            }),
        }
    }

    /// An SSD: 1,000 synced writes a second.
    pub(crate) fn fast(folder: &str) -> Measured {
        Measured::of(folder, &[MS; 2_000], Some(4))
    }

    /// An HDD of 7,200 turns a minute, whose write takes two of them.
    pub(crate) fn hdd(folder: &str) -> Measured {
        Measured::of(folder, &[Duration::from_micros(16_667); 600], Some(4))
    }

    /// An SSD that other programs load: 40 writes, then one that waits.
    pub(crate) fn busy(folder: &str) -> Measured {
        let took = [&[5 * MS; 40][..], &[9_800 * MS]].concat();
        Measured::of(folder, &took, Some(1_900))
    }
}

impl Need {
    /// Of the default relays: 3.0 M events a day and history at 5 MB/s, on 16 cores.
    pub(crate) fn of_the_network() -> Need {
        Need {
            signatures_per_s: 2_035,
            collect: 375,
            memory: 11 * GB,
            computed: 10_900_000_000,
            with_index: 10_900_000_000,
        }
    }
}

const MS: Duration = Duration::from_millis(1);

/// An empty folder of the test `name`.
fn empty(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bigbrotr-probe-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// A probe that ends with its first write, however long this host takes for it.
fn probed(folder: &Path) -> Result<Disk, Unmeasured> {
    let end = End {
        writes: 1,
        time: Duration::from_secs(3_600),
    };
    probe(folder, &Left::default(), end)
}

// Property: a disk is slow under 200 synced writes a second, their count over the sum of their times, and it is as slow
// as an HDD only when it showed no sign of a faster one: 200 writes a second in its best half second, or 200
// operations a second for other programs. Each limit is met on both sides. Source of truth: the rule of
// docs/spec/deploy.md#host-probe by hand; an HDD of 7,200 turns a minute gives at most 120 writes a second; the pattern
// of the HDD profile of tests/load/machine.yaml (docs/spec/flow.md#load-test): 6 writes at the speed of the host, then
// one of 95 ms, about 72 a second.
#[test]
fn names_a_slow_disk() {
    use DiskState::{Busy, Ok, TooSlow};
    let every = |per_s: u32| Duration::from_secs(1) / per_s;
    let steady = |per_s: u32| (0..2 * per_s).map(|_| every(per_s)).collect::<Vec<_>>();
    let throttle = [&[Duration::from_micros(400); 6][..], &[95 * MS]].concat();
    let one_stall = [&[MS; 999][..], &[20 * MS]].concat();
    // A calm half second, then a write that waits 5 s: about 18 writes a second in all.
    let calm = |took: Duration| [&vec![took; 100][..], &[5_000 * MS]].concat();
    for (took, others, want, per_s) in [
        (steady(201), None, Ok, 201),
        (vec![5 * MS; 400], None, Ok, 200),
        (steady(199), None, TooSlow, 199),
        (steady(120), Some(0), TooSlow, 120),
        (throttle.repeat(20), Some(0), TooSlow, 71),
        (one_stall, Some(5_000), Ok, 981),
        (steady(199), Some(199), TooSlow, 199),
        (steady(199), Some(200), Busy, 199),
        (calm(5 * MS), None, Busy, 18),
        (calm(5 * MS + MS / 10), None, TooSlow, 18),
        (vec![MS; 1], None, Ok, 1_000),
    ] {
        let speed = Measured::of("./data", &took, others).disk.unwrap().speed();
        assert_eq!((speed.state, speed.needed_per_s), (want, 200), "{speed:?}");
        // A rate is cut to a whole number, so 199 writes of 1/199 s can read 198.
        assert!(speed.synced_writes_per_s.abs_diff(per_s) <= 1, "{speed:?}");
        assert!(speed.best_per_s >= speed.synced_writes_per_s, "{speed:?}");
    }
}

// Property: the probe ends after 2,000 writes; after 2 s on a disk that gives what is needed, and on one that it knows
// as busy, by 200 operations a second of other programs or by its own calm half second, so it never loads such a disk
// longer; after 10 s on every other. A write that does not end is time without a write, and with none at all nothing is
// said of the speed. Source of truth: the limits of docs/spec/deploy.md#host-probe; the times are those that the test
// sends.
#[test]
fn ends_in_its_time() {
    let watched = |took: &[Duration], others: Option<u64>| {
        let (results, writes) = mpsc::channel();
        for took in took {
            results.send(io::Result::Ok(*took)).unwrap();
        }
        // With no sender left the next read ends at once, as the time of the probe does for a write that hangs.
        drop(results);
        watch(&writes, |_| others, END)
    };
    let calm = [&[5 * MS; 100][..], &[500 * MS; 100]].concat();
    for (took, others, count, state) in [
        (vec![MS / 10; 3_000], None, 2_000, DiskState::Ok),
        (vec![5 * MS; 3_000], None, 400, DiskState::Ok),
        (vec![10 * MS; 3_000], None, 1_000, DiskState::TooSlow),
        (vec![10 * MS; 3_000], Some(199), 1_000, DiskState::TooSlow),
        (vec![10 * MS; 3_000], Some(200), 200, DiskState::Busy),
        (vec![3_000 * MS; 10], None, 4, DiskState::TooSlow),
        (vec![3_000 * MS; 10], Some(200), 1, DiskState::Busy),
        (calm, None, 103, DiskState::Busy),
    ] {
        let disk = watched(&took, others).unwrap();
        let got = (disk.writes.ends.len(), disk.speed().state);
        assert_eq!(got, (count, state), "{:?}, {others:?}", took[0]);
    }
    assert!(matches!(watched(&[], None), Err(Unmeasured::NoAnswer)));
    // 5 writes of 1 s, then one that has not ended at 10 s: half a write a second, and 5 s for the longest.
    let mut writes = Writes::default();
    for _ in 0..5 {
        writes.add(1_000 * MS);
    }
    writes.held(5_000 * MS);
    assert_eq!((writes.per_s(), writes.time), (0, END.time));
    assert_eq!(writes.longest, 5_000 * MS);
}

// Property: a probe gives a speed and leaves the folder as it was, also when an earlier probe was killed and left its
// file; before the data folder is there it measures the one above it; a link is measured where it leads. Source of
// truth: the names in the folders before and after.
#[test]
fn leaves_the_folder_as_it_was() {
    let dir = empty("whole");
    fs::write(dir.join("mine"), "kept").unwrap();
    let missing = dir.join("data/deeper");
    for folder in [&dir, &missing] {
        let disk = probed(folder).unwrap();
        assert!(!disk.writes.ends.is_empty());
        assert_eq!(names(&dir), ["mine"]);
    }
    fs::write(dir.join(FILE), "of a probe that was killed").unwrap();
    probed(&dir).unwrap();
    assert_eq!(names(&dir), ["mine"]);

    let target = empty("target");
    symlink(&target, dir.join("link")).unwrap();
    fs::write(target.join(FILE), "of a probe that was killed").unwrap();
    probed(&dir.join("link")).unwrap();
    assert!(names(&target).is_empty());
}

// Property (hostile, restricted): a folder that cannot be measured is named with its reason and a way forward, and
// nothing that is not of the probe is written: a link to nowhere, a link in the place of the probe's file, a folder
// that this user cannot write, a file in the place of the folder, a full disk, a folder of the host that the container
// of the commands has not. Source of truth: the errors of Linux, the bytes of the file that the link names, and the
// options of `docker compose run`.
#[test]
fn folders_that_cannot_be_measured() {
    let dir = empty("hostile");
    symlink(dir.join("away"), dir.join("dead")).unwrap();
    assert!(matches!(
        probed(&dir.join("dead")),
        Err(Unmeasured::DeadLink)
    ));
    assert_eq!(names(&dir), ["dead"]);

    let of_another = dir.join("theirs");
    fs::write(&of_another, "theirs").unwrap();
    symlink(&of_another, dir.join(FILE)).unwrap();
    probed(&dir).unwrap();
    assert_eq!(fs::read_to_string(&of_another).unwrap(), "theirs");
    assert_eq!(names(&dir), ["dead", "theirs"]);

    let refused = |folder: &Path| match probed(folder) {
        Err(Unmeasured::Refused(e)) => e.kind(),
        other => panic!("{other:?}"),
    };
    assert_eq!(refused(&of_another), io::ErrorKind::NotADirectory);
    let closed = dir.join("closed");
    fs::create_dir(&closed).unwrap();
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o500)).unwrap();
    // Root writes everywhere.
    if !rustix::process::geteuid().is_root() {
        assert_eq!(refused(&closed), io::ErrorKind::PermissionDenied);
    }
    // The kernel's own full disk: each write gives ENOSPC.
    let full = OpenOptions::new().write(true).open("/dev/full").unwrap();
    let Err(why) = measured(full, None, END) else {
        panic!("a full disk was measured");
    };
    let measured = Measured {
        disk: Err(why),
        ..Measured::fast("./data")
    };
    let (probe, short) = measured.judge(None);
    assert_eq!(probe.disk, None);
    let why = "the disk of ./data was not measured: the probe cannot write in it: No space left on device (os error 28)";
    assert_eq!(probe.not_measured[0], why);
    let [short] = &short[..] else {
        panic!("{} findings", short.len());
    };
    assert_eq!(short.key, "probe.disk");
    assert_eq!(
        short.fix,
        ["free space on the disk of ./data, then: bigbrotr doctor --probe"]
    );
    let away = |folder: &str| {
        let measured = Measured {
            disk: Err(Unmeasured::NotHere),
            ..Measured::fast(folder)
        };
        let (_, mut short) = measured.judge(None);
        let sentence = short[0].sentence();
        (short.remove(0).fix.remove(0), sentence)
    };
    let mounted = "docker compose run --rm -v '/ssd/my data:/ssd/my data' cli doctor --probe";
    let (fix, sentence) = away("/ssd/my data");
    assert_eq!(fix, mounted);
    let after = format!("After the start: {mounted}.");
    assert!(sentence.ends_with(&after), "{sentence}");
    let (fix, _) = away("../data");
    assert!(fix.starts_with("name the folder itself"), "{fix}");
}

// Property (race): two probes of one folder never run at once, because each would see half of the disk: the second says
// so and writes nothing; it runs when the first has ended. Source of truth: a lock that the test holds.
#[test]
fn two_probes_at_once() {
    let dir = empty("race");
    let first = File::open(&dir).unwrap();
    first.try_lock().unwrap();
    assert!(matches!(probed(&dir), Err(Unmeasured::Taken)));
    assert!(names(&dir).is_empty());
    drop(first);
    probed(&dir).unwrap();
}

// Property (race): Ctrl-C and SIGTERM in the middle of a probe end the process with 130 and 143 and leave nothing;
// after a SIGKILL the next probe removes the file and runs. Source of truth: the names in the folder and the exit code
// of the process, which is this test, run again as the one that is stopped.
#[test]
fn a_stop_leaves_nothing() {
    const CHILD: &str = "BB_TEST_PROBE_FOLDER";
    if let Some(folder) = std::env::var_os(CHILD) {
        let left = Left::default();
        ends_clean(&left).unwrap();
        let lock = File::open(&folder).unwrap();
        lock.try_lock().unwrap();
        let _file = left.make(Path::new(&folder).join(FILE)).unwrap();
        loop {
            std::thread::park();
        }
    }
    let dir = empty("stop");
    for (signal, code) in [
        (Signal::INT, Some(130)),
        (Signal::TERM, Some(143)),
        (Signal::KILL, None),
    ] {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "machine::probe::tests::a_stop_leaves_nothing"])
            .env(CHILD, &dir)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        while names(&dir).is_empty() {
            assert!(child.try_wait().unwrap().is_none(), "the probe ended");
            std::thread::yield_now();
        }
        kill_process(Pid::from_child(&child), signal).unwrap();
        assert_eq!(child.wait().unwrap().code(), code);
        assert_eq!(names(&dir).is_empty(), code.is_some());
    }
    probed(&dir).unwrap();
    assert!(names(&dir).is_empty());
}

// Property: each part of the host that does not carry the configured relays has one warning with its numbers, and one
// that carries them has none; with no valid file the numbers stand alone. A disk that other programs load is said to be
// slow now, never an HDD. Source of truth: the arithmetic of docs/spec/deploy.md#host-probe by hand: a quarter of the
// 15 cores that `cores = "auto"` takes of 16 is 3.75; 3.75 × 500 checks are 1,875, and 3.0 M events a day (35 a second)
// with 5 MB/s of 2,500 B (2,000 a second) are 2,035.
#[test]
fn warns_for_each_part() {
    let keys = |m: &Measured, need: &Need| -> Vec<String> {
        let mut short = m.judge(Some(need)).1;
        short.extend(m.memory_short(need));
        short.into_iter().map(|s| s.finding().key).collect()
    };
    let need = Need::of_the_network();
    let fast = Measured::fast("./data");
    assert!(keys(&fast, &need).is_empty());
    let (probe, short) = fast.judge(None);
    assert!(short.is_empty());
    assert_eq!(probe.processor.needed_per_s, None);
    assert_eq!(probe.memory.unwrap().needed_bytes, None);

    assert_eq!(keys(&Measured::hdd("./data"), &need), ["probe.disk"]);
    let slow_core = |per_s| Measured {
        signatures_per_s: per_s,
        ..Measured::fast("./data")
    };
    // 543 × 3.75 = 2,036, 542 × 3.75 = 2,032.
    assert!(keys(&slow_core(543), &need).is_empty());
    assert_eq!(keys(&slow_core(542), &need), ["probe.processor"]);
    let says = slow_core(500).judge(Some(&need)).1.remove(0).says;
    assert_eq!(
        says,
        "the processor is slow for these relays: collect can check 1,875 signatures a second with its 3.75 cores, and \
         live and history bring up to 2,035. Live comes first, and history takes longer."
    );
    let of_memory = |memory, total| {
        let small = Measured {
            memory: Some(Memory {
                total,
                available: total,
            }),
            ..Measured::fast("./data")
        };
        let need = Need {
            memory,
            ..Need::of_the_network()
        };
        keys(&small, &need)
    };
    // A short list whose text index asks for more than its relays do (docs/spec/config.md#search-cost).
    let of_index = Need {
        memory: 8 * GB,
        computed: 7 * GB,
        with_index: 10 * GB,
        ..Need::of_the_network()
    };
    let (probe, _) = fast.judge(Some(&of_index));
    assert_eq!(probe.memory.unwrap().needed_bytes, Some(10 * GB));
    let says = fast.memory_short(&of_index).unwrap().says;
    assert_eq!(
        says,
        "the configured relays need 10.0 GB with the text index and memory = \"8GB\": the text index can stop by \
         itself; collection goes on."
    );
    assert!(of_memory(11 * GB, 11 * GB).is_empty());
    assert_eq!(of_memory(11 * GB, 11 * GB - 1), ["probe.memory"]);
    assert_eq!(of_memory(6 * GB, 64 * GB), ["probe.memory"]);

    let hdd = Measured::hdd("./data").judge(None).1.remove(0);
    assert_eq!(
        hdd.sentence(),
        "the disk of ./data is too slow: 59 synced writes a second, and BigBrotr needs 200. It is an HDD or as slow as \
         one: an HDD is not supported, and a disk this slow is the usual cause of slowness. On an SSD elsewhere: --data \
         <dir>."
    );
    let busy = Measured::busy("./data").judge(None).1.remove(0);
    assert_eq!(
        busy.says,
        "the disk of ./data is slow now: 4 synced writes a second, and BigBrotr needs 200. Other programs use it now, \
         with 1,900 operations a second. A disk that stays this slow is as slow as an HDD, which is not supported."
    );
}

// Property: the vector that the probe checks is a true signature, so the probe times the whole check. Source of truth:
// the test vector 1 of BIP-340.
#[test]
fn checks_a_true_signature() {
    assert!(verify::signature(&SIGNED, &SIGNER, &SIGNATURE).is_ok());
    assert!(signatures() > 0);
}
