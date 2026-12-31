//! The memory of the readings of the past. `Account` is the one place that counts it: each reading has a `Charge` from its
//! start to its end, which gives its bytes back when it drops. `Guard` compares the cgroup of the process with its limit,
//! and says when no reading may start.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// What a reading holds beside the copies that are known of its relay: a stretch of `net::actor::STRETCH` events that came,
/// and as many of the record, about 100 B each.
pub(super) const READING: u64 = 2_000_000;
/// A known copy that the actor compares with the lists of its relay (`net::neg::Local`).
pub(super) const KNOWN: u64 = 40;
/// How often `Guard::judge` runs: the 10 s tick of the governor is too slow for a memory bound, as for the cold quota.
pub(super) const EVERY: Duration = Duration::from_secs(1);

/// The bytes of the readings that run, against their room. Clones share the counts.
#[derive(Clone, Debug)]
pub(super) struct Account(Arc<Counts>);

#[derive(Debug)]
struct Counts {
    /// `config::Collect::lists`.
    room: AtomicU64,
    /// The sum of the living charges.
    used: AtomicU64,
    /// No reading starts (`Guard`).
    held: AtomicBool,
}

/// No bound: what a test that bounds no memory runs with.
impl Default for Account {
    fn default() -> Account {
        Account::new(u64::MAX / 2)
    }
}

impl Account {
    pub(super) fn new(room: u64) -> Account {
        Account(Arc::new(Counts {
            room: AtomicU64::new(room),
            used: AtomicU64::new(0),
            held: AtomicBool::new(false),
        }))
    }

    /// From now on the readings have `room` bytes. Those that run keep theirs to their ends.
    pub(super) fn resize(&self, room: u64) {
        self.0.room.store(room, Ordering::Relaxed);
    }

    pub(super) fn used(&self) -> u64 {
        self.0.used.load(Ordering::Relaxed)
    }

    /// What the readings hold above the room of now.
    pub(super) fn above(&self) -> u64 {
        self.used()
            .saturating_sub(self.0.room.load(Ordering::Relaxed))
    }

    /// The memory of collect is short: no reading of the past starts.
    pub(super) fn held(&self) -> bool {
        self.0.held.load(Ordering::Relaxed)
    }

    /// Room for one more reading, by lists with room for the known copies too: a quarter of what is free then. `None`: there
    /// is no room for it now. The only one that runs always has room, so that a small memory reads too.
    pub(super) fn charge(&self, by_lists: bool) -> Option<Charge> {
        let used = self.used();
        let free = self.0.room.load(Ordering::Relaxed).saturating_sub(used);
        if self.held() || free < READING && used > 0 {
            return None;
        }
        let known = if by_lists {
            (free.saturating_sub(READING) / 4).max(READING) / KNOWN * KNOWN
        } else {
            0
        };
        let bytes = READING + known;
        self.0.used.fetch_add(bytes, Ordering::Relaxed);
        Some(Charge {
            account: self.clone(),
            bytes,
        })
    }
}

/// The bytes of one reading in the account.
#[derive(Debug)]
pub(super) struct Charge {
    account: Account,
    bytes: u64,
}

impl Charge {
    /// The most known copies that the reading may hold.
    pub(super) fn known(&self) -> usize {
        let known = self.bytes.saturating_sub(READING) / KNOWN;
        usize::try_from(known).unwrap_or(usize::MAX)
    }

    /// The reading holds `known` copies: the rest of its room goes back.
    pub(super) fn holds(&mut self, known: usize) {
        let known = u64::try_from(known).unwrap_or(u64::MAX);
        let bytes = READING.saturating_add(known.saturating_mul(KNOWN));
        let back = self.bytes.saturating_sub(bytes);
        self.bytes -= back;
        self.account.0.used.fetch_sub(back, Ordering::Relaxed);
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.account.0.used.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// Watches the cgroup for the hold of history. It guards what no count holds.
pub(super) struct Guard {
    account: Account,
    /// The folder of the cgroup of the process; a test gives one of its own.
    pub(super) cgroup: PathBuf,
}

impl Guard {
    pub(super) fn new(account: Account, cgroup: PathBuf) -> Guard {
        Guard { account, cgroup }
    }

    /// No reading of the past starts now.
    pub(super) fn held(&self) -> bool {
        self.account.held()
    }

    /// The reason of a change of the hold, `None` with no change. It starts when the memory of the cgroup reaches 7/8 of
    /// its limit and ends below 3/4: the readings that run go on to their ends, which give their memory back.
    pub(super) fn judge(&self) -> Option<String> {
        // A cgroup with no limit of its own holds other processes too: its reading says nothing of collect.
        let (used, limit) = self.reading().unwrap_or((0, u64::MAX));
        let held = self.held();
        let reason = if held {
            (used < limit / 4 * 3).then(|| format!("memory {used} < 3/4 of {limit}"))
        } else {
            let full = used >= limit / 8 * 7;
            full.then(|| format!("memory {used} >= 7/8 of {limit}: no reading of the past starts"))
        }?;
        self.account.0.held.store(!held, Ordering::Relaxed);
        Some(reason)
    }

    /// The memory of the cgroup that the kernel cannot take back, and its limit. The page cache is in `memory.current`
    /// too, but the kernel drops it before it ends a process.
    fn reading(&self) -> Option<(u64, u64)> {
        let read = |name: &str| std::fs::read_to_string(self.cgroup.join(name)).ok();
        let number = |name: &str| read(name)?.trim().parse::<u64>().ok();
        let limit = number("memory.max")?;
        let stat = read("memory.stat")?;
        let file: u64 = stat
            .lines()
            .filter_map(|l| l.split_once(' '))
            .filter(|(k, _)| matches!(*k, "active_file" | "inactive_file"))
            .filter_map(|(_, v)| v.trim().parse::<u64>().ok())
            .sum();
        Some((number("memory.current")?.saturating_sub(file), limit))
    }
}

#[cfg(test)]
pub(super) mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    // Property: whatever starts and ends in any order, the readings hold no more than their room, but one alone, which
    // always starts; one by lists leaves room for others; and what ended leaves nothing. Source of truth: a sum by hand of
    // what each one said that it holds.
    #[test]
    fn the_readings_fit_their_room() {
        for room in [0, READING, 5 * READING, 100_000_000, 4_000_000_000] {
            let account = Account::new(room);
            let mut running: Vec<Charge> = Vec::new();
            let mut most = 0;
            for n in 0..3_000_usize {
                match account.charge(n % 3 == 0) {
                    Some(mut charge) => {
                        assert_eq!(charge.known() > 0, n % 3 == 0);
                        if n % 2 == 0 {
                            charge.holds(charge.known() / 2);
                        }
                        running.push(charge);
                    }
                    None => assert!(!running.is_empty()),
                }
                let held: u64 = running
                    .iter()
                    .map(|c| READING + KNOWN * u64::try_from(c.known()).unwrap())
                    .sum();
                assert_eq!(account.used(), held);
                assert!(
                    running.len() == 1 || held <= room + READING,
                    "{room}: {held}"
                );
                most = most.max(running.len());
                if n % 5 == 4 {
                    running.swap_remove(n % running.len());
                }
            }
            assert!(room < 100_000_000 || most > 10, "{room}: {most}");
            running.clear();
            assert_eq!((account.used(), account.above()), (0, 0));
        }
    }

    /// A folder with the files of a cgroup, gone with its value.
    pub(in crate::collect) struct Cgroup(pub(in crate::collect) PathBuf);

    impl Cgroup {
        pub(in crate::collect) fn new(name: &str) -> Cgroup {
            let dir = std::env::temp_dir().join(format!("bb-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Cgroup(dir)
        }

        pub(in crate::collect) fn write(&self, current: u64, cache: u64, max: &str) {
            let stat = format!("anon 1\nfile {cache}\ninactive_file {cache}\nactive_file 0\n");
            for (name, text) in [
                ("memory.current", current.to_string()),
                ("memory.stat", stat),
                ("memory.max", max.to_owned()),
            ] {
                std::fs::write(self.0.join(name), text).unwrap();
            }
        }
    }

    impl Drop for Cgroup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    // Property: the hold starts at 7/8 of the limit of the cgroup and ends below 3/4, with a reason that names the
    // memory at each change and nothing between. The page cache does not count. A cgroup with no limit (`max`) or no
    // files holds nothing back, whatever it reads.
    #[test]
    fn guard_case_table_of_the_cgroup() {
        let cgroup = Cgroup::new("guard");
        let guard = Guard::new(Account::default(), cgroup.0.clone());
        assert_eq!(guard.judge(), None, "no files");
        for (current, cache, max, changes, held) in [
            (874, 0, "1000", false, false),
            (1_000, 200, "1000", false, false),
            (2_000, 0, "max", false, false),
            (875, 0, "1000", true, true),
            (900, 0, "1000", false, true),
            (750, 0, "1000", false, true),
            (999, 250, "1000", true, false),
            (875, 0, "1000", true, true),
            (875, 0, "max", true, false),
        ] {
            cgroup.write(current, cache, max);
            let reason = guard.judge();
            let case = format!("{current} less {cache} of {max}: {reason:?}");
            assert_eq!(reason.is_some(), changes, "{case}");
            assert_eq!(guard.held(), held, "{case}");
            assert!(reason.is_none_or(|r| r.contains("memory")), "{case}");
        }
    }
}
