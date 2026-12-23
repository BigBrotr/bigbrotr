//! The memory of history (docs/spec/flow.md#history-memory). `Account` is the one place that counts what history keeps
//! in RAM for each id: the loads of the open windows, the ids that history brought into them, and the lists of its
//! running sessions. Each holder of a list has a `Charge`, which gives its bytes back when it drops, so a session that
//! ends on any path leaves nothing in the account. `Guard` compares the account with its room, and the cgroup of the
//! process with its limit, and says when history gives its memory up.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use bigbrotr_net::probe::PAGE_START;
use bigbrotr_net::walk::CHECK_EVERY;

use super::admit::SharedMap;
use super::history::Room;

/// What an entry of the dedupe map takes in RAM (docs/spec/collect.md#dedupe-map).
pub(super) const ENTRY: u64 = 64;
/// What the stage keeps of each copy of a walk until the next spot check of the walk, and of each held `neg` sighting.
pub(super) const WALKED: u64 = 16;
pub(super) const ANNOUNCED: u64 = 48;
/// What a walk takes from its start to its end: the copies of the pages between two spot checks.
#[allow(clippy::as_conversions)] // from u32, in a const
pub(super) const WALK: u64 = CHECK_EVERY as u64 * PAGE_START as u64 * WALKED;
/// An id of the local set of a NIP-77 session, which its actor holds.
pub(super) const LOCAL_ID: u64 = 40;
/// How often `Guard::judge` runs: the 10 s tick of the governor is too slow for a memory bound, as for the cold quota.
pub(super) const EVERY: Duration = Duration::from_secs(1);

/// The bytes that history keeps for its ids, against its room. Clones share the counts.
#[derive(Clone, Debug)]
pub(super) struct Account(Arc<Counts>);

#[derive(Debug)]
struct Counts {
    room: Room,
    /// The loads of the open windows, and the entries that they added to the map.
    windows: AtomicU64,
    loaded: AtomicU64,
    /// The sum of the living charges.
    lists: AtomicU64,
    /// History gives its memory up (`Guard`).
    held: AtomicBool,
}

/// No bound: what a test that bounds no memory runs with.
impl Default for Account {
    fn default() -> Account {
        Account::new(Room {
            arrival: u64::MAX,
            windows: u64::MAX / 2,
            sessions: u64::MAX / 2,
        })
    }
}

impl Account {
    pub(super) fn new(room: Room) -> Account {
        Account(Arc::new(Counts {
            room,
            windows: AtomicU64::new(0),
            loaded: AtomicU64::new(0),
            lists: AtomicU64::new(0),
            held: AtomicBool::new(false),
        }))
    }

    /// A list of a session, empty until its holder sets it.
    pub(super) fn charge(&self) -> Charge {
        Charge {
            of: Some(self.clone()),
            bytes: 0,
        }
    }

    /// The open windows load `bytes` and added `entries` to the map.
    pub(super) fn windows(&self, bytes: u64, entries: u64) {
        self.0.windows.store(bytes, Ordering::Relaxed);
        self.0.loaded.store(entries, Ordering::Relaxed);
    }

    fn lists(&self) -> u64 {
        self.0.lists.load(Ordering::Relaxed)
    }

    /// What the `entries` of the map take above their 48 h part and the loads: more arrivals than the share expects, and
    /// what history brought into an open window since its load.
    fn brought(&self, entries: u64) -> u64 {
        entries
            .saturating_sub(self.0.loaded.load(Ordering::Relaxed))
            .saturating_mul(ENTRY)
            .saturating_sub(self.0.room.arrival)
    }

    /// What is left of both rooms.
    fn left(&self, entries: u64) -> u64 {
        let used = self
            .0
            .windows
            .load(Ordering::Relaxed)
            .saturating_add(self.brought(entries))
            .saturating_add(self.lists());
        self.0.room.total().saturating_sub(used)
    }

    /// What is left for another window: of the room of the windows, and never more than of both.
    pub(super) fn for_windows(&self, entries: u64) -> u64 {
        self.0
            .room
            .windows
            .saturating_sub(self.0.windows.load(Ordering::Relaxed))
            .saturating_sub(self.brought(entries))
            .min(self.left(entries))
    }

    /// What is left for the lists of the sessions.
    pub(super) fn for_lists(&self) -> u64 {
        self.0.room.sessions.saturating_sub(self.lists())
    }

    /// A session that starts with `bytes` of lists may start: a quarter of the room of the sessions stays for what the
    /// running ones add. Alone it always starts, so a set above the room never stops history for good.
    pub(super) fn starts(&self, bytes: u64) -> bool {
        self.lists() == 0 || self.for_lists() >= bytes.saturating_add(self.0.room.sessions / 4)
    }

    /// History gives its memory up: no credit, and an idle window closes at the next step of the plan.
    pub(super) fn held(&self) -> bool {
        self.0.held.load(Ordering::Relaxed)
    }
}

/// The bytes of one holder of lists in the account; the default counts nowhere.
#[derive(Debug, Default)]
pub(super) struct Charge {
    of: Option<Account>,
    bytes: u64,
}

impl Charge {
    /// The lists of the holder take `bytes` now.
    pub(super) fn set(&mut self, bytes: u64) {
        let Some(account) = &self.of else {
            return;
        };
        let lists = &account.0.lists;
        if bytes >= self.bytes {
            lists.fetch_add(bytes - self.bytes, Ordering::Relaxed);
        } else {
            lists.fetch_sub(self.bytes - bytes, Ordering::Relaxed);
        }
        self.bytes = bytes;
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.set(0);
    }
}

/// Watches the account and the cgroup for the hold of history (docs/spec/flow.md#history-memory).
pub(super) struct Guard {
    account: Account,
    map: SharedMap,
    /// The folder of the cgroup of the process; a test gives one of its own.
    pub(super) cgroup: PathBuf,
    /// The entries of the map at the last look that found it free: a window load holds it for long.
    entries: u64,
}

impl Guard {
    pub(super) fn new(account: Account, map: SharedMap, cgroup: PathBuf) -> Guard {
        Guard {
            account,
            map,
            cgroup,
            entries: 0,
        }
    }

    /// History gives its memory up now.
    pub(super) fn held(&self) -> bool {
        self.account.held()
    }

    /// The reason of a change of the hold, `None` with no change. It starts when nothing is left of the room, or when
    /// the memory of the cgroup reaches 7/8 of its limit; it ends when a quarter of the room is left and the memory is
    /// below 3/4 of the limit.
    pub(super) fn judge(&mut self) -> Option<String> {
        if let Ok(map) = self.map.try_read() {
            self.entries = u64::try_from(map.len()).unwrap_or(u64::MAX);
        }
        let room = self.account.0.room.total();
        let left = self.account.left(self.entries);
        // A cgroup with no limit of its own holds other processes too: its reading says nothing of collect.
        let (used, limit) = self.reading().unwrap_or((0, u64::MAX));
        let held = self.account.held();
        let full = left == 0;
        let near = used >= limit / 8 * 7;
        let free = left >= room / 4 && used < limit / 4 * 3;
        let reason = match held {
            false if near => {
                format!("memory {used} >= 7/8 of {limit}: history sessions end, idle windows close")
            }
            false if full => format!(
                "memory of history at its room of {room}: history sessions end, idle windows close"
            ),
            true if free => {
                format!("memory {used} < 3/4 of {limit}, {left} of {room} left to history")
            }
            _ => return None,
        };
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
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const ROOM: Room = Room {
        arrival: 10 * ENTRY,
        windows: 1_000,
        sessions: 400,
    };

    // Property: the account is what docs/spec/flow.md#history-memory says it is. A window finds what its room has left
    // after the loads and the ids that history brought, and never what the sessions already took; the entries of the
    // 48 h part and those of a load cost it nothing. A session starts while a quarter of the room of the sessions stays
    // free after it, and always when it is alone, also with a set above the room. A charge that drops leaves nothing.
    // Source of truth: the sums written out here.
    #[test]
    fn account_case_table() {
        let account = Account::new(ROOM);
        assert_eq!(
            (
                account.for_windows(10),
                account.for_lists(),
                account.left(10)
            ),
            (1_000, 400, 1_400)
        );
        // A load of 600 B that added 5 entries; 10 of arrival; 2 that history brought.
        account.windows(600, 5);
        assert_eq!(account.for_windows(15), 400);
        assert_eq!(account.for_windows(17), 400 - 2 * ENTRY);
        assert_eq!(account.left(17), 800 - 2 * ENTRY);
        assert!(account.starts(5_000), "alone");
        let mut a = account.charge();
        a.set(200);
        assert!(account.starts(100) && !account.starts(101));
        let mut b = account.charge();
        b.set(700);
        assert_eq!(account.for_lists(), 0, "past its room");
        assert!(!account.starts(0));
        // The sessions hold 900 of the 1,400: the window room has 400 left, both together 0.
        assert_eq!((account.for_windows(15), account.left(15)), (0, 0));
        b.set(50);
        assert_eq!(account.for_lists(), 150);
        drop(b);
        drop(a);
        assert_eq!((account.for_lists(), account.for_windows(15)), (400, 400));
        // One that counts nowhere changes nothing.
        Charge::default().set(1 << 40);
        assert_eq!(account.for_lists(), 400);
    }

    /// A folder with the files of a cgroup, gone with its value.
    struct Cgroup(PathBuf);

    impl Cgroup {
        fn new(name: &str) -> Cgroup {
            let dir = std::env::temp_dir().join(format!("bb-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Cgroup(dir)
        }

        fn write(&self, current: u64, cache: u64, max: &str) {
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
    // files holds nothing back, whatever it reads. Source of truth: docs/spec/flow.md#history-memory; the numbers here.
    #[test]
    fn guard_case_table_of_the_cgroup() {
        let cgroup = Cgroup::new("guard");
        let mut guard = Guard::new(Account::default(), SharedMap::default(), cgroup.0.clone());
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

    // Property: with no reading, the account alone holds: from the instant at which nothing of both rooms is left, to a
    // quarter of them. Source of truth: docs/spec/flow.md#history-memory; the numbers here.
    #[test]
    fn guard_case_table_of_the_account() {
        let account = Account::new(ROOM);
        let none = std::env::temp_dir().join("bb-no-such-cgroup");
        let mut guard = Guard::new(account.clone(), SharedMap::default(), none);
        let mut lists = account.charge();
        for (bytes, changes, held) in [
            (1_399, false, false),
            (1_400, true, true),
            (1_051, false, true),
            (1_050, true, false),
            (1_400, true, true),
        ] {
            lists.set(bytes);
            assert_eq!(guard.judge().is_some(), changes, "{bytes}");
            assert_eq!(guard.held(), held, "{bytes}");
        }
    }
}
