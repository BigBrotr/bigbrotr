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
/// A row of a spot check (`store::writer::SampleRow`), which the stage keeps until the final row of its session.
pub(super) const SAMPLE: u64 = 64;
/// What a walk takes from its start to its end: the copies of the pages between two spot checks.
#[allow(clippy::as_conversions)] // from u32, in a const
pub(super) const WALK: u64 = CHECK_EVERY as u64 * PAGE_START as u64 * WALKED;
/// An id of the local set of a NIP-77 session, which its actor holds: `created_at` and the id. The client of each piece
/// reads the set in place (`net::neg::Local`).
pub(super) const LOCAL_ID: u64 = 40;
/// What a NIP-77 session takes from its start to its end beside its local set: the wanted ids of one body request. So
/// each session can want some ids, however little is left.
#[allow(clippy::as_conversions)] // from u32, in a const
pub(super) const FIRST: u64 = PAGE_START as u64 * WANTED_BYTES;
/// What a NIP-77 session with a local set of `ids` takes at its start.
pub(super) fn of_set(ids: usize) -> u64 {
    let ids = u64::try_from(ids).unwrap_or(u64::MAX);
    ids.saturating_mul(LOCAL_ID).saturating_add(FIRST)
}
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
    /// The open windows, their loads, and the entries that they added to the map.
    open: AtomicU64,
    windows: AtomicU64,
    loaded: AtomicU64,
    /// The entries of the map when the first of them opened: all of arrivals, as no window held one.
    arrived: AtomicU64,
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
            open: AtomicU64::new(0),
            windows: AtomicU64::new(0),
            loaded: AtomicU64::new(0),
            arrived: AtomicU64::new(0),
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

    /// `open` windows are open, load `bytes` and added `entries` to the map.
    pub(super) fn windows(&self, open: u64, bytes: u64, entries: u64) {
        self.0.windows.store(bytes, Ordering::Relaxed);
        self.0.loaded.store(entries, Ordering::Relaxed);
        self.0.open.store(open, Ordering::Relaxed);
    }

    /// The map has `entries` and no window is open: one opens now.
    pub(super) fn arrived(&self, entries: u64) {
        self.0.arrived.store(entries, Ordering::Relaxed);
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

    /// What arrivals take of the map: their 48 h part, or what the map held when no window was open, if that is more.
    fn arrivals(&self, entries: u64) -> u64 {
        let held = match self.0.open.load(Ordering::Relaxed) {
            0 => entries,
            _ => self.0.arrived.load(Ordering::Relaxed),
        };
        held.saturating_mul(ENTRY).max(self.0.room.arrival)
    }

    /// The room of the windows now. More arrivals than the share expects take of it, but the last quarter stays, so they
    /// never stop history: past that only the cgroup says that the memory is short (`Guard`).
    pub(super) fn room_of_windows(&self, entries: u64) -> u64 {
        let Room {
            arrival, windows, ..
        } = self.0.room;
        let above = self.arrivals(entries).saturating_sub(arrival);
        windows - above.min(windows / 4 * 3)
    }

    /// What the ids take that history brought into the open windows since their load. Arrivals above those of the first
    /// load count here too, until no window is open.
    fn brought(&self, entries: u64) -> u64 {
        entries
            .saturating_sub(self.0.loaded.load(Ordering::Relaxed))
            .saturating_mul(ENTRY)
            .saturating_sub(self.arrivals(entries))
    }

    /// What is left for another window: of the room of the windows, and never what the sessions took past theirs.
    pub(super) fn for_windows(&self, entries: u64) -> u64 {
        let lists = self
            .lists(Lists::Walks)
            .saturating_add(self.lists(Lists::Neg));
        self.room_of_windows(entries)
            .saturating_sub(self.0.windows.load(Ordering::Relaxed))
            .saturating_sub(self.brought(entries))
            .saturating_sub(lists.saturating_sub(self.0.room.sessions))
    }

    /// The windows have no room left, and the ids that history brought into them take a quarter of it or more. With
    /// fewer ids a hold would give little back and come again at once.
    fn full(&self, entries: u64) -> bool {
        let room = self.room_of_windows(entries);
        let brought = self.brought(entries);
        let used = brought.saturating_add(self.0.windows.load(Ordering::Relaxed));
        brought > 0 && brought >= room / 4 && used >= room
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

    /// The part of `of` has room for a session that takes `bytes` at its start; of the part of the NIP-77 sessions a
    /// quarter stays for what the running ones add.
    fn starts(&self, of: Lists, bytes: u64) -> bool {
        let part = self.part(of);
        let stays = match of {
            Lists::Walks => 0,
            Lists::Neg => part / 4,
        };
        let held = self.lists(of).saturating_add(bytes);
        held.saturating_add(stays) <= part
    }

    /// The most ids of the local set of a revisit: a quarter of the part, and what `FIRST` takes in any case. A revisit
    /// asks the newest part of its window that fits, so no set of one stops the others for long.
    pub(super) fn most_of_set(&self) -> usize {
        let most = (self.part(Lists::Neg) / 4).max(FIRST);
        usize::try_from(most / LOCAL_ID).unwrap_or(usize::MAX)
    }

    /// The ids that a NIP-77 session whose wanted ids take `own` bytes may still want: all of them take at most a fifth
    /// of what the other sessions leave of the part, so a relay that gives no body leaves room to each one after it.
    /// `FIRST` is its own in any case.
    pub(super) fn for_wanted(&self, own: u64) -> u64 {
        let free = self.part(Lists::Neg).saturating_sub(self.lists(Lists::Neg));
        let most = (free.saturating_add(own) / 5).max(FIRST);
        most.saturating_sub(own) / WANTED_BYTES
    }

    /// History gives its memory up: no credit, and every window closes at the next step of the plan.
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
    /// Takes the `bytes` of a session at its start in place of what it has, when the part of its method has room for them
    /// (`Account::starts`). `alone`, the only one of its kind at work, it always does, so a room below one session
    /// stops none. In a hold no session starts, and a set in the making grows no more.
    pub(super) fn starts(&mut self, bytes: u64, alone: bool) -> bool {
        let more = bytes.saturating_sub(self.bytes);
        let of = self.of.as_ref();
        let starts =
            of.is_none_or(|(account, of)| !account.held() && (alone || account.starts(*of, more)));
        if starts {
            self.set(bytes);
        }
        starts
    }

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
}

impl Guard {
    pub(super) fn new(account: Account, map: SharedMap, cgroup: PathBuf) -> Guard {
        Guard {
            account,
            map,
            cgroup,
        }
    }

    /// History gives its memory up now.
    pub(super) fn held(&self) -> bool {
        self.account.held()
    }

    /// The reason of a change of the hold, `None` with no change. It starts when the ids that history brought fill the
    /// room of the windows, or when the memory of the cgroup reaches 7/8 of its limit. It ends when no window is open,
    /// so history has given back what it can, and the memory is below 3/4 of the limit. No relay and no arrival decides
    /// that: the runner closes a window whoever runs in it (`Runner::give_up`).
    pub(super) fn judge(&self) -> Option<String> {
        let account = &self.account;
        // A cgroup with no limit of its own holds other processes too: its reading says nothing of collect.
        let (used, limit) = self.reading().unwrap_or((0, u64::MAX));
        let held = account.held();
        let reason = if held {
            let gone = account.0.open.load(Ordering::Relaxed) == 0;
            (gone && used < limit / 4 * 3)
                .then(|| format!("memory {used} < 3/4 of {limit}, no window of history open"))
        } else if used >= limit / 8 * 7 {
            Some(format!(
                "memory {used} >= 7/8 of {limit}: history sessions end, its windows close"
            ))
        } else {
            self.filled().map(|room| {
                format!("memory of history: its ids fill the {room} of its windows: history sessions end, its windows close")
            })
        }?;
        account.0.held.store(!held, Ordering::Relaxed);
        Some(reason)
    }

    /// The room of the windows when the ids that history brought fill it. The map and the loads change under the lock of
    /// the map (`Runner::weigh`), so both are read under it; a window load holds it for long and brings no such ids, so
    /// the next look is soon enough.
    fn filled(&self) -> Option<u64> {
        let map = self.map.try_read().ok()?;
        let entries = u64::try_from(map.len()).unwrap_or(u64::MAX);
        let full = self.account.full(entries);
        full.then(|| self.account.room_of_windows(entries))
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
        // A load of 600 B that added 5 entries; 10 of arrival; 2 that history brought.
        account.arrived(10);
        account.windows(1, 600, 5);
        assert_eq!(account.for_windows(15), 400);
        assert_eq!(account.for_windows(17), 400 - 2 * ENTRY);
        let mut walks = account.charge(Lists::Walks);
        let mut neg = account.charge(Lists::Neg);
        walks.set(WALK);
        neg.set(3 * WALK);
        assert_eq!(account.for_windows(17), 400 - 2 * ENTRY);
        neg.set(3 * WALK + 300);
        assert_eq!(account.for_windows(15), 100);
        neg.set(4 * WALK);
        assert_eq!(account.for_windows(15), 0);
        neg.set(WALK);
        assert_eq!(account.lists(Lists::Neg), WALK);
        drop((walks, neg));
        assert_eq!(account.lists(Lists::Walks) + account.lists(Lists::Neg), 0);
        assert_eq!(account.for_windows(15), 400);
        // One that counts nowhere changes nothing.
        Charge::default().set(1 << 40);
        assert_eq!(account.for_windows(15), 400);
    }

    // Property: arrivals above the 48 h part take of the room of the windows, never its last quarter, however many they
    // are; the count is that of the instant at which the first window opened, so what comes later counts as ids that
    // history brought. Source of truth: docs/spec/flow.md#history-memory; the numbers here, in entries.
    #[test]
    fn arrivals_case_table() {
        let account = Account::new(ARRIVALS);
        for (entries, room) in [
            (0, 100),
            (1_000, 100),
            (1_040, 60),
            (1_075, 25),
            (1_080, 25),
            (1 << 40, 25),
        ] {
            assert_eq!(account.for_windows(entries), room * ENTRY, "{entries}");
            assert_eq!(account.room_of_windows(entries), room * ENTRY, "{entries}");
        }
        account.arrived(1_040);
        account.windows(1, 10 * ENTRY, 5);
        assert_eq!(account.for_windows(1_045), 50 * ENTRY);
        assert_eq!(account.for_windows(1_055), 40 * ENTRY);
        assert_eq!(account.room_of_windows(1_055), 60 * ENTRY);
    }

    // Property: neither method takes the room of the other. Walks start in a quarter of it whatever the NIP-77 sessions
    // hold, also past the whole room, and in no more than a half; NIP-77 sessions start in a half whatever the walks
    // hold, and in no more than three quarters, while a quarter of that part stays free. One of either that is alone
    // starts with any bytes. One that does not start takes nothing. Source of truth: docs/spec/flow.md#history-memory;
    // a room of 3,200,000 B, by hand.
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
            for (of, bytes, alone, starts) in [
                (Lists::Walks, WALK, false, walk),
                (Lists::Walks, WALK, true, true),
                (Lists::Neg, most, false, neg < 9_000_000),
                (Lists::Neg, most + 1, false, false),
                (Lists::Neg, 1 << 40, true, true),
            ] {
                let before = account.lists(of);
                let mut charge = account.charge(of);
                assert_eq!(
                    charge.starts(bytes, alone),
                    starts,
                    "{case}: {bytes}, {alone}"
                );
                let takes = if starts { bytes } else { 0 };
                assert_eq!(account.lists(of), before + takes, "{case}: {bytes}");
            }
        }
    }

    // Property: the set of a revisit takes a quarter of the part of the NIP-77 sessions at most, and the 250,000 B of
    // `FIRST` in any case; a charge that grows as the set is read stops at what a session may start with, and takes only
    // what it adds. In a hold it takes nothing more, also when it is alone. Source of truth:
    // docs/spec/flow.md#history-memory; a part of 12,000,000 B, by hand.
    #[test]
    fn set_of_a_revisit() {
        let account = Account::new(Room {
            sessions: 16_000_000,
            ..ROOM
        });
        assert_eq!(account.most_of_set(), 75_000);
        assert_eq!(Account::new(ROOM).most_of_set(), 15_000);
        let mut other = account.charge(Lists::Neg);
        other.set(5_000_000);
        let mut set = account.charge(Lists::Neg);
        for (bytes, starts, held) in [
            (1_000_000, true, 6_000_000),
            (4_000_000, true, 9_000_000),
            (4_000_001, false, 9_000_000),
            (500_000, true, 5_500_000),
        ] {
            assert_eq!(set.starts(bytes, false), starts, "{bytes}");
            assert_eq!(account.lists(Lists::Neg), held, "{bytes}");
        }
        account.0.held.store(true, Ordering::Relaxed);
        assert!(!set.starts(600_000, false) && !set.starts(600_000, true));
        assert_eq!(account.lists(Lists::Neg), 5_500_000);
    }

    // Property: a NIP-77 session wants ids until they take a fifth of what the others leave of the part, whatever the
    // number of its need lists, and `FIRST` (500 ids of 500 B) in any case. So eight relays that give no body, one after
    // the other, never fill the part, and each of them wants some ids. Source of truth: docs/spec/flow.md#history-memory;
    // the part of 12,000,000 B, by hand.
    #[test]
    fn wanted_case_table() {
        let account = Account::new(Room {
            sessions: 16_000_000,
            ..ROOM
        });
        assert_eq!(FIRST, 250_000);
        assert_eq!(account.for_wanted(0), 2_400_000 / 500);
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
                own += more * 500;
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
        assert_eq!(account.for_wanted(FIRST - 500), 1);
    }

    /// 1,000 entries for the 48 h part, 100 for the windows and 100 for the sessions.
    const ARRIVALS: Room = Room {
        arrival: 1_000 * ENTRY,
        windows: 100 * ENTRY,
        sessions: 100 * ENTRY,
    };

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
    // files holds nothing back, whatever it reads. Source of truth: docs/spec/flow.md#history-memory; the numbers here.
    #[test]
    fn guard_case_table_of_the_cgroup() {
        let cgroup = Cgroup::new("guard");
        let guard = Guard::new(Account::default(), SharedMap::default(), cgroup.0.clone());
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

    // Property: with no reading, the account alone holds: from the instant at which the ids that history brought take a
    // quarter of the room of the windows or more and fill it with the loads, until no window is open. Nothing flaps: the
    // lists that leave with their sessions do not end the hold, as the ids are still there, and ids that would give
    // little back start none. Source of truth: docs/spec/flow.md#history-memory; the numbers here, in entries.
    #[test]
    fn guard_case_table_of_the_account() {
        let account = Account::new(Room {
            arrival: 0,
            ..ARRIVALS
        });
        let none = std::env::temp_dir().join("bb-no-such-cgroup");
        let map = SharedMap::default();
        let ids = bigbrotr_replay::fixtures::synthetic_at(120, 1_700_000_000);
        let guard = Guard::new(account.clone(), Arc::clone(&map), none);
        let mut lists = account.charge(Lists::Neg);
        for (open, load, brought, sessions, changes, held) in [
            (1, 0, 0, 199, false, false),
            (1, 0, 99, 0, false, false),
            (1, 0, 120, 80, true, true),
            (1, 0, 120, 0, false, true),
            (1, 0, 76, 0, false, true),
            (1, 0, 0, 0, false, true),
            (0, 0, 75, 0, true, false),
            (0, 0, 75, 125, false, false),
            (2, 100, 24, 0, false, false),
            (2, 76, 24, 0, false, false),
            (2, 75, 25, 0, true, true),
            (1, 75, 0, 0, false, true),
            (0, 0, 0, 0, true, false),
        ] {
            let mut now = bigbrotr_store::dedupe::Map::new();
            assert!(ids[..brought].iter().all(|e| now.skip(e, 0)));
            *write_map(&map) = now;
            account.windows(open, load * ENTRY, 0);
            lists.set(sessions * ENTRY);
            let case =
                format!("{open} windows of {load}, {brought} brought, {sessions} of the sessions");
            assert_eq!(guard.judge().is_some(), changes, "{case}");
            assert_eq!(guard.held(), held, "{case}");
        }
    }

    // Property: arrivals above the 48 h part, by 80% of the room of the windows and by all of it, start no hold and keep
    // none: history has nothing to give back for them. A hold that the cgroup started ends at the first look that finds
    // the memory free and no window open. Source of truth: docs/spec/flow.md#history-memory; the numbers here.
    #[test]
    fn arrivals_hold_no_history() {
        for arrivals in [1_080, 1_100] {
            let account = Account::new(ARRIVALS);
            let map = SharedMap::default();
            let ids = bigbrotr_replay::fixtures::synthetic_at(arrivals, 1_700_000_000);
            assert!(ids.iter().all(|e| write_map(&map).skip(e, 0)));
            let cgroup = Cgroup::new(&format!("arrivals-{arrivals}"));
            cgroup.write(100, 0, "1000");
            let guard = Guard::new(account.clone(), map, cgroup.0.clone());
            let mut lists = account.charge(Lists::Neg);
            lists.set(120 * ENTRY);
            assert_eq!(guard.judge(), None, "{arrivals}: no hold");
            cgroup.write(900, 0, "1000");
            assert!(guard.judge().is_some() && guard.held(), "{arrivals}");
            cgroup.write(100, 0, "1000");
            assert!(guard.judge().is_some() && !guard.held(), "{arrivals}");
            assert_eq!(guard.judge(), None, "{arrivals}: no hold again");
        }
    }
}
