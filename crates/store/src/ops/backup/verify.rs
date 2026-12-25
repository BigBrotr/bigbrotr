//! `bigbrotr backup verify` (docs/spec/deploy.md#backup-verify, docs/spec/cli.md#backup): under the job lock `backup`,
//! the partitions whose turn it is, one after the other: each restored with its chain of pieces into the scratch
//! database `<record>_verify`, counted, checked file by file and on a sample of ids and signatures, proven in
//! `backup_proof`, and dropped; then the PostgreSQL files of that backup loaded into the scratch schema
//! `bigbrotr_verify` and counted, and its config files looked up at the target. The space it takes is one partition,
//! never the whole backup, and a partition is restored only with that room above the history guard.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::future::{Future, pending};
use std::time::{Duration, Instant, SystemTime};

use bigbrotr_core::unix_ms;
use futures_util::SinkExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::manifest::{Manifest, Name, PostgresFile, TableEntry, started_ms};
use super::owner::Own;
use super::piece::{Bring, Brought, broken_part, still_there};
use super::proof::{PieceProof, Proofs};
use super::target::{Target, VERIFY_TRIES, failed, safe_segment};
use super::{Backups, Lock, refused};
use crate::Engine;
use crate::client::Client;
use crate::disk::{self, DiskFreeMin, PartitionSize, Volume};
use crate::governor::{self, Bulk};
use crate::migrations;
use crate::ops::bulk::{self, Ids};
use crate::ops::progress::Bar;
use crate::ops::scrub;
use crate::ops::stop::Stop;
use crate::ops::{Hooks, gigabytes, thousands};
use crate::pg::rows::backup_proof::{self, Outcome, Proof};
use crate::pg::rows::job::{self, Cycle};
use crate::{Error, Store, ch_error, interrupt, pg_error};

/// The rows of `events` whose id and signature a step computes again (start value, docs/spec/deploy.md#backup-verify).
pub const SAMPLE: u64 = 10_000;

/// The days in which a daily run proves every partition of the newest backup once (start value,
/// docs/spec/deploy.md#backup-verify): a run proves at least this part of them.
pub const CYCLE_DAYS: usize = 30;

/// The days after which a partition with no new passed proof is late (start value): a cycle, and three days for a run that
/// waits and for the turns that new partitions take. The lowest value of `[resources] backups`, so the backup that proved
/// it is there until then.
pub const LATE_DAYS: u32 = 33;
const DAY_MS: i64 = 86_400_000;

/// What `BackupLate` and `doctor` say when the oldest proof of the newest backup is late. The count is of the last run:
/// 0 when none was late then, or only a PostgreSQL file.
pub fn late(cycle: &Cycle, now_ms: i64) -> Option<String> {
    let days = now_ms.saturating_sub(cycle.oldest_ms) / DAY_MS;
    (days >= i64::from(LATE_DAYS)).then(|| match cycle.late {
        0 => format!(
            "a partition or a PostgreSQL file of the backup has had no passed proof for {days} days"
        ),
        1 => format!("1 partition of the backup has had no passed proof for {days} days"),
        n => format!(
            "{} partitions of the backup have had no passed proof for {LATE_DAYS} days, the first of them for {days}",
            thousands(n)
        ),
    })
}

/// The time in which a daily run starts the proof of partitions beyond its part (start value): those that are not
/// `proven_lately`.
pub const TIME: Duration = Duration::from_secs(3_600);

/// The PostgreSQL schema that a step loads the files into, in the database of the store.
pub const PG_SCRATCH: &str = "bigbrotr_verify";

/// What a target that does not answer, or no longer has the backup, leaves of a proof, and the way on (`Bring::left`).
const LEFT: &str = "it is not proven, and no backup chain is marked";
const FIX: &str =
    "bigbrotr backup list: it reads the target; when it answers, bigbrotr backup verify";

/// What the detail of a failed proof says when the partition of the record is damaged too.
const ON_THIS_HOST: &str =
    "the data disk of this host is damaged, this partition of the record is bad too";

/// The drop of the scratch database passes the engine's 50 GB limit: a restored month is larger
/// (docs/spec/data.md#drop-limits).
pub(crate) const NO_DROP_LIMIT: &str =
    "SETTINGS max_partition_size_to_drop = 0, max_table_size_to_drop = 0";

/// What a verify run needs besides the store and the target.
#[derive(Clone, Debug)]
pub struct Verify {
    /// `[resources] disk_free_min`: the history guard of the room check.
    pub disk_free_min: DiskFreeMin,
    pub lock_wait: Duration,
    /// The rows of `events` sampled per partition.
    pub sample: u64,
    /// `TIME`: a run with `Scope::Next` starts no partition beyond its part after it.
    pub time: Duration,
    /// The daily step of maintain, which the busy message of another command names.
    pub daily: bool,
}

/// Which partitions a run proves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Those of one day (docs/spec/deploy.md#backup-verify, step 2): their part, then those not `proven_lately`.
    Next,
    /// Every partition of the backup, one at a time, in that order.
    All,
}

/// `bigbrotr.backup.verify/1`: what one run proved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VerifyDoc {
    pub format: VerifyFormat,
    /// Every proof of this run passed, and the target holds every config file of the backup.
    pub ok: bool,
    /// Whether a person may stop the run, and what a stop leaves; what the run of one day does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<Stop>,
    /// The backup id.
    pub backup: String,
    /// The proof of each partition of this run.
    pub partitions: Vec<PartitionProof>,
    /// The partitions whose turn it was and that had no room on the disk.
    pub no_room: Vec<NoRoom>,
    /// The proof of each PostgreSQL file of this run.
    pub postgres: Vec<PostgresProof>,
    /// The config files that the manifest names and the target lacks, paths under the backup's folder: the record
    /// restores without them, the settings do not.
    pub config_missing: Vec<String>,
    /// Why the target did not take `PROOF.json`: this installation keeps the proofs of the run, and another machine
    /// does not see them. Null when it did.
    pub unwritten: Option<String>,
    /// The verify cycle after this run: its number, the partitions of the backup proven in it, and all of them.
    pub cycle: u32,
    /// The partitions of the backup that this cycle proved.
    pub cycle_done: u64,
    /// The partitions of the backup.
    pub cycle_total: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum VerifyFormat {
    #[serde(rename = "bigbrotr.backup.verify/1")]
    V1,
}

// docs/spec/deploy.md#proof-ways.
/// How a partition was proven. Both compare every file of the piece and of its chain with its checksum. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Way {
    /// Then the piece was restored, counted and checked.
    Restore,
    /// Nothing was restored: the same files passed a restore by the same engine.
    Read,
}

/// The proof of one partition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PartitionProof {
    pub table: String,
    /// The name of the partition.
    pub partition: String,
    /// The piece that the manifest names; `chain` pieces under it.
    pub piece: String,
    /// The number of pieces that the piece stands on.
    pub chain: u64,
    pub way: Way,
    /// The rows that the manifest names.
    pub rows: u64,
    /// The rows of the restored partition; null when the restore failed, and for a partition whose files were read alone.
    pub restored: Option<u64>,
    /// The bytes of the restored partition on the disk, as `system.parts` gives them; 0 with no restore.
    pub bytes: u64,
    /// The rows of `events` whose id and signature were computed again.
    pub sampled: u64,
    /// Every check passed.
    pub ok: bool,
    /// The failed step: `file`, `restore`, `count`, `checksum`, `id`, `signature`; with what it found, and what is wrong with
    /// the same partition of the record, when it is damaged too.
    pub detail: Option<String>,
}

/// A partition that a run did not restore: free space minus its bytes would be at or under the history guard.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoRoom {
    pub table: String,
    /// The name of the partition.
    pub partition: String,
    /// The bytes that its restore writes, those of the partition when its backup ran.
    pub bytes: u64,
}

/// The load of one PostgreSQL file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PostgresProof {
    pub table: String,
    /// The rows that the manifest names.
    pub rows: u64,
    /// The rows that the load gave; `null` when the file did not load.
    pub loaded: Option<u64>,
    /// The file was loaded and every check passed.
    pub ok: bool,
    /// The failed step: `blake3`, `load`, `count`.
    pub detail: Option<String>,
}

/// Why the proof of a partition did not start: nothing was restored. The text names no command; its caller does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wait {
    /// The governor gives bulk work no go-ahead.
    Governor(Bulk),
    /// Free space minus the partition would be at or under the history guard.
    Room {
        /// The bytes of the partition.
        needs: u64,
        /// Free space now, and the history guard.
        free: u64,
        guard: u64,
    },
}

impl fmt::Display for Wait {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Wait::Governor(bulk) => write!(
                f,
                "the governor gives bulk work no go-ahead (bulk = {})",
                bulk.as_str()
            ),
            Wait::Room { needs, free, guard } => write!(
                f,
                "needs {} above the history guard ({} free, history stops at {})",
                gigabytes(*needs),
                gigabytes(*free),
                gigabytes(*guard)
            ),
        }
    }
}

/// The end of a run: its document, or what it waits for with work left: every proof with `Scope::All`; else the first
/// one, or with no go-ahead one of its part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ended {
    Done(VerifyDoc),
    Waits { wait: Wait, done: VerifyDoc },
}

impl Ended {
    /// The command of the binary: a wait is exit 1, since nothing was proven by it.
    pub fn into_doc(self) -> Result<VerifyDoc, Error> {
        match self {
            Ended::Done(doc) => Ok(doc),
            Ended::Waits { wait, done } => Err(Error::BackupFailed {
                detail: format!(
                    "verify waits: {wait}; {} partitions proven by this run, nothing else was restored",
                    done.partitions.len()
                ),
                fix: "free space on the disk of the ClickHouse data, or start collect so the governor writes its row; \
                      then bigbrotr backup verify"
                    .to_owned(),
            }),
        }
    }
}

/// A point of a step; only the testkit names one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Point {
    /// After a partition is back in the scratch database and proven, before its sample and its drop.
    Restored,
    /// After the proof of partition `n` of the run, counted from 1, is written.
    Proven(usize),
}

/// The `stop` of `backup verify`, with what the run of one day does: each proof is a row of `backup_proof`, and `queues`
/// puts the partitions with none first, then the oldest proof.
pub fn stop(scope: Scope) -> Stop {
    Stop::safe(match scope {
        Scope::Next => {
            "it proves the partitions whose turn it is today, then those with no passed proof on a backup of the last 30 \
             days, for up to 1 h; the proofs done stay, and the next run goes on with the others"
        }
        Scope::All => {
            "the proofs of the partitions done stay; run again, it proves the others first"
        }
    })
}

/// One run on the backup `id` (the newest with `None`) at `target`.
pub async fn run(
    store: &Store,
    target: &Target,
    id: Option<&str>,
    scope: Scope,
    v: &Verify,
) -> Result<Ended, Error> {
    act(store, target, id, scope, v, Hooks::default(), pending()).await
}

/// `run` with the hooks of a test: an `Await` at a `Point` measures or stops a step in the middle. Verify has no
/// kill point.
pub async fn run_with(
    store: &Store,
    target: &Target,
    id: Option<&str>,
    scope: Scope,
    v: &Verify,
    hooks: Hooks<'_, Point>,
) -> Result<Ended, Error> {
    act(store, target, id, scope, v, hooks, pending()).await
}

/// `run_with` until `stop` ends: Ctrl-C in the binary. The partition in hand is then dropped, and what it left in the
/// scratch database goes with the next step (`Scratch::clean`).
pub async fn run_until(
    store: &Store,
    target: &Target,
    id: Option<&str>,
    scope: Scope,
    v: &Verify,
    hooks: Hooks<'_, Point>,
    stop: impl Future<Output = ()>,
) -> Result<Ended, Error> {
    act(store, target, id, scope, v, hooks, stop).await
}

async fn act(
    store: &Store,
    target: &Target,
    id: Option<&str>,
    scope: Scope,
    v: &Verify,
    mut hooks: Hooks<'_, Point>,
    stop: impl Future<Output = ()>,
) -> Result<Ended, Error> {
    let found = Backups::read(target).await?;
    let all = found.all.as_slice();
    let m = match id {
        Some(id) => found.named(id, target)?,
        None => all.last().ok_or_else(|| Error::BackupFailed {
            detail: "no complete backup at the target; nothing was restored".to_owned(),
            fix: "bigbrotr backup run makes one".to_owned(),
        })?,
    };
    let own = Own::read(store.postgres()).await?;
    refused(store, job::BACKUP_VERIFY, own.only(target).await).await?;
    // Before the lock and the scratch schema: the proof builds its tables from the files of this binary.
    refused(store, job::BACKUP_VERIFY, m.same_schema_files()).await?;
    let lock = Lock::take(
        store,
        v.lock_wait,
        job::BACKUP_VERIFY,
        v.daily,
        &m.id,
        m.tag.as_deref(),
    )
    .await?;
    let mut doc = VerifyDoc {
        format: VerifyFormat::V1,
        ok: true,
        stop: None,
        backup: m.id.clone(),
        partitions: Vec::new(),
        no_room: Vec::new(),
        postgres: Vec::new(),
        config_missing: Vec::new(),
        unwritten: None,
        cycle: 0,
        cycle_done: 0,
        cycle_total: 0,
    };
    let mut waits = None;
    // What is known of every backup at the target, with the proofs of this run, for the file beside the backup.
    let mut known = Proofs::read(target, &found.folders(), unix_ms(SystemTime::now())).await?;
    let work = async {
        // Under the lock (`Target::write_collection`). A failed write proves nothing about a chain: no proof row, no
        // mark.
        target.write_collection(store.clickhouse()).await?;
        let scratch = Scratch::clean(store, lock.pg()).await?;
        let started = Instant::now();
        let mut wait = None;
        let before = proofs(lock.pg()).await?;
        let engine = engine(store.clickhouse(), m).await?;
        // With those that a target took no file for, when they were made.
        for row in before.values() {
            let row = PieceProof {
                piece: row.piece.clone(),
                at_ms: unix_ms(row.at),
                ok: row.ok,
                detail: row.detail.clone(),
            };
            known.add(row, unix_ms(SystemTime::now()));
        }
        'queues: for (queue, least) in queues(&m.tables, &before, scope) {
            let mut proven = 0;
            let again = longest_ago(queue.iter().take(least).copied(), &before);
            for e in queue {
                let last = before.get(&(e.table.clone(), e.partition.clone()));
                let restored = restored(m, e, &engine);
                // `--all` restores each one, or names it as one with no room.
                let came_back = scope == Scope::Next
                    && last.is_some_and(|p| p.restored.as_ref() == Some(&restored));
                let waits =
                    last.is_some_and(|p| proven_lately(p, (all, m), unix_ms(SystemTime::now())));
                if proven >= least && (started.elapsed() >= v.time || waits) {
                    break;
                }
                let bulk = governor::go_ahead(store, v.disk_free_min).await;
                if bulk != Bulk::MayStart {
                    // Its part is done without the others.
                    if proven < least {
                        wait = Some(Wait::Governor(bulk));
                        break 'queues;
                    }
                    break;
                }
                let mut way = match came_back && again != Some(e) {
                    true => Way::Read,
                    false => Way::Restore,
                };
                if way == Way::Restore
                    && let Some(room) = space(store, e.bytes, v.disk_free_min).await?
                {
                    if came_back {
                        way = Way::Read;
                    } else {
                        doc.no_room.push(NoRoom {
                            table: e.table.clone(),
                            partition: e.partition.clone(),
                            bytes: e.bytes,
                        });
                        wait.get_or_insert(room);
                        continue;
                    }
                }
                let mut proof = scratch
                    .prove(store, target, m, (e, way), v.sample, &mut hooks)
                    .await?;
                let mut record_bad = false;
                if let Some(detail) = &mut proof.detail
                    && let Some(what) = scratch.in_the_record(store, e).await
                {
                    record_bad = true;
                    let _ = write!(detail, "; {ON_THIS_HOST}: {what}");
                }
                let cycle_now = next_cycle(lock.pg(), m).await?;
                let row = Proof {
                    tbl: e.table.clone(),
                    partition: e.partition.clone(),
                    backup: m.id.clone(),
                    piece: e.piece.clone(),
                    cycle: i32::try_from(cycle_now).unwrap_or(i32::MAX),
                    proven_at: SystemTime::now(),
                    result: if proof.ok { Outcome::Ok } else { Outcome::Fail },
                    detail: proof.detail.clone(),
                    record_bad,
                    of_an_older: last.is_some_and(|p| passed_on_newer(p, (all, m))),
                    restored: (way == Way::Restore).then_some(restored),
                };
                backup_proof::put(lock.pg(), &row).await?;
                known.add(beside(&row), unix_ms(SystemTime::now()));
                // The row stands, so a target that takes no file now does not end the proofs of the others.
                doc.unwritten = write(&own, &known, target, m).await?;
                doc.ok &= proof.ok;
                doc.partitions.push(proof);
                proven += 1;
                hooks
                    .reached(|p| *p == Point::Proven(doc.partitions.len()))
                    .await;
            }
        }
        waits = wait.as_ref().map(|wait| waits_for(wait, &doc.no_room));
        // A partition with no room holds back no other one, and the document names it.
        if matches!(wait, Some(Wait::Room { .. }))
            && scope == Scope::Next
            && !doc.partitions.is_empty()
        {
            wait = None;
        }
        if wait.is_some() {
            cycle(lock.pg(), m, &mut doc).await?;
            return Ok(wait);
        }
        doc.postgres = postgres(lock.pg(), target, (all, m), &before, &mut known).await?;
        doc.unwritten = write(&own, &known, target, m).await?;
        for rel in &m.config {
            if target
                .get(&format!("backups/{}/{rel}", m.id))
                .await?
                .is_none()
            {
                doc.config_missing.push(rel.clone());
            }
        }
        if !doc.config_missing.is_empty() {
            still_there(target, m, (LEFT, FIX)).await?;
        }
        doc.ok &= doc.postgres.iter().all(|p| p.ok)
            && doc.config_missing.is_empty()
            && doc.unwritten.is_none();
        cycle(lock.pg(), m, &mut doc).await?;
        Ok(None)
    };
    let result = interrupt::until(stop, Box::pin(work)).await;
    let result = result.unwrap_or_else(|| Err(stopped(&doc)));
    let ended = lock
        .end(result.as_ref().err(), waits.as_deref(), None, all)
        .await;
    let wait = result?;
    ended?;
    Ok(match wait {
        Some(wait) => Ended::Waits { wait, done: doc },
        None => Ended::Done(doc),
    })
}

/// Writes `known` beside the backup `m`; what the target said when it took no file. A target that another installation took
/// over since the run began gets nothing more: its owner proves its own backups, and removed those that it does not keep.
async fn write(
    own: &Own,
    known: &Proofs,
    target: &Target,
    m: &Manifest,
) -> Result<Option<String>, Error> {
    own.still(target).await?;
    Ok(known.write(target, m).await.err().map(|e| e.to_string()))
}

/// What `status backup` says of a run that left a partition whose turn it was: the first one with no room and how many
/// more, or the governor.
fn waits_for(wait: &Wait, no_room: &[NoRoom]) -> String {
    match (wait, no_room) {
        (Wait::Room { .. }, [first, more @ ..]) => {
            let more = match more.len() {
                0 => String::new(),
                n => format!(" (and {n} more with no room)"),
            };
            format!("{}/{} {wait}{more}", first.table, first.partition)
        }
        _ => wait.to_string(),
    }
}

/// What a stopped run had written: the proofs of its partitions.
fn stopped(doc: &VerifyDoc) -> Error {
    Error::Interrupted {
        done: format!(
            "backup verify stopped: this run proved {} partition{} of backup {}, and the proofs stay; the scratch copy \
             of the partition in hand goes with the next verify",
            doc.partitions.len(),
            if doc.partitions.len() == 1 { "" } else { "s" },
            doc.backup
        ),
        fix: "run it again".to_owned(),
    }
}

/// The last proof of a partition of a record table, or of a PostgreSQL file: its piece, its time and its cycle. A time
/// later than now is of a clock that was ahead, and reads as the oldest: its partition would else wait until that date.
struct LastProof {
    piece: String,
    at: SystemTime,
    cycle: i32,
    ok: bool,
    /// The step that failed.
    detail: Option<String>,
    /// The newest backup on which a proof passed.
    passed: Option<String>,
    /// What the last restore that passed brought back (`restored`), and when.
    restored: Option<String>,
    restored_at: Option<SystemTime>,
}

type LastProofs = BTreeMap<Name, LastProof>;

async fn proofs(pg: &tokio_postgres::Client) -> Result<LastProofs, Error> {
    let rows = pg
        .query(
            "SELECT tbl, partition, piece, CASE WHEN proven_at <= now() THEN proven_at ELSE to_timestamp(0) END, cycle, \
               result = 'ok', detail, ok_backup, restored, restored_at FROM backup_proof",
            &[],
        )
        .await
        .map_err(pg_error("read backup_proof"))?;
    Ok(rows
        .iter()
        .map(|r| {
            (
                (r.get(0), r.get(1)),
                LastProof {
                    piece: r.get(2),
                    at: r.get(3),
                    cycle: r.get(4),
                    ok: r.get(5),
                    detail: r.get(6),
                    passed: r.get(7),
                    restored: r.get(8),
                    restored_at: r.get(9),
                },
            )
        })
        .collect())
}

/// The last proof `p` of a partition passed, on the backup `m` of `all` or on one of the last cycle: the partition waits for
/// its turn, since each proof downloads it whole. An older one is of a time with no proofs or no backups: its turn alone
/// would leave it late for up to a cycle more.
fn proven_lately(p: &LastProof, (all, m): (&[Manifest], &Manifest), now_ms: i64) -> bool {
    let cycle_ms = i64::try_from(CYCLE_DAYS).unwrap_or(i64::MAX) * DAY_MS;
    let passed = p.passed.as_deref();
    p.ok && (passed == Some(m.id.as_str())
        || passed_on_newer(p, (all, m))
        || passed
            .and_then(|id| made_ms(all, id, now_ms))
            .is_some_and(|at| now_ms.saturating_sub(at) < cycle_ms))
}

/// When the backup `id` was made, at the latest: it was made before each later one of `all`, the complete ones, newest last,
/// and before now, so the earliest of those times and its own stands. A clock that was ahead then makes nothing younger,
/// neither before its date nor after it. `None` for one that is not there and has a time later than now.
fn made_ms(all: &[Manifest], id: &str, now_ms: i64) -> Option<i64> {
    match all.iter().position(|m| m.id == id) {
        Some(at) => {
            let times = all[at..].iter().filter_map(Manifest::started_ms);
            times.chain([now_ms]).min()
        }
        None => started_ms(id).filter(|at| *at <= now_ms),
    }
}

/// The newest backup on which a proof of the partition passed is newer than `m`. `all`: the complete ones, newest last; one
/// that is not there any more is older than all of them.
fn passed_on_newer(p: &LastProof, (all, m): (&[Manifest], &Manifest)) -> bool {
    let passed = p.passed.as_deref();
    let mut newer = all.iter().rev().take_while(|other| other.id != m.id);
    newer.any(|other| passed == Some(other.id.as_str()))
}

/// The partitions `tables` of a backup in the order in which a run proves them, each queue with the number that it
/// proves at least (docs/spec/deploy.md#backup-verify, step 2). First those whose last proof failed and that got a new piece since: a
/// queue of its own, so a partition that fails each day takes no turn from the others. Then the others, those with no
/// proof first, the newest piece first, and then the oldest proof. `Scope::All` proves each one.
fn queues<'a>(
    tables: &'a [TableEntry],
    proofs: &LastProofs,
    scope: Scope,
) -> [(Vec<&'a TableEntry>, usize); 2] {
    let last = |e: &TableEntry| proofs.get(&(e.table.clone(), e.partition.clone()));
    let mut entries: Vec<&TableEntry> = tables.iter().collect();
    // A piece path ends in the id of the backup that wrote it; ids sort as times.
    let written = |e: &TableEntry| e.piece.rsplit('/').next().unwrap_or_default().to_owned();
    entries.sort_by(|a, b| {
        (written(b), &b.table, &b.partition).cmp(&(written(a), &a.table, &a.partition))
    });
    entries.sort_by_key(|e| last(e).map(|p| p.at));
    let (again, others): (Vec<&TableEntry>, Vec<&TableEntry>) = entries
        .into_iter()
        .partition(|e| last(e).is_some_and(|p| !p.ok && p.piece != e.piece));
    match scope {
        Scope::Next => {
            let part = others.len().div_ceil(CYCLE_DAYS);
            [(again, 1), (others, part)]
        }
        Scope::All => {
            let all = (again.len(), others.len());
            [(again, all.0), (others, all.1)]
        }
    }
}

/// The partition of `part`, the ones of a day, whose last restore is the oldest: it is restored again though its files and
/// the engine are the same, so each day restores one, and no change that `engine` does not see stays unseen.
fn longest_ago<'a>(
    part: impl Iterator<Item = &'a TableEntry>,
    proofs: &LastProofs,
) -> Option<&'a TableEntry> {
    part.min_by_key(|e| {
        let last = proofs.get(&(e.table.clone(), e.partition.clone()));
        last.and_then(|p| p.restored_at)
    })
}

/// What a restore of the backup `m` depends on besides the files of a piece: the version of ClickHouse, the settings that
/// its configuration gives every table, and the schema files that made the tables.
async fn engine(ch: &Client, m: &Manifest) -> Result<String, Error> {
    let of: Vec<String> = ch
        .query(
            "SELECT version() UNION ALL SELECT concat(name, ' ', value) FROM system.merge_tree_settings WHERE changed",
        )
        .fetch_all()
        .await
        .map_err(ch_error("read the settings of ClickHouse"))?;
    let mut of = [of, m.schema_files.clickhouse.clone()].concat();
    // The two parts of a `UNION ALL` come in any order.
    of.sort();
    Ok(of.join("\n"))
}

/// What a restore of `e` by the engine `engine` brings back: BLAKE3, hex, of both. The list `.backup` of the piece has the
/// checksum of every file, those of its chain included, so its hash names them all.
fn restored(m: &Manifest, e: &TableEntry, engine: &str) -> String {
    let list = m.files.get(&e.piece).map_or("", |f| f.list.as_str());
    blake3::hash(format!("{}\n{list}\n{engine}", e.piece).as_bytes())
        .to_hex()
        .to_string()
}

/// The cycle a new proof belongs to: the newest cycle of the proofs, or the next one once every partition of the
/// backup has a proof of it.
async fn next_cycle(pg: &tokio_postgres::Client, m: &Manifest) -> Result<u32, Error> {
    let now = cycle_of(pg, std::slice::from_ref(m)).await?;
    Ok(now.map_or(1, |now| {
        if now.done >= now.total && now.done > 0 {
            now.cycle + 1
        } else {
            now.cycle.max(1)
        }
    }))
}

/// The newest backup on which each partition and PostgreSQL file passed a proof.
pub(super) async fn passed(pg: &tokio_postgres::Client) -> Result<BTreeMap<Name, String>, Error> {
    let proofs = proofs(pg).await?.into_iter();
    Ok(proofs
        .filter_map(|(name, p)| Some((name, p.passed?)))
        .collect())
}

/// What the proofs say of the newest backup of `all`, the complete ones, newest last; `None` with none.
pub(crate) async fn cycle_of(
    pg: &tokio_postgres::Client,
    all: &[Manifest],
) -> Result<Option<Cycle>, Error> {
    Ok(standing(
        all,
        &proofs(pg).await?,
        unix_ms(SystemTime::now()),
    ))
}

/// `cycle_of` on `proofs`. The cycle is the newest one of the proofs of record partitions (0 with none), and `done` the
/// partitions with a passed proof of it, whichever backup it proved: a partition that changes each day would else hold
/// the cycle open for ever. A failed partition holds it open until a new base of it passes. A proof on a backup with an
/// earlier time than each one of `all` counts for none: it can be of another target.
fn standing(all: &[Manifest], proofs: &LastProofs, now_ms: i64) -> Option<Cycle> {
    let (m, oldest) = (all.last()?, all.iter().map(|m| m.id.as_str()).min()?);
    let mut named_since = BTreeMap::new();
    for m in all {
        let made = made_ms(all, &m.id, now_ms);
        for (name, _) in m.pieces() {
            named_since.entry(name).or_insert(made);
        }
    }
    let current = proofs.values().map(|p| p.cycle).max().unwrap_or(0);
    let (mut done, mut unproven, mut late) = (0, 0, 0);
    let mut oldest_ms = i64::MAX;
    for (name, _) in m.pieces() {
        let proof = proofs.get(&name);
        let passed = proof
            .and_then(|p| p.passed.as_deref())
            .filter(|id| *id >= oldest)
            .and_then(|id| made_ms(all, id, now_ms));
        let failed = proof.filter(|p| !p.ok).map(|p| unix_ms(p.at));
        let since = passed.or(named_since[&name].max(failed)).unwrap_or(now_ms);
        oldest_ms = oldest_ms.min(since);
        if !name.0.starts_with("pg:") {
            late += u64::from(now_ms.saturating_sub(since) / DAY_MS >= i64::from(LATE_DAYS));
            done += u64::from(proof.is_some_and(|p| p.cycle == current && p.ok));
            unproven += u64::from(passed.is_none());
        }
    }
    Some(Cycle {
        cycle: u32::try_from(current).unwrap_or(0),
        done,
        total: u64::try_from(m.tables.len()).unwrap_or(u64::MAX),
        unproven,
        oldest_ms,
        late,
    })
}

async fn cycle(
    pg: &tokio_postgres::Client,
    m: &Manifest,
    doc: &mut VerifyDoc,
) -> Result<(), Error> {
    if let Some(now) = cycle_of(pg, std::slice::from_ref(m)).await? {
        (doc.cycle, doc.cycle_done, doc.cycle_total) = (now.cycle, now.done, now.total);
    }
    Ok(())
}

/// The room of a restore of `needs` bytes on the disk of the record now (docs/spec/deploy.md#backup-verify, step 4):
/// free space minus `needs` above the history guard of `min`. `None`: the restore may start.
async fn space(store: &Store, needs: u64, min: DiskFreeMin) -> Result<Option<Wait>, Error> {
    let volume = disk::volume(store).await?;
    Ok(room_on(volume, &disk::partitions(store).await?, needs, min))
}

/// `space` on the numbers that the engine gives: the volume, and the partitions that `"auto"` reads.
fn room_on(volume: Volume, parts: &[PartitionSize], needs: u64, min: DiskFreeMin) -> Option<Wait> {
    fits(
        volume.free,
        needs,
        disk::thresholds(min.value(volume, parts)).history,
    )
}

/// The room check on its numbers: a partition of `needs` bytes fits when the free space after it stays above `guard`.
fn fits(free: u64, needs: u64, guard: u64) -> Option<Wait> {
    (free.saturating_sub(needs) <= guard).then_some(Wait::Room { needs, free, guard })
}

/// The scratch database of this record, `<record>_verify`, the client in it, and the bulk ids of the record: of each
/// `RESTORE`, `CHECK TABLE` and scrub read of a step.
struct Scratch {
    database: String,
    ch: Client,
    ids: Ids,
}

impl Scratch {
    /// docs/spec/deploy.md#backup-verify, step 1: drops what an interrupted step left, in both engines, then creates
    /// the database again, since `RESTORE ... AS` needs it.
    async fn clean(store: &Store, pg: &tokio_postgres::Client) -> Result<Scratch, Error> {
        let ch = store.clickhouse();
        let record: String = ch
            .query("SELECT currentDatabase()")
            .fetch_one()
            .await
            .map_err(ch_error("read the name of the database"))?;
        if !safe_segment(&record) {
            return Err(failed(format!(
                "the database {record:?} has a name no scratch database can take; nothing was restored"
            )));
        }
        let database = format!("{record}_verify");
        for sql in [
            format!("DROP DATABASE IF EXISTS `{database}` SYNC {NO_DROP_LIMIT}"),
            format!("CREATE DATABASE `{database}`"),
        ] {
            ch.query(&sql)
                .execute()
                .await
                .map_err(ch_error(format!("clean the scratch database {database}")))?;
        }
        pg.batch_execute(&format!("DROP SCHEMA IF EXISTS {PG_SCRATCH} CASCADE"))
            .await
            .map_err(pg_error("drop the scratch schema"))?;
        Ok(Scratch {
            ch: ch.clone().with_database(&database),
            database,
            ids: Ids::new(&record),
        })
    }

    /// Brings `e` back into the scratch database and proves it (`Bring::prove`), then the sample of `events`; then the
    /// table is dropped. By `Way::Read` it reads the files alone.
    async fn prove(
        &self,
        store: &Store,
        target: &Target,
        m: &Manifest,
        (e, way): (&TableEntry, Way),
        sample: u64,
        hooks: &mut Hooks<'_, Point>,
    ) -> Result<PartitionProof, Error> {
        let bring = Bring {
            ch: store.clickhouse(),
            ids: &self.ids,
            kind: "verify",
            target,
            m,
            tries: VERIFY_TRIES,
            left: LEFT,
            fix: FIX,
        };
        let mut proof = PartitionProof {
            table: e.table.clone(),
            partition: e.partition.clone(),
            piece: e.piece.clone(),
            chain: u64::try_from(e.chain.len()).unwrap_or(u64::MAX),
            way,
            rows: e.rows,
            restored: None,
            bytes: 0,
            sampled: 0,
            ok: false,
            detail: None,
        };
        if way == Way::Read {
            proof.detail = bring.files(e).await?;
            proof.ok = proof.detail.is_none();
            return Ok(proof);
        }
        let brought = bring.prove(e, &self.database, &e.table, true).await;
        if !matches!(&brought, Ok(Brought { rows: Some(_), .. })) && safe_segment(&e.table) {
            self.drop_table(&e.table).await?;
        }
        Brought {
            rows: proof.restored,
            bad: proof.detail,
        } = brought?;
        if proof.restored.is_none() {
            return Ok(proof);
        }
        hooks.reached(|&at| at == Point::Restored).await;
        proof.bytes = store
            .clickhouse()
            .query("SELECT sum(bytes_on_disk) FROM system.parts WHERE database = ? AND active")
            .bind(&self.database)
            .fetch_one()
            .await
            .map_err(ch_error(format!(
                "read the restored partition {}/{}",
                e.table, e.partition
            )))?;
        if proof.detail.is_none() && e.table == "events" {
            let checked = scrub::check_in(
                &bulk::limited(&self.ch),
                &self.ids,
                Some(sample),
                None::<Bar<std::io::Sink>>,
            )
            .await?;
            proof.sampled = checked.checked;
            proof.detail = if checked.bad_id > 0 {
                Some(format!(
                    "id: {} of {} sampled rows",
                    checked.bad_id, checked.checked
                ))
            } else if checked.bad_sig > 0 {
                Some(format!(
                    "signature: {} of {} sampled rows",
                    checked.bad_sig, checked.checked
                ))
            } else {
                None
            };
        }
        proof.ok = proof.detail.is_none();
        self.drop_table(&e.table).await?;
        Ok(proof)
    }

    /// What is wrong with the partition of `e` in the record itself, after its proof failed: a copy of a damaged part is
    /// damaged from the start, and so is each new one. `None` also when the check did not run to its end: the proof says
    /// what it found all the same.
    async fn in_the_record(&self, store: &Store, e: &TableEntry) -> Option<String> {
        let table = format!("`{}`", e.table);
        let of = (&self.ids, "verify");
        match broken_part(store.clickhouse(), of, &table, &e.partition).await {
            Ok(bad) => bad,
            Err(error) => {
                tracing::warn!(table = e.table, partition = e.partition, %error, "the partition of the record was not checked");
                None
            }
        }
    }

    async fn drop_table(&self, table: &str) -> Result<(), Error> {
        self.ch
            .query(&format!(
                "DROP TABLE IF EXISTS `{table}` SYNC {NO_DROP_LIMIT}"
            ))
            .execute()
            .await
            .map_err(ch_error(format!("drop the scratch table {table}")))
    }
}

/// docs/spec/deploy.md#backup-verify, step 3: the PostgreSQL files of `m`, each checked by its BLAKE3, loaded into the
/// scratch schema made by the migrations of the backup's schema version, and counted, in one transaction that ends
/// with a rollback: nothing of it stays. A failed file gets a failed proof `pg:<table>`; a passed one clears its mark.
async fn postgres(
    pg: &tokio_postgres::Client,
    target: &Target,
    (all, m): (&[Manifest], &Manifest),
    before: &LastProofs,
    known: &mut Proofs,
) -> Result<Vec<PostgresProof>, Error> {
    pg.batch_execute("BEGIN")
        .await
        .map_err(pg_error("begin the PostgreSQL proof"))?;
    let loaded = async {
        let live = scratch_schema(pg, m.schema.postgres, PG_SCRATCH).await?;
        copy_files(pg, target, m, &live).await
    }
    .await;
    let _ = pg.batch_execute("ROLLBACK").await;
    let loaded = loaded?;
    if loaded.iter().any(|(_, failed)| failed.is_some()) {
        still_there(target, m, (LEFT, FIX)).await?;
    }
    let mut out = Vec::new();
    for (f, (loaded, detail)) in m.postgres.iter().zip(loaded) {
        let ok = detail.is_none();
        let name = (format!("pg:{}", f.table), String::new());
        let of_an_older = before
            .get(&name)
            .is_some_and(|p| passed_on_newer(p, (all, m)));
        let row = Proof {
            tbl: name.0,
            partition: name.1,
            backup: m.id.clone(),
            piece: m.path_of(f),
            cycle: 0,
            proven_at: SystemTime::now(),
            result: if ok { Outcome::Ok } else { Outcome::Fail },
            detail: detail.clone(),
            record_bad: false,
            of_an_older,
            restored: None,
        };
        backup_proof::put(pg, &row).await?;
        known.add(beside(&row), unix_ms(SystemTime::now()));
        out.push(PostgresProof {
            table: f.table.clone(),
            rows: f.rows,
            loaded,
            ok,
            detail,
        });
    }
    Ok(out)
}

/// The proof `row` as `PROOF.json` holds it.
fn beside(row: &Proof) -> PieceProof {
    PieceProof {
        piece: row.piece.clone(),
        at_ms: unix_ms(row.proven_at),
        ok: row.result == Outcome::Ok,
        detail: row.detail.clone(),
    }
}

/// Inside an open transaction: the schema `schema` made by the PostgreSQL migrations up to `version`, and the
/// search path set to it for the rest of the transaction. Returns the schema of the store, whose tables give the form
/// of a table that no migration makes (the ledger).
async fn scratch_schema(
    pg: &tokio_postgres::Client,
    version: u32,
    schema: &str,
) -> Result<String, Error> {
    let at = || pg_error("make the scratch schema");
    let live: String = pg
        .query_one("SELECT current_schema()::text", &[])
        .await
        .map_err(at())?
        .get(0);
    pg.batch_execute(&format!(
        "CREATE SCHEMA {schema}; SET LOCAL search_path TO {schema}"
    ))
    .await
    .map_err(at())?;
    for mig in migrations::list(Engine::Postgres)
        .iter()
        .filter(|mig| mig.version <= version)
    {
        pg.batch_execute(mig.parts().0).await.map_err(at())?;
    }
    // The fence of `batch` takes the schema lock of the live database, so beside a `migrate` it would refuse the copy,
    // and before one it would hold that `migrate` off until the proof ends. Every other trigger acts on the copy as it
    // acts on the rows of a restore.
    pg.batch_execute("ALTER TABLE batch DISABLE TRIGGER batch_fence")
        .await
        .map_err(at())?;
    Ok(live)
}

/// Inside an open transaction, into the tables of the search path: every table of the files of `m` emptied in one
/// `TRUNCATE` (the rows that a migration seeds go; one statement, since a table that a foreign key names cannot be
/// emptied alone), then each file loaded (`load`), the referenced tables first. A table that the search path lacks is
/// made `LIKE <like>.<table>`. Per file, in the order of `m`: the rows loaded and the failed step (`blake3`, `load`,
/// `count`). A file that does not load leaves the others: a savepoint per file.
pub(crate) async fn copy_files(
    pg: &tokio_postgres::Client,
    target: &Target,
    m: &Manifest,
    like: &str,
) -> Result<Vec<(Option<u64>, Option<String>)>, Error> {
    let at = || pg_error("load the PostgreSQL files");
    let files = &m.postgres;
    if let Some(bad) = files.iter().find(|f| !safe_segment(&f.table)) {
        return Err(failed(format!(
            "the PostgreSQL table {:?} of the manifest has a name no load can take",
            bad.table
        )));
    }
    let mut tables = Vec::new();
    for f in files {
        pg.batch_execute(&format!(
            "CREATE TABLE IF NOT EXISTS \"{t}\" (LIKE {like}.\"{t}\")",
            t = f.table
        ))
        .await
        .map_err(at())?;
        tables.push(format!("\"{}\"", f.table));
    }
    if !tables.is_empty() {
        pg.batch_execute(&format!("TRUNCATE {}", tables.join(", ")))
            .await
            .map_err(at())?;
    }
    let mut out: Vec<(Option<u64>, Option<String>)> = vec![(None, None); files.len()];
    for i in referenced_first(pg, files).await? {
        let f = &files[i];
        pg.batch_execute("SAVEPOINT f").await.map_err(at())?;
        let loaded = load(pg, target, f, &m.path_of(f)).await?;
        let end = match loaded {
            Ok(_) => "RELEASE SAVEPOINT f",
            Err(_) => "ROLLBACK TO SAVEPOINT f",
        };
        pg.batch_execute(end).await.map_err(at())?;
        out[i] = match loaded {
            Ok(rows) => (
                Some(rows),
                (rows != f.rows).then(|| {
                    format!(
                        "count: {} rows loaded, the manifest names {}",
                        thousands(rows),
                        thousands(f.rows)
                    )
                }),
            ),
            Err(why) => (None, Some(why)),
        };
    }
    Ok(out)
}

/// Loads the file `f`, which is at `path` of the target, with one `COPY`, one part of it in memory at a time: the rows,
/// or the failed step. All of it is read before its BLAKE3 is known, and that one is the cause when it is wrong: damaged
/// bytes can fail the load too.
async fn load(
    pg: &tokio_postgres::Client,
    target: &Target,
    f: &PostgresFile,
    path: &str,
) -> Result<Result<u64, String>, Error> {
    // The message of the server: a foreign key names the table that failed before.
    let why = |e: tokio_postgres::Error| {
        let said = e.as_db_error().map(|d| d.message().to_owned());
        format!("load: {}", said.unwrap_or_else(|| e.to_string()))
    };
    let copy = format!("COPY \"{}\" FROM STDIN", f.table);
    let mut sink = match pg.copy_in::<_, bytes::Bytes>(&copy).await {
        Ok(sink) => Box::pin(sink),
        Err(e) => return Ok(Err(why(e))),
    };
    let mut hash = blake3::Hasher::new();
    let mut failed = None;
    for part in f.parts_at(path) {
        let Some(packed) = target.get(&part).await? else {
            return Ok(Err(format!("blake3: {part} is missing at the target")));
        };
        hash.update(&packed);
        if failed.is_none() {
            failed = match zstd::decode_all(packed.as_slice()) {
                Ok(raw) => sink.send(raw.into()).await.err().map(why),
                Err(e) => Some(format!("load: {} does not decompress: {e}", f.file)),
            };
        }
    }
    if hash.finalize().to_hex().as_str() != f.blake3 {
        return Ok(Err(format!("blake3: {} differs from the manifest", f.file)));
    }
    match failed {
        Some(failed) => Ok(Err(failed)),
        None => Ok(sink.as_mut().finish().await.map_err(why)),
    }
}

/// The places in `files` in an order where each table comes after the tables its foreign keys name: a `COPY` checks
/// its foreign keys at its end. A cycle of foreign keys keeps the order of the files for its tables.
async fn referenced_first(
    pg: &tokio_postgres::Client,
    files: &[PostgresFile],
) -> Result<Vec<usize>, Error> {
    let edges: Vec<(String, String)> = pg
        .query(
            "SELECT c.relname::text, r.relname::text FROM pg_constraint k \
             JOIN pg_class c ON c.oid = k.conrelid JOIN pg_class r ON r.oid = k.confrelid \
             WHERE k.contype = 'f' AND c.relnamespace = current_schema()::regnamespace",
            &[],
        )
        .await
        .map_err(pg_error("read the foreign keys"))?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let mut left: Vec<usize> = (0..files.len()).collect();
    let mut order = Vec::with_capacity(files.len());
    while !left.is_empty() {
        let waits = |i: usize, left: &[usize]| {
            edges.iter().any(|(from, to)| {
                from == &files[i].table && to != from && left.iter().any(|&j| files[j].table == *to)
            })
        };
        let ready = left.iter().position(|&i| !waits(i, &left)).unwrap_or(0);
        order.push(left.remove(ready));
    }
    Ok(order)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::{Duration, SystemTime};

    use super::super::manifest::started_ms;
    use super::super::manifest::tests::manifest;
    use super::{
        CYCLE_DAYS, LastProof, PG_SCRATCH, Scope, TableEntry, Wait, fits, late, proven_lately,
        queues, room_on, scratch_schema, standing,
    };
    use crate::disk::{DiskFreeMin, PartitionSize, Volume};
    use crate::pg::rows::job::Cycle;
    use crate::testkit::TempDb;

    // Property (docs/spec/deploy.md#upgrade): in the scratch schema of the PostgreSQL proof only the trigger
    // `batch_fence` is off. Every other trigger of the schema is on and acts on the copy alone: a row in the copy of
    // `wanted` is counted in the copy of `wanted_count`, never in the live one, which the governor reads. Source of
    // truth: `pg_trigger` of the live schema of the same database, which `migrate` made, less that one name; the counts
    // read by SQL.
    #[tokio::test]
    async fn only_the_fence_is_off_in_the_scratch_schema() {
        let db = TempDb::new().await;
        let pg = db.postgres();
        let triggers = async |schema: &str| -> Vec<(String, bool)> {
            pg.query(
                "SELECT c.relname || '.' || t.tgname, t.tgenabled <> 'D' FROM pg_trigger t \
                 JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND NOT t.tgisinternal ORDER BY 1",
                &[&schema],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect()
        };
        pg.batch_execute("BEGIN").await.unwrap();
        let live = scratch_schema(pg, u32::MAX, PG_SCRATCH).await.unwrap();
        let mut want = triggers(&live).await;
        assert!(want.iter().all(|(_, on)| *on), "{want:?}");
        let fence = want
            .iter_mut()
            .find(|(name, _)| name == "batch.batch_fence")
            .unwrap();
        fence.1 = false;
        assert!(
            want.iter()
                .any(|(name, on)| *on && name == "wanted.wanted_added")
        );
        assert_eq!(triggers(PG_SCRATCH).await, want);
        pg.batch_execute(
            "ALTER TABLE wanted DROP CONSTRAINT wanted_relay_fkey; \
             INSERT INTO wanted (id, relay, at) VALUES ('\\x01', 7, now())",
        )
        .await
        .unwrap();
        for (schema, counted) in [(PG_SCRATCH, 1), (live.as_str(), 0)] {
            let sql = format!("SELECT count(*) FROM {schema}.wanted_count");
            let rows: i64 = pg.query_one(&sql, &[]).await.unwrap().get(0);
            assert_eq!(rows, counted, "{schema}");
        }
        pg.batch_execute("ROLLBACK").await.unwrap();
    }

    // Property (docs/spec/deploy.md#backup-verify, step 2): with 200 partitions, a day that proves no more than its part
    // proves each partition once in 30 days, whatever changes: 10 of them get a new piece each day, a new month comes
    // each 30 days, and one fails its proof each day, on a new base each day, which takes no turn from the others and is
    // proven again each day. Source of truth: the 30 days of the specification, and the days counted here over 200 days.
    #[test]
    fn a_turn_within_the_cycle() {
        let entry = |n: usize, day: usize| TableEntry {
            table: "events".to_owned(),
            partition: format!("{n:03}"),
            rows: 0,
            bytes: 0,
            content: String::new(),
            compacted_ms: None,
            piece: format!("pieces/events/{n:03}/{day:03}"),
            chain: Vec::new(),
        };
        const BAD: usize = 17;
        let mut tables: Vec<TableEntry> = (0..200).map(|n| entry(n, 0)).collect();
        let mut proofs = BTreeMap::new();
        let mut last = vec![0; tables.len()];
        for day in 1..=200 {
            for i in 0..10 {
                let n = (day * 7 + i * 13) % tables.len();
                tables[n] = entry(n, day);
            }
            tables[BAD] = entry(BAD, day);
            if day % CYCLE_DAYS == 0 {
                tables.push(entry(tables.len(), day));
                last.push(day);
            }
            let mut turns = 0;
            for (queue, least) in queues(&tables, &proofs, Scope::Next) {
                for e in queue.into_iter().take(least) {
                    turns += 1;
                    let n: usize = e.partition.parse().unwrap();
                    last[n] = day;
                    let seconds = u64::try_from(day * 1_000 + turns).unwrap();
                    let proof = LastProof {
                        piece: e.piece.clone(),
                        at: SystemTime::UNIX_EPOCH + Duration::from_secs(seconds),
                        cycle: 1,
                        ok: n != BAD,
                        detail: None,
                        passed: None,
                        restored: None,
                        restored_at: None,
                    };
                    proofs.insert((e.table.clone(), e.partition.clone()), proof);
                }
            }
            assert!(turns <= tables.len().div_ceil(CYCLE_DAYS) + 1, "{turns}");
            let late = last.iter().position(|d| day - d > CYCLE_DAYS);
            assert_eq!(late, None, "day {day}");
        }
        assert_eq!(last[BAD], 200);
    }

    // Property (docs/spec/deploy.md#backup-verify, "How far it is"): the backup as a whole is as old as its oldest
    // proof. A partition proven on a backup counts from it, also when its last proof failed; one with no passed proof
    // counts from the first backup that names it, or from its failed proof when that is later, and then the backup is
    // not proven. A proof on a backup before all those at the target, which can be of another target, counts for none.
    // Hostile: with no backup there is nothing to say, a proof of a partition that left the record says nothing, and a time
    // of a clock that was ahead makes no proof recent.
    // Source of truth: that section, and the days written here.
    #[test]
    fn as_old_as_the_oldest_proof() {
        let id = |day: u32| format!("2027-03-{day:02}T0300Z");
        let at = |day: u32| started_ms(&id(day)).unwrap();
        let entry = |partition: &str| TableEntry {
            table: "events".to_owned(),
            partition: partition.to_owned(),
            rows: 0,
            bytes: 0,
            content: String::new(),
            compacted_ms: None,
            piece: format!("pieces/events/{partition}/x"),
            chain: Vec::new(),
        };
        let all = [
            manifest(&id(5), None, vec![entry("a")]),
            manifest(&id(8), None, vec![entry("a"), entry("b")]),
            manifest(&id(20), None, vec![entry("a"), entry("b")]),
        ];
        let proof = |day: u32, ok: bool, passed: Option<u32>| LastProof {
            piece: String::new(),
            at: SystemTime::UNIX_EPOCH + Duration::from_millis(at(day).try_into().unwrap()),
            cycle: 3,
            ok,
            detail: None,
            passed: passed.map(id),
            restored: None,
            restored_at: None,
        };
        let of = |rows: Vec<(&str, LastProof)>| {
            let proofs = rows
                .into_iter()
                .map(|(p, proof)| (("events".to_owned(), p.to_owned()), proof))
                .collect();
            let now = standing(&all, &proofs, at(5) + 40 * 86_400_000).unwrap();
            assert_eq!(now.total, 2);
            // 33 days before that time is the 12th.
            assert_eq!(now.late > 0, now.oldest_ms <= at(12), "{now:?}");
            (now.done, now.unproven, now.oldest_ms, now.proven_ms())
        };
        let (new, old) = (proof(20, true, Some(20)), proof(12, true, Some(12)));
        assert_eq!(of(vec![]), (0, 2, at(5), None));
        assert_eq!(
            of(vec![("a", new), ("b", old)]),
            (2, 0, at(12), Some(at(12)))
        );
        let (new, failed) = (proof(20, true, Some(20)), proof(20, false, Some(9)));
        assert_eq!(
            of(vec![("a", new), ("b", failed)]),
            (1, 0, at(9), Some(at(9)))
        );
        let new = proof(20, true, Some(20));
        assert_eq!(of(vec![("a", new)]), (1, 1, at(8), None));
        let (new, failed) = (proof(20, true, Some(20)), proof(15, false, None));
        assert_eq!(of(vec![("a", new), ("b", failed)]), (1, 1, at(15), None));
        let (new, before) = (proof(20, true, Some(20)), proof(4, true, Some(4)));
        assert_eq!(of(vec![("a", before), ("b", new)]), (2, 1, at(5), None));
        let (gone, new) = (proof(6, false, None), || proof(20, true, Some(20)));
        let rows = vec![("a", new()), ("b", new()), ("gone", gone)];
        assert_eq!(of(rows), (2, 0, at(20), Some(at(20))));
        // The first two backups are of a clock that was ahead, a year or 20 days, so that their times are past at the end:
        // they were made before the one of the 5th. So a partition that they name, and one that was proven on one of them
        // alone, count from the 5th, and are late with it, before the wrong date and after it.
        let later = at(5) + 40 * 86_400_000;
        let with = |ahead: [&str; 2]| {
            let ahead = ahead.map(|id| manifest(id, None, vec![entry("a"), entry("b")]));
            [&ahead[..], &all[..]].concat()
        };
        for ahead in [
            ["2028-03-01T0300Z", "2028-03-02T0300Z"],
            ["2027-03-25T0300Z", "2027-03-26T0300Z"],
        ] {
            let with = with(ahead);
            let newest = with.last().unwrap();
            let on = |id: &str| LastProof {
                passed: Some(id.to_owned()),
                ..new()
            };
            let of_b = [(None, 1), (Some(on(ahead[0])), 0), (Some(on(ahead[1])), 0)];
            for (b, unproven) in of_b {
                let key = |p: &str| ("events".to_owned(), p.to_owned());
                let mut rows = BTreeMap::from([(key("a"), new())]);
                rows.extend(b.map(|b| (key("b"), b)));
                let now = standing(&with, &rows, later).unwrap();
                assert_eq!(
                    (now.unproven, now.oldest_ms, now.late),
                    (unproven, at(5), 1),
                    "{ahead:?}"
                );
            }
            for id in ahead {
                assert!(!proven_lately(&on(id), (&with, newest), later), "{id}");
                assert!(proven_lately(&on(id), (&with, newest), at(20)), "{id}");
            }
        }
        // On a host whose clock is behind all of them, each was made just now.
        let with = with(["2028-03-01T0300Z", "2028-03-02T0300Z"]);
        let behind = standing(&with, &BTreeMap::new(), at(1)).unwrap();
        assert_eq!(
            (behind.unproven, behind.oldest_ms, behind.late),
            (2, at(1), 0)
        );
        assert_eq!(standing(&[], &BTreeMap::new(), 0), None);
    }

    // Property (docs/spec/flow.md#alerts, `BackupLate`): a proof is late from its 33rd whole day, by the clock of the
    // read, with the count of the last run. Hostile: a clock that was ahead gives a negative age, which is not late.
    // Source of truth: the 33 days of that rule.
    #[test]
    fn late_after_33_days() {
        const DAY: i64 = 86_400_000;
        let of = |age: i64, n: u64| {
            let cycle = Cycle {
                cycle: 1,
                done: 0,
                total: 9,
                unproven: 0,
                oldest_ms: 1_000 * DAY,
                late: n,
            };
            late(&cycle, 1_000 * DAY + age)
        };
        assert_eq!((of(33 * DAY - 1, 0), of(-DAY, 0)), (None, None));
        assert_eq!(
            of(33 * DAY, 0).unwrap(),
            "a partition or a PostgreSQL file of the backup has had no passed proof for 33 days"
        );
        assert_eq!(
            of(33 * DAY, 1).unwrap(),
            "1 partition of the backup has had no passed proof for 33 days"
        );
        assert_eq!(
            of(40 * DAY, 3).unwrap(),
            "3 partitions of the backup have had no passed proof for 33 days, the first of them for 40"
        );
    }

    // Property (docs/spec/deploy.md#backup-verify, step 4, at the edge): a step starts only while free space minus the
    // partition stays above the history guard; one byte less waits, and a partition larger than the free space never
    // wraps around. Source of truth: the rule of the spec, with the bytes counted by hand.
    #[test]
    fn room_at_the_edge() {
        let (guard, needs) = (50_000_000_000, 26_000_000_000);
        assert_eq!(fits(guard + needs + 1, needs, guard), None);
        let at_guard = Wait::Room {
            needs,
            free: guard + needs,
            guard,
        };
        assert_eq!(fits(guard + needs, needs, guard), Some(at_guard.clone()));
        assert!(fits(needs - 1, needs, guard).is_some());
        assert!(fits(u64::MAX, u64::MAX, 0).is_some());
        assert_eq!(
            at_guard.to_string(),
            "needs 26.0 GB above the history guard (76.0 GB free, history stops at 50.0 GB)"
        );
    }

    // Property (docs/spec/deploy.md#backup-verify, step 4, at the size of docs/ARCHITECTURE.md: a month of `events` is
    // about 85 GB): with `disk_free_min = auto`
    // the engine refuses at 102 GB, collection stops at 136 GB and history at 170 GB. With 160 GB free (live collection
    // runs, history is stopped) a restore of that month would leave 75 GB, under the engine refusal: it does not start.
    // Below 85 GB the month does not fit at all: it does not start either. It starts only with more than 255 GB free.
    // Source of truth: the factors of docs/spec/flow.md#disk (1.2 × the largest partition, the history guard at 5/3),
    // computed by hand.
    #[test]
    fn a_month_of_events_restores_only_above_the_history_guard() {
        let gb = 1_000_000_000;
        let month = [PartitionSize {
            table: "events".to_owned(),
            partition: "202701".to_owned(),
            parts: 10,
            bytes: 85 * gb,
            record: true,
        }];
        let at = |free: u64| {
            room_on(
                Volume {
                    free,
                    total: 2_000 * gb,
                },
                &month,
                85 * gb,
                DiskFreeMin::Auto,
            )
        };
        assert_eq!(
            at(160 * gb),
            Some(Wait::Room {
                needs: 85 * gb,
                free: 160 * gb,
                guard: 170 * gb
            })
        );
        assert!(at(84 * gb).is_some());
        assert!(at(255 * gb).is_some());
        assert_eq!(at(255 * gb + 1), None);
    }
}
