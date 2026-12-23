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
use super::scheduler::unserved::WANTED_BYTES;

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
/// What a NIP-77 session takes from its start to its end beside its local set: the wanted ids of one body request. So
/// each session can want some ids, however little is left.
#[allow(clippy::as_conversions)] // from u32, in a const
pub(super) const FIRST: u64 = PAGE_START as u64 * WANTED_BYTES;
/// How often `Guard::judge` runs: the 10 s tick of the governor is too slow for a memory bound, as for the cold quota.
pub(super) const EVERY: Duration = Duration::from_secs(1);

/// The sessions that a list belongs to: each method has a part of the room of the sessions (`Account::part`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lists {
    Walks,
    Neg,
}

/// The bytes that history keeps for its ids, against its room. Clones share the counts.
#[derive(Clone, Debug)]
pub(super) struct Account(Arc<Counts>);

#[derive(Debug)]
struct Counts {
    room: Room,
    /// The loads of the open windows, and the entries that they added to the map.
    windows: AtomicU64,
    loaded: AtomicU64,
    /// The sums of the living charges.
    walks: AtomicU64,
    neg: AtomicU64,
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
            walks: AtomicU64::new(0),
            neg: AtomicU64::new(0),
            held: AtomicBool::new(false),
        }))
    }

    /// A list of a session of `of`, empty until its holder sets it.
    pub(super) fn charge(&self, of: Lists) -> Charge {
        Charge {
            of: Some((self.clone(), of)),
            bytes: 0,
        }
    }

    /// The open windows load `bytes` and added `entries` to the map.
    pub(super) fn windows(&self, bytes: u64, entries: u64) {
        self.0.windows.store(bytes, Ordering::Relaxed);
        self.0.loaded.store(entries, Ordering::Relaxed);
    }

    fn count(&self, of: Lists) -> &AtomicU64 {
        match of {
            Lists::Walks => &self.0.walks,
            Lists::Neg => &self.0.neg,
        }
    }

    /// What the sessions of `of` hold.
    pub(super) fn lists(&self, of: Lists) -> u64 {
        self.count(of).load(Ordering::Relaxed)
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
            .saturating_add(self.lists(Lists::Walks))
            .saturating_add(self.lists(Lists::Neg));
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

    /// The part of the room of the sessions that those of `of` may hold now: what the others leave, but the walks from
    /// a quarter to a half of the room, and the NIP-77 sessions from a half to three quarters.
    fn part(&self, of: Lists) -> u64 {
        let room = self.0.room.sessions;
        let (least, others) = match of {
            Lists::Walks => (room / 4, Lists::Neg),
            Lists::Neg => (room / 2, Lists::Walks),
        };
        room.saturating_sub(self.lists(others))
            .clamp(least, least.saturating_add(room / 4))
    }

    /// A walk may start: its part has room for it. Alone it always does, so a room below one walk stops none.
    pub(super) fn walk_starts(&self) -> bool {
        let walks = self.lists(Lists::Walks);
        walks == 0 || walks.saturating_add(WALK) <= self.part(Lists::Walks)
    }

    /// A NIP-77 session that takes `bytes` at its start may start: a quarter of the part stays for what the running ones
    /// add. With `alone`, no other one has its actor at work, it always does: a session that only waits for its bodies
    /// can do so for days, and stops no other relay.
    pub(super) fn neg_starts(&self, bytes: u64, alone: bool) -> bool {
        let part = self.part(Lists::Neg);
        let held = self.lists(Lists::Neg).saturating_add(bytes);
        alone || held.saturating_add(part / 4) <= part
    }

    /// The ids that a NIP-77 session whose wanted ids take `own` bytes may still want: all of them take at most a fifth
    /// of what the other sessions leave of the part, so a relay that gives no body leaves room to each one after it.
    /// `FIRST` is its own in any case.
    pub(super) fn for_wanted(&self, own: u64) -> u64 {
        let free = self.part(Lists::Neg).saturating_sub(self.lists(Lists::Neg));
        let most = (free.saturating_add(own) / 5).max(FIRST);
        most.saturating_sub(own) / WANTED_BYTES
    }

    /// History gives its memory up: no credit, and an idle window closes at the next step of the plan.
    pub(super) fn held(&self) -> bool {
        self.0.held.load(Ordering::Relaxed)
    }
}

/// The bytes of one holder of lists in the account; the default counts nowhere.
#[derive(Debug, Default)]
pub(super) struct Charge {
    of: Option<(Account, Lists)>,
    bytes: u64,
}

impl Charge {
    /// The lists of the holder take `bytes` now.
    pub(super) fn set(&mut self, bytes: u64) {
        let Some((account, of)) = &self.of else {
            return;
        };
        let lists = account.count(*of);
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
    /// the memory of the cgroup reaches 7/8 of its limit; it ends when the windows have a quarter of their room again
    /// and the memory is below 3/4 of the limit. Not the room of both: the lists of the ended sessions leave at once,
    /// and with the windows still full of the ids that history brought, the next sessions would soon end as these did.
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
        let windows = self.account.for_windows(self.entries);
        let free = windows >= self.account.0.room.windows / 4 && used < limit / 4 * 3;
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

    use super::super::admit::write_map;
    use super::*;

    /// Four walks for the sessions.
    const ROOM: Room = Room {
        arrival: 10 * ENTRY,
        windows: 1_000,
        sessions: 4 * WALK,
    };

    // Property: the windows and the lists are what docs/spec/flow.md#history-memory says. A window finds what its room
    // has left after the loads and the ids that history brought, and never what the sessions took past theirs; the
    // entries of the 48 h part and those of a load cost it nothing. A charge that drops leaves nothing. Source of truth:
    // the sums written out here.
    #[test]
    fn account_case_table() {
        let account = Account::new(ROOM);
        assert_eq!(account.for_windows(10), 1_000);
        assert_eq!(account.left(10), 1_000 + 4 * WALK);
        // A load of 600 B that added 5 entries; 10 of arrival; 2 that history brought.
        account.windows(600, 5);
        assert_eq!(account.for_windows(15), 400);
        assert_eq!(account.for_windows(17), 400 - 2 * ENTRY);
        let mut walks = account.charge(Lists::Walks);
        let mut neg = account.charge(Lists::Neg);
        walks.set(WALK);
        neg.set(3 * WALK);
        assert_eq!(account.left(17), 400 - 2 * ENTRY);
        neg.set(3 * WALK + 300);
        assert_eq!((account.for_windows(15), account.left(15)), (100, 100));
        neg.set(4 * WALK);
        assert_eq!((account.for_windows(15), account.left(15)), (0, 0));
        neg.set(WALK);
        assert_eq!(account.lists(Lists::Neg), WALK);
        drop((walks, neg));
        assert_eq!(account.lists(Lists::Walks) + account.lists(Lists::Neg), 0);
        assert_eq!(account.for_windows(15), 400);
        // One that counts nowhere changes nothing.
        Charge::default().set(1 << 40);
        assert_eq!(account.for_windows(15), 400);
    }

    // Property: neither method takes the room of the other. Walks start in a quarter of it whatever the NIP-77 sessions
    // hold, also past the whole room, and in no more than a half; NIP-77 sessions start in a half whatever the walks
    // hold, and in no more than three quarters, while a quarter of that part stays free. One of either that is alone
    // starts with any bytes. Source of truth: docs/spec/flow.md#history-memory; a room of 3,200,000 B, by hand.
    #[test]
    fn parts_case_table() {
        // What the walks and the NIP-77 sessions hold, whether another walk starts, and the most bytes with which a
        // NIP-77 session starts beside another one.
        for (walks, neg, walk, most) in [
            (0, 0, true, 1_800_000),
            (WALK, 0, true, 1_800_000),
            (2 * WALK, 0, false, 1_200_000),
            (2 * WALK, 1_200_000, false, 0),
            (3 * WALK, 0, false, 1_200_000),
            (WALK, 1_600_000, true, 200_000),
            (WALK, 1_600_001, false, 199_999),
            (0, 9_000_000, true, 0),
            (1, 9_000_000, false, 0),
        ] {
            let account = Account::new(ROOM);
            let mut held = [Lists::Walks, Lists::Neg].map(|of| account.charge(of));
            held[0].set(walks);
            held[1].set(neg);
            let case = format!("walks {walks}, NIP-77 {neg}");
            assert_eq!(account.walk_starts(), walk, "{case}");
            assert_eq!(account.neg_starts(most, false), neg < 9_000_000, "{case}");
            assert!(!account.neg_starts(most + 1, false), "{case}");
            assert!(account.neg_starts(1 << 40, true), "{case}: alone");
        }
        assert!(
            Account::new(Room {
                sessions: 0,
                ..ROOM
            })
            .walk_starts()
        );
    }

    // Property: a NIP-77 session wants ids until they take a fifth of what the others leave of the part, whatever the
    // number of its need lists, and `FIRST` (500 ids of 630 B) in any case. So eight relays that give no body, one after
    // the other, never fill the part, and each of them wants some ids. Source of truth: docs/spec/flow.md#history-memory;
    // the part of 12,000,000 B, by hand.
    #[test]
    fn wanted_case_table() {
        let account = Account::new(Room {
            sessions: 16_000_000,
            ..ROOM
        });
        assert_eq!(FIRST, 315_000);
        assert_eq!(account.for_wanted(0), 2_400_000 / 630);
        let mut slow = Vec::new();
        let mut before = u64::MAX;
        for n in 0..8 {
            let mut charge = account.charge(Lists::Neg);
            charge.set(FIRST);
            let mut own = 0;
            // Need lists of 300 ids, until the session has no room.
            loop {
                let more = account.for_wanted(own).min(300);
                if more == 0 {
                    break;
                }
                own += more * 630;
                charge.set(own.max(FIRST));
            }
            assert!(own >= FIRST && own <= before, "{n}: {own} after {before}");
            before = own;
            slow.push(charge);
        }
        let held = account.lists(Lists::Neg);
        assert!((9_000_000..10_500_000).contains(&held), "{held}");
        let mut rest = account.charge(Lists::Neg);
        rest.set(12_000_000 - held);
        assert_eq!(account.for_wanted(FIRST), 0);
        assert_eq!(account.for_wanted(FIRST - 630), 1);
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

    // Property: with no reading, the account alone holds: from the instant at which nothing of both rooms is left until
    // the windows have a quarter of theirs again. The lists that leave with their sessions do not end it: the ids that
    // history brought into the open windows are still there. Source of truth: docs/spec/flow.md#history-memory; the
    // numbers here.
    #[test]
    fn guard_case_table_of_the_account() {
        let account = Account::new(Room {
            arrival: 0,
            windows: 100 * ENTRY,
            sessions: 100 * ENTRY,
        });
        let none = std::env::temp_dir().join("bb-no-such-cgroup");
        let map = SharedMap::default();
        let ids = bigbrotr_replay::fixtures::synthetic_at(120, 1_700_000_000);
        let mut guard = Guard::new(account.clone(), Arc::clone(&map), none);
        let mut lists = account.charge(Lists::Neg);
        for (brought, sessions, changes, held) in [
            (0, 199, false, false),
            (120, 79, false, false),
            (120, 80, true, true),
            (120, 0, false, true),
            (76, 0, false, true),
            (75, 0, true, false),
            (75, 125, true, true),
        ] {
            let mut now = bigbrotr_store::dedupe::Map::new();
            assert!(ids[..brought].iter().all(|e| now.skip(e, 0)));
            *write_map(&map) = now;
            lists.set(sessions * ENTRY);
            let case = format!("{brought} brought, {sessions}");
            assert_eq!(guard.judge().is_some(), changes, "{case}");
            assert_eq!(guard.held(), held, "{case}");
        }
    }
}
