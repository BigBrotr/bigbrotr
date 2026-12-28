//! One wait for the disk in each epoch (docs/spec/flow.md#one-sync). After its last insert and before its PostgreSQL
//! commit a writer calls `syncfs` once on the disk of ClickHouse, in place of a sync of each file of each part. That
//! holds only when a folder that this process sees is on the disk that ClickHouse writes, under the same kernel:
//! `prove` finds out. Else ClickHouse syncs each insert itself, as the schema file says, and no call is made.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::client::Client;
use crate::{Error, Store, ch_error};

/// The tables that an epoch of collect or of the census and a block of an import write, with those that a view fills
/// from them. Only these have two forms: `set_form` turns their synced inserts off where one call covers them. After a
/// failed call each row is sent again: it merges with the first one, or is there twice in `checks`, `relay_state_log` and
/// `rounds`. `retention` keeps its synced insert, which is rare: ClickHouse skips the second insert of a token that it took,
/// also with the rows of the first gone from the disk.
pub const EPOCH_TABLES: [&str; 22] = [
    "events",
    "sightings",
    "sessions",
    "transitions",
    "samples",
    "checks",
    "relays",
    "hosts",
    "docs",
    "certs",
    "ip_info",
    "relay_state_log",
    "rounds",
    "relay_latest",
    "id_index",
    "tags",
    "by_time",
    "by_author",
    "by_arrival",
    "collect_span",
    "session_span",
    "check_day",
];

/// The file systems on which the power-cut test passes (docs/spec/code.md#power-cut), by the number of statfs(2). On
/// any other one, as a network folder, the folder of another system in Docker Desktop, or tmpfs, each insert is synced.
const PROVEN: [i64; 2] = [0xEF53, 0x5846_5342];

/// The reads that must agree before a folder counts as on the disk of ClickHouse, and the most reads for that.
const AGREE: u32 = 5;
const READS: u32 = 200;
const PAUSE: Duration = Duration::from_millis(20);
/// The free bytes of one file system move by less than this around one read, also beside a merge.
const MOVES: u64 = 64 << 20;
/// ClickHouse reads the uptime of its kernel once a second.
const UPTIME_S: f64 = 10.0;

/// The moment before the first write that a call has to cover (`DiskSync::since`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Since(u64);

/// How the writers of this process get their rows onto the disk.
#[derive(Clone, Default)]
pub struct DiskSync(Option<Arc<Caller>>);

struct Caller {
    asked: mpsc::Sender<oneshot::Sender<()>>,
    failed: Arc<Failed>,
}

/// The failed calls. The kernel tells a failed write once to each open folder, and later calls succeed although the
/// bytes are gone: so each caller asks whether any call failed since its first write, not how its own call ended.
#[derive(Default)]
struct Failed {
    calls: AtomicU64,
    why: Mutex<String>,
}

impl DiskSync {
    /// `folders` are open from here on: the kernel tells a failed write only to a folder that was open before it.
    fn of_folders(folders: Vec<PathBuf>) -> Result<DiskSync, Error> {
        let open = folders
            .into_iter()
            .map(|path| match File::open(&path) {
                Ok(folder) => Ok((path, folder)),
                Err(e) => Err(Error::DiskSync {
                    reason: format!("open {}: {e}", path.display()),
                }),
            })
            .collect::<Result<Vec<_>, Error>>()?;
        DiskSync::start(move || {
            // Each disk is asked, also after one that failed.
            let mut done = Ok(());
            for (path, folder) in &open {
                if let Err(e) = rustix::fs::syncfs(folder) {
                    done = Err(format!("syncfs of {}: {e}", path.display()));
                }
            }
            done
        })
    }

    /// `call` runs on a thread of its own: a disk that hangs holds it for as long as it hangs, and nothing else.
    pub(crate) fn start(
        mut call: impl FnMut() -> Result<(), String> + Send + 'static,
    ) -> Result<DiskSync, Error> {
        let (asked, waiting) = mpsc::channel::<oneshot::Sender<()>>();
        let failed = Arc::new(Failed::default());
        let told = Arc::clone(&failed);
        std::thread::Builder::new()
            .name("disk-sync".to_owned())
            .spawn(move || {
                while let Ok(first) = waiting.recv() {
                    // All who asked before this call starts have written what it has to cover.
                    let all: Vec<_> = std::iter::once(first).chain(waiting.try_iter()).collect();
                    if let Err(why) = call() {
                        *told.why.lock().unwrap_or_else(PoisonError::into_inner) = why;
                        told.calls.fetch_add(1, Ordering::SeqCst);
                    }
                    for one in all {
                        // A caller that no longer waits reads `failed` at its next call.
                        let _ = one.send(());
                    }
                }
            })
            .map_err(|e| Error::DiskSync {
                reason: format!("start the thread of syncfs: {e}"),
            })?;
        Ok(DiskSync(Some(Arc::new(Caller { asked, failed }))))
    }

    /// One call covers each epoch; `false`: ClickHouse syncs each insert.
    pub fn is_one_call(&self) -> bool {
        self.0.is_some()
    }

    /// Before the first write that a later `sync` has to cover.
    pub fn since(&self) -> Since {
        let calls = |c: &Arc<Caller>| c.failed.calls.load(Ordering::SeqCst);
        Since(self.0.as_ref().map_or(0, calls))
    }

    /// `Ok`: every row that ClickHouse acknowledged since `since` is on the disk. `Err`: some of them can be gone, also
    /// when a later call succeeds, so they are written again after a new `since`.
    pub async fn sync(&self, since: Since) -> Result<(), Error> {
        let Some(caller) = &self.0 else {
            return Ok(());
        };
        let (done, wait) = oneshot::channel();
        let gone = |_| Error::DiskSync {
            reason: "the thread of syncfs ended".to_owned(),
        };
        caller.asked.send(done).map_err(|_| gone(()))?;
        wait.await.map_err(|_| gone(()))?;
        if self.since() == since {
            return Ok(());
        }
        let why = caller.failed.why.lock();
        Err(Error::DiskSync {
            reason: why.unwrap_or_else(PoisonError::into_inner).clone(),
        })
    }
}

/// `f_type`, the free and the whole bytes of the file system of `folder`, as `system.disks` counts them.
fn volume(folder: &Path) -> Option<(i64, u64, u64)> {
    let kind = i64::try_from(rustix::fs::statfs(folder).ok()?.f_type).ok()?;
    let s = rustix::fs::statvfs(folder).ok()?;
    Some((
        kind,
        s.f_bavail.checked_mul(s.f_frsize)?,
        s.f_blocks.checked_mul(s.f_frsize)?,
    ))
}

/// The uptime of the kernel in seconds, where ClickHouse reads it too.
fn uptime() -> Option<f64> {
    let text = std::fs::read_to_string("/proc/uptime").ok()?;
    text.split_whitespace().next()?.parse().ok()
}

/// `folder` and the folders right in it, those on a file system of `PROVEN`. A second disk of ClickHouse is found when
/// one of them is on it.
fn candidates(folder: &Path) -> Vec<PathBuf> {
    let inside = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let inside = inside.map(|f| f.path()).filter(|p| p.is_dir());
    std::iter::once(folder.to_owned())
        .chain(inside)
        .filter(|p| volume(p).is_some_and(|(kind, ..)| PROVEN.contains(&kind)))
        .collect()
}

/// One read of a disk: as ClickHouse saw it, between two looks at a folder.
#[derive(Clone, Copy, Debug)]
struct Look {
    before: (u64, u64),
    engine: (u64, u64),
    after: (u64, u64),
}

/// What one read says of a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Says {
    /// The two are one file system, by this read.
    Same,
    /// They cannot be one.
    Other,
    /// Both looks at the folder were on one side: a write came between.
    Nothing,
}

impl Look {
    /// Two disks of one size are common, so the size alone proves nothing; the free bytes of two are never equal to the
    /// block again and again.
    fn says(&self) -> Says {
        let (free, total) = self.engine;
        let low = self.before.0.min(self.after.0);
        let high = self.before.0.max(self.after.0);
        if total != self.before.1 || total != self.after.1 {
            return Says::Other;
        }
        if free < low.saturating_sub(MOVES) || free > high.saturating_add(MOVES) {
            return Says::Other;
        }
        if (low..=high).contains(&free) && high - low <= MOVES {
            Says::Same
        } else {
            Says::Nothing
        }
    }
}

#[derive(clickhouse::Row, Deserialize)]
struct Disk {
    name: String,
    local: bool,
    free: u64,
    total: u64,
    uptime: f64,
}

/// The disks of the policies `record` and `derived`, each with a folder in or at `folder` that is on it. A disk that is
/// not here is not proven: it is remote or of a file system with no proof, its ClickHouse runs under another kernel, or
/// no folder is on it.
async fn prove(ch: &Client, folder: &Path) -> Result<BTreeMap<String, PathBuf>, Error> {
    let mut proven = BTreeMap::new();
    let folders = candidates(folder);
    if folders.is_empty() {
        return Ok(proven);
    }
    let mut agreed: BTreeMap<(String, usize), u32> = BTreeMap::new();
    let mut other: BTreeSet<(String, usize)> = BTreeSet::new();
    let look = || -> Vec<Option<(u64, u64)>> {
        let of = |f: &PathBuf| volume(f).map(|(_, free, total)| (free, total));
        folders.iter().map(of).collect()
    };
    for _ in 0..READS {
        let before = look();
        let disks: Vec<Disk> = ch
            .query(
                "SELECT name, type = 'Local' AND NOT is_remote AS local, free_space + keep_free_space AS free, \
                   total_space + keep_free_space AS total, \
                   (SELECT max(value) FROM system.asynchronous_metrics WHERE metric = 'OSUptime') AS uptime \
                 FROM system.disks WHERE name IN (SELECT arrayJoin(disks) FROM system.storage_policies \
                   WHERE policy_name IN ('record', 'derived'))",
            )
            .fetch_all()
            .await
            .map_err(ch_error("read the disks of ClickHouse"))?;
        let after = look();
        let now = uptime();
        let mut open = false;
        for disk in disks.iter().filter(|d| d.local) {
            let here = now.is_some_and(|now| (now - disk.uptime).abs() <= UPTIME_S);
            for (at, (before, after)) in before.iter().zip(&after).enumerate() {
                let key = (disk.name.clone(), at);
                if proven.contains_key(&disk.name) || other.contains(&key) {
                    continue;
                }
                open = true;
                let (Some(before), Some(after)) = (*before, *after) else {
                    continue;
                };
                let engine = (disk.free, disk.total);
                let look = Look {
                    before,
                    engine,
                    after,
                };
                match look.says() {
                    Says::Other => {
                        other.insert(key);
                    }
                    Says::Same if here => {
                        let agree = agreed.entry(key).or_default();
                        *agree += 1;
                        if *agree >= AGREE
                            && let Some(path) = folders.get(at)
                        {
                            proven.insert(disk.name.clone(), path.clone());
                        }
                    }
                    Says::Same | Says::Nothing => {}
                }
            }
        }
        if !open {
            break;
        }
        tokio::time::sleep(PAUSE).await;
    }
    Ok(proven)
}

#[derive(clickhouse::Row, Deserialize)]
struct Table {
    name: String,
    /// ClickHouse syncs the files of each insert and the folder of its part.
    synced: bool,
    disks: Vec<String>,
}

impl Table {
    fn is_on(&self, proven: &BTreeMap<String, PathBuf>) -> bool {
        !self.disks.is_empty() && self.disks.iter().all(|d| proven.contains_key(d))
    }
}

/// `EPOCH_TABLES` as ClickHouse has them now.
async fn tables(ch: &Client) -> Result<Vec<Table>, Error> {
    ch.query(
        "SELECT name, match(engine_full, 'fsync_after_insert = 1') AND match(engine_full, 'fsync_part_directory = 1') AS synced, \
           (SELECT groupArray((policy_name, disks)) FROM (SELECT policy_name, groupUniqArrayArray(disks) AS disks \
              FROM system.storage_policies GROUP BY policy_name)) AS policies, \
           arrayFlatten(arrayMap(p -> p.2, arrayFilter(p -> p.1 = storage_policy, policies))) AS disks \
         FROM system.tables WHERE database = currentDatabase() AND has(?, name) ORDER BY name",
    )
    .bind(EPOCH_TABLES.as_slice())
    .fetch_all()
    .await
    .map_err(ch_error("read how the tables of an epoch are synced"))
}

/// Whether ClickHouse is to sync each insert into the tables of an epoch itself.
async fn set(ch: &Client, table: &str, synced: bool) -> Result<(), Error> {
    let on = u8::from(synced);
    ch.query(&format!(
        "ALTER TABLE `{table}` MODIFY SETTING fsync_after_insert = {on}, fsync_part_directory = {on}"
    ))
    .execute()
    .await
    .map_err(ch_error("set how the tables of an epoch are synced"))
}

// docs/spec/flow.md#one-sync.
/// How an epoch waits for the disk before its acknowledgement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EpochSync {
    /// Once, for all its rows.
    Once,
    /// At each insert, for no role is proven to see the disk of each table.
    EachInsert,
}

impl EpochSync {
    /// The form that ClickHouse has now; `None` before the tables are there.
    pub(crate) async fn read(ch: &Client) -> Result<Option<EpochSync>, Error> {
        let tables = tables(ch).await?;
        Ok(
            (!tables.is_empty()).then(|| match tables.iter().any(|t| t.synced) {
                true => EpochSync::EachInsert,
                false => EpochSync::Once,
            }),
        )
    }
}

/// Turns the synced inserts of `EPOCH_TABLES` off where each disk of the table is proven (`Store::on_disk`), and on
/// elsewhere. `migrate` calls it before the roles start; each of them then proves the disk for itself
/// (`Store::with_disk`), as after a restart of the host no `migrate` runs. Returns whether one call covers every table.
/// The store is the admin user.
pub async fn set_form(store: &Store) -> Result<bool, Error> {
    let mut one_call = true;
    for table in tables(store.clickhouse()).await? {
        let synced = !table.is_on(&store.proven);
        one_call &= !synced;
        if synced != table.synced {
            set(store.clickhouse(), &table.name, synced).await?;
        }
    }
    Ok(one_call)
}

impl Store {
    /// This store, whose writers call `syncfs` on each disk of ClickHouse that has a folder in or at `folder`.
    pub async fn on_disk(mut self, folder: Option<&Path>) -> Result<Store, Error> {
        if let Some(folder) = folder {
            self.proven = prove(&self.ch, folder).await?;
        }
        let folders: BTreeSet<PathBuf> = self.proven.values().cloned().collect();
        if !folders.is_empty() {
            self.disk = DiskSync::of_folders(folders.into_iter().collect())?;
        }
        Ok(self)
    }

    /// `on_disk` for a process that writes rows. An error when ClickHouse syncs no insert into a table whose disk is
    /// not proven: what this process writes there would be acknowledged and not be on the disk.
    pub async fn with_disk(self, folder: Option<&Path>) -> Result<Store, Error> {
        let store = self.on_disk(folder).await?;
        let tables = tables(&store.ch).await?;
        let open = tables
            .iter()
            .filter(|t| !t.synced && !t.is_on(&store.proven));
        let open: Vec<String> = open.map(|t| t.name.clone()).collect();
        if !open.is_empty() {
            return Err(Error::NotSynced { tables: open });
        }
        let folders: BTreeSet<_> = store
            .proven
            .values()
            .map(|f| f.display().to_string())
            .collect();
        let folders: Vec<String> = folders.into_iter().collect();
        match folders.is_empty() {
            true => tracing::info!(
                "the disk: ClickHouse syncs each insert, for no folder here is proven to be on its disk"
            ),
            false => tracing::info!(
                folders = folders.join(", "),
                "the disk: one syncfs for each epoch"
            ),
        }
        Ok(store)
    }

    /// This store with the call of `other`, a store of the same process.
    pub fn with_disk_of(mut self, other: &Store) -> Store {
        self.disk = other.disk.clone();
        self.proven = other.proven.clone();
        self
    }

    /// How the rows that this store sends get onto the disk.
    pub fn disk(&self) -> &DiskSync {
        &self.disk
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use super::{DiskSync, Look, MOVES, Says};

    /// A call that takes its answers from the test, which counts the calls.
    fn answered() -> (DiskSync, mpsc::Sender<Result<(), String>>, Arc<AtomicU32>) {
        let (answer, answers) = mpsc::channel();
        let calls = Arc::new(AtomicU32::new(0));
        let called = Arc::clone(&calls);
        let disk = DiskSync::start(move || {
            called.fetch_add(1, Ordering::SeqCst);
            answers.recv().unwrap()
        });
        (disk.unwrap(), answer, calls)
    }

    // Property: a failed call counts for everyone who wrote before it, also for one whose own call came later and
    // succeeded, or who stopped waiting for the failed one; a writer that starts after it is not told. Source of truth:
    // Linux tells a failed write once, to one call (docs/spec/flow.md#one-sync).
    #[tokio::test]
    async fn a_failed_call_counts_for_each_write_before_it() {
        let (disk, answer, _) = answered();
        let (first, second) = (disk.since(), disk.since());
        let given_up = tokio::time::timeout(Duration::from_millis(1), disk.sync(first)).await;
        assert!(given_up.is_err());
        answer.send(Err("the disk said no".to_owned())).unwrap();
        for since in [first, second] {
            answer.send(Ok(())).unwrap();
            let told = disk.sync(since).await.unwrap_err().to_string();
            assert!(told.contains("the disk said no"), "{told}");
        }
        let later = disk.since();
        answer.send(Ok(())).unwrap();
        disk.sync(later).await.unwrap();
    }

    // Property: a disk that does not answer holds its callers and nothing else: the only thread of the runtime goes on,
    // and those who wait share the next call. Source of truth: the calls counted here.
    #[tokio::test]
    async fn callers_wait_beside_a_disk_that_hangs() {
        let (disk, answer, calls) = answered();
        let wait = |disk: &DiskSync| {
            let (disk, since) = (disk.clone(), disk.since());
            tokio::spawn(async move { disk.sync(since).await })
        };
        let first = wait(&disk);
        while calls.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        let rest = [wait(&disk), wait(&disk), wait(&disk)];
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert!(!first.is_finished() && rest.iter().all(|r| !r.is_finished()));
        for _ in 0..2 {
            answer.send(Ok(())).unwrap();
        }
        first.await.unwrap().unwrap();
        for one in rest {
            one.await.unwrap().unwrap();
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    // Property: with no call, ClickHouse synced each insert, so there is nothing to wait for.
    #[tokio::test]
    async fn no_call_waits_for_nothing() {
        let disk = DiskSync::default();
        assert!(!disk.is_one_call());
        disk.sync(disk.since()).await.unwrap();
    }

    // Property: one file system shows the engine a free space between the two looks at the folder around its read; a
    // write between them says nothing; another size, or a free space far from both, is another disk. Source of truth: the
    // numbers by hand.
    #[test]
    fn two_disks_never_agree() {
        const FREE: u64 = 1 << 40;
        const SIZE: u64 = 2 << 40;
        let look = |before, engine, after| Look {
            before: (before, SIZE),
            engine,
            after: (after, SIZE),
        };
        let page = 4096;
        for (look, says) in [
            (look(FREE, (FREE, SIZE), FREE), Says::Same),
            (look(FREE, (FREE - page, SIZE), FREE - 2 * page), Says::Same),
            (look(FREE - 2 * page, (FREE - page, SIZE), FREE), Says::Same),
            (look(FREE, (FREE - page, SIZE), FREE), Says::Nothing),
            (look(FREE, (FREE, SIZE), FREE - MOVES - page), Says::Nothing),
            (look(FREE, (FREE - MOVES - page, SIZE), FREE), Says::Other),
            (look(FREE, (FREE + MOVES + page, SIZE), FREE), Says::Other),
            (look(FREE, (FREE, SIZE + page), FREE), Says::Other),
        ] {
            assert_eq!(look.says(), says, "{look:?}");
        }
    }
}
