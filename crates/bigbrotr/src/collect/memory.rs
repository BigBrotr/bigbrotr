//! The memory of history (docs/spec/flow.md#history-memory). `Account` is the one place that counts what history keeps
//! in RAM for each id: the lists of its running sessions. Each holder of a list has a `Charge`, which gives its bytes
//! back when it drops, so a session that ends on any path leaves nothing in the account. `Guard` compares the cgroup of
//! the process with its limit, and says when no new list may start.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use bigbrotr_net::walk::CHECK_EVENTS;

/// What the stage keeps of each copy of a walk until the next spot check of the walk, and of each held `neg` sighting.
pub(super) const WALKED: u64 = 16;
pub(super) const ANNOUNCED: u64 = 48;
/// A row of a spot check (`store::writer::SampleRow`), which the stage keeps until the final row of its session.
pub(super) const SAMPLE: u64 = 64;
/// What a walk takes from its start to its end: the copies of the pages between two spot checks.
#[allow(clippy::as_conversions)] // from usize, in a const
pub(super) const WALK: u64 = CHECK_EVENTS as u64 * WALKED;
/// An id of the local set of a NIP-77 session, which its actor holds: `created_at` and the id. The client of each piece
/// reads the set in place (`net::neg::Local`).
pub(super) const LOCAL_ID: u64 = 40;
/// An id of the open piece of a NIP-77 session (`scheduler::piece`), with what the session keeps of it after it asked:
/// its hash for the spot check, and the id again when the relay does not serve it.
pub(super) const WAITING: u64 = 64;
/// That hash alone, once the piece is done, and an unserved id.
pub(super) const ASKED: u64 = 8;
pub(super) const UNSERVED: u64 = 32;
/// What a NIP-77 session takes from its start to its end beside its local set: 4,000 ids of a piece, 8 requests. So each
/// session has a piece, however little is left.
pub(super) const FIRST: u64 = 4_000 * WAITING;
/// What it takes with the fewest ids that a local set may have (`Charge::set_room`).
pub(super) const LEAST: u64 = 2 * FIRST;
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
    /// The room of the lists of the sessions (`config::Collect::lists`).
    room: AtomicU64,
    /// The sums of the living charges.
    walks: AtomicU64,
    neg: AtomicU64,
    /// No list starts (`Guard`).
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
            walks: AtomicU64::new(0),
            neg: AtomicU64::new(0),
            held: AtomicBool::new(false),
        }))
    }

    /// From now on the lists have `room` bytes. Those of the running sessions stay to their ends: under a smaller room no
    /// session starts until they fit.
    pub(super) fn resize(&self, room: u64) {
        self.0.room.store(room, Ordering::Relaxed);
    }

    /// A list of a session of `of`, empty until its holder sets it.
    pub(super) fn charge(&self, of: Lists) -> Charge {
        Charge {
            of: Some((self.clone(), of)),
            bytes: 0,
        }
    }

    /// What the lists hold above the room of now.
    pub(super) fn above(&self) -> u64 {
        let held = self
            .lists(Lists::Walks)
            .saturating_add(self.lists(Lists::Neg));
        held.saturating_sub(self.0.room.load(Ordering::Relaxed))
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

    /// The part of the room of the sessions that those of `of` may hold now: what the others leave, but the walks from
    /// a quarter to a half of the room, and the NIP-77 sessions from a half to three quarters.
    fn part(&self, of: Lists) -> u64 {
        let room = self.0.room.load(Ordering::Relaxed);
        let (least, others) = match of {
            Lists::Walks => (room / 4, Lists::Neg),
            Lists::Neg => (room / 2, Lists::Walks),
        };
        room.saturating_sub(self.lists(others))
            .clamp(least, least.saturating_add(room / 4))
    }

    /// What the part of `of` lacks for a session that takes `bytes` at its start; of the part of the NIP-77 sessions a
    /// quarter stays for what the running ones add.
    pub(super) fn lacks(&self, of: Lists, bytes: u64) -> u64 {
        let part = self.part(of);
        let stays = match of {
            Lists::Walks => 0,
            Lists::Neg => part / 4,
        };
        let held = self.lists(of).saturating_add(bytes);
        held.saturating_add(stays).saturating_sub(part)
    }

    /// The most that the ids of the sessions which a pause stopped take together: half of the part (start value).
    pub(super) fn most_parked(&self) -> u64 {
        self.part(Lists::Neg) / 2
    }

    /// The most ids of a local set: a quarter of the part, and what `FIRST` takes in any case. A session asks the newest
    /// part of its window that fits, so no set of one stops the others for long.
    pub(super) fn most_of_set(&self) -> usize {
        let most = (self.part(Lists::Neg) / 4).max(FIRST);
        usize::try_from(most / LOCAL_ID).unwrap_or(usize::MAX)
    }

    /// A NIP-77 session that holds `bytes` ends with the piece that it has, and the next one asks the rest of its window: a
    /// quarter of the part, as a local set (start value). The relay decides how many ids it lists, so a session that held those
    /// of its whole window would hold any number. With all of them above their part each ends so, once it has what `FIRST`
    /// takes.
    pub(super) fn is_full(&self, bytes: u64) -> bool {
        let part = self.part(Lists::Neg);
        let most = match self.lists(Lists::Neg) > part {
            true => FIRST,
            false => (part / 4).max(FIRST),
        };
        bytes >= most
    }

    /// The most ids of the next piece of a NIP-77 session (docs/spec/collect.md#nip77, "Pieces"): a fifth of what the
    /// sessions leave of the part, so a relay that gives no body leaves room to each one after it, and `FIRST` in any
    /// case.
    pub(super) fn of_piece(&self) -> u64 {
        (self.free() / 5).max(FIRST) / WAITING
    }

    /// `ids` more held `neg` sightings of a session have room: in what the sessions leave of the part, or in what `FIRST`
    /// takes.
    pub(super) fn has_room(&self, ids: u64) -> bool {
        ids.saturating_mul(ANNOUNCED) <= self.free().max(FIRST)
    }

    fn free(&self) -> u64 {
        self.part(Lists::Neg).saturating_sub(self.lists(Lists::Neg))
    }

    /// The ids that all pieces have room for beside those that they hold.
    pub(super) fn ids_free(&self) -> u64 {
        self.free().max(FIRST) / WAITING
    }

    /// The memory of collect is short: no session of history starts.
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
    /// (`Account::lacks`). `alone`, the only one of its kind at work, it always does, so a room below one session
    /// stops none. In a hold no session starts.
    pub(super) fn starts(&mut self, bytes: u64, alone: bool) -> bool {
        let more = bytes.saturating_sub(self.bytes);
        let of = self.of.as_ref();
        let starts = of.is_none_or(|(account, of)| {
            !account.held() && (alone || account.lacks(*of, more) == 0)
        });
        if starts {
            self.set(bytes);
        }
        starts
    }

    /// Takes the room of a local set of as many ids as it may have (`Account::most_of_set`), or of half as many again and
    /// again while the part has no room; `None`: not even for the fewest ids that a set may have. `alone` as in `starts`.
    pub(super) fn set_room(&mut self, alone: bool) -> Option<usize> {
        let least = usize::try_from(FIRST / LOCAL_ID).unwrap_or(usize::MAX);
        let mut most = (self.of.as_ref()).map_or(usize::MAX, |(account, _)| account.most_of_set());
        while !self.starts(of_set(most), alone) {
            if most <= least {
                return None;
            }
            most = (most / 2).max(least);
        }
        Some(most)
    }

    pub(super) fn bytes(&self) -> u64 {
        self.bytes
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

/// Watches the cgroup for the hold of history (docs/spec/flow.md#history-memory). It guards what no count holds: the
/// share of each part is bounded by itself.
pub(super) struct Guard {
    account: Account,
    /// The folder of the cgroup of the process; a test gives one of its own.
    pub(super) cgroup: PathBuf,
}

impl Guard {
    pub(super) fn new(account: Account, cgroup: PathBuf) -> Guard {
        Guard { account, cgroup }
    }

    /// No session of history starts now.
    pub(super) fn held(&self) -> bool {
        self.account.held()
    }

    /// The reason of a change of the hold, `None` with no change. It starts when the memory of the cgroup reaches 7/8 of
    /// its limit and ends below 3/4: the sessions that run go on to their ends, which give their lists back.
    pub(super) fn judge(&self) -> Option<String> {
        // A cgroup with no limit of its own holds other processes too: its reading says nothing of collect.
        let (used, limit) = self.reading().unwrap_or((0, u64::MAX));
        let held = self.held();
        let reason = if held {
            (used < limit / 4 * 3).then(|| format!("memory {used} < 3/4 of {limit}"))
        } else {
            let full = used >= limit / 8 * 7;
            full.then(|| format!("memory {used} >= 7/8 of {limit}: no history session starts"))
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

    /// Four walks for the sessions.
    const ROOM: u64 = 4 * WALK;

    // Property: a charge counts in the lists of its method until it drops, and then leaves nothing; one that counts
    // nowhere changes nothing. Source of truth: docs/spec/flow.md#history-memory.
    #[test]
    fn dropped_charge_leaves_nothing() {
        let account = Account::new(ROOM);
        let mut walks = account.charge(Lists::Walks);
        let mut neg = account.charge(Lists::Neg);
        walks.set(WALK);
        neg.set(3 * WALK);
        neg.set(2 * WALK);
        Charge::default().set(1 << 40);
        let lists = || [Lists::Walks, Lists::Neg].map(|of| account.lists(of));
        assert_eq!(lists(), [WALK, 2 * WALK]);
        drop((walks, neg));
        assert_eq!(lists(), [0, 0]);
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

    // Property: a local set takes a quarter of the part of the NIP-77 sessions at most, and the 256,000 B of `FIRST` in
    // any case; a charge takes only what it adds, and stops at what a session may start with. A set whose quarter has
    // no room gets a half of it, and again, down to the ids of `FIRST` and no lower; one that is alone gets it whole. In a
    // hold none gets any, also when it is alone. Source of truth: docs/spec/flow.md#history-memory; a part of
    // 12,000,000 B, by hand: 9,000,000 B of it to start with.
    #[test]
    fn room_of_a_set() {
        let account = Account::new(16_000_000);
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
        drop(set);
        for (others, alone, most) in [
            (0, false, Some(75_000)),
            (5_744_000, false, Some(75_000)),
            (5_744_001, false, Some(37_500)),
            (8_369_000, false, Some(9_375)),
            (8_488_000, false, Some(6_400)),
            (8_488_001, false, None),
            (8_488_001, true, Some(75_000)),
        ] {
            other.set(others);
            let mut set = account.charge(Lists::Neg);
            assert_eq!(set.set_room(alone), most, "{others}, {alone}");
            let takes = most.map_or(0, of_set);
            assert_eq!(account.lists(Lists::Neg), others + takes, "{others}");
        }
        account.0.held.store(true, Ordering::Relaxed);
        let mut set = account.charge(Lists::Neg);
        assert_eq!((set.set_room(false), set.set_room(true)), (None, None));
        assert!(!set.starts(1, true));
    }

    // Property: the next piece of a session has room for a fifth of what the sessions leave of the part, and for 4,000 ids
    // in any case. So relays that give no body, one after the other, never fill the part, and each of them has a piece.
    // Source of truth: docs/spec/flow.md#history-memory; the part of 12,000,000 B, by hand.
    #[test]
    fn piece_case_table() {
        let account = Account::new(16_000_000);
        assert_eq!(FIRST, 256_000);
        assert_eq!((account.of_piece(), account.ids_free()), (37_500, 187_500));
        let mut slow = Vec::new();
        let mut before = u64::MAX;
        for n in 0..12 {
            let piece = account.of_piece();
            assert!(
                piece >= 4_000 && piece <= before,
                "{n}: {piece} after {before}"
            );
            before = piece;
            let mut charge = account.charge(Lists::Neg);
            charge.set(piece * WAITING);
            slow.push(charge);
        }
        let held = account.lists(Lists::Neg);
        assert!((10_000_000..12_000_000).contains(&held), "{held}");
        let mut rest = account.charge(Lists::Neg);
        rest.set(16_000_000);
        assert_eq!((account.of_piece(), account.ids_free()), (4_000, 4_000));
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
    // files holds nothing back, whatever it reads. Source of truth: docs/spec/flow.md#history-memory; the numbers here.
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
