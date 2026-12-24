//! `bigbrotr backup verify` (docs/spec/deploy.md#backup-verify, docs/spec/cli.md#backup): under the job lock `backup`,
//! the partitions whose turn it is, one after the other: each restored with its chain of pieces into the scratch
//! database `<record>_verify`, counted, checked file by file and on a sample of ids and signatures, proven in
//! `backup_proof`, and dropped; then the PostgreSQL files of that backup loaded into the scratch schema
//! `bigbrotr_verify` and counted, and its config files looked up at the target. The space it takes is one partition,
//! never the whole backup, and a partition is restored only with that room above the history guard.

use std::collections::BTreeMap;
use std::fmt;
use std::future::{Future, pending};
use std::time::{Duration, Instant, SystemTime};

use bigbrotr_core::unix_ms;
use futures_util::SinkExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::manifest::{Manifest, Name, PostgresFile, TableEntry, started_ms};
use super::target::{Target, failed, safe_segment};
use super::{Lock, manifest_of, manifests, named};
use crate::Engine;
use crate::disk::{self, DiskFreeMin, PartitionSize, Volume};
use crate::governor::{self, Bulk};
use crate::migrations;
use crate::ops::bulk::{self, Ids};
use crate::ops::progress::Bar;
use crate::ops::scrub;
use crate::ops::stop::Stop;
use crate::ops::{Hooks, Marks, gigabytes, thousands};
use crate::pg::rows::backup_proof::{self, Outcome, Proof};
use crate::pg::rows::job::Cycle;
use crate::{Error, Store, ch_error, interrupt, pg_error};

/// The rows of `events` whose id and signature a step computes again (start value, docs/spec/deploy.md#backup-verify).
pub const SAMPLE: u64 = 10_000;

/// The days in which a daily run proves every partition of the newest backup once (start value,
/// docs/spec/deploy.md#backup-verify): a run proves at least this part of them.
pub const CYCLE_DAYS: usize = 30;

/// The days after which a partition with no new passed proof is late (start value): a cycle, and three days for a run that
/// waits and for the turns that new partitions take. Fewer than those of expiry, so the backup that proved it is there.
const LATE_DAYS: i64 = 33;
const DAY_MS: i64 = 86_400_000;

/// What `BackupLate` and `doctor` say when the oldest proof of the newest backup is late. The count is of the last run:
/// 0 when none was late then, or only a PostgreSQL file.
pub fn late(cycle: &Cycle, now_ms: i64) -> Option<String> {
    let days = now_ms.saturating_sub(cycle.oldest_ms) / DAY_MS;
    (days >= LATE_DAYS).then(|| match cycle.late {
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

/// The drop of the scratch database passes the engine's 50 GB limit: a restored month is larger
/// (docs/spec/data.md#drop-limits).
pub(crate) const NO_DROP_LIMIT: &str =
    "SETTINGS max_partition_size_to_drop = 0, max_table_size_to_drop = 0";

/// How often ClickHouse asks an S3 target that does not answer, in place of its 1,000 times: half a minute at a refused
/// connection, not 83 min (measured on 26.8.73.10). A target that comes back later is read by the next run.
const S3_ATTEMPTS: u32 = 12;

/// The codes of ClickHouse for a piece whose files are missing, cut or changed (each of the first group measured on
/// 26.8.73.10 with a file of a piece damaged by hand).
const DAMAGED: [u32; 24] = [
    26,  // CANNOT_PARSE_QUOTED_STRING: the list of columns
    27,  // CANNOT_PARSE_INPUT_ASSERTION_FAILED: a list of checksums
    32,  // ATTEMPT_TO_READ_AFTER_EOF: a short file in a bucket
    50,  // UNKNOWN_TYPE: the list of columns, the definition of the table
    62,  // SYNTAX_ERROR: the definition of the table
    69,  // ARGUMENT_OUT_OF_BOUND: the definition of the table
    107, // FILE_DOESNT_EXIST: in a folder
    115, // UNKNOWN_SETTING: the definition of the table
    228, // BAD_SIZE_OF_FILE_IN_DATA_PART: a short file in a folder
    376, // CANNOT_PARSE_UUID: the definition of the table, `.backup`
    599, // BACKUP_NOT_FOUND: the `.backup` of the piece or of its base
    601, // BACKUP_DAMAGED: what `.backup` says
    // Those that ClickHouse gives for other bytes of the same files.
    6,   // CANNOT_PARSE_TEXT
    33,  // CANNOT_READ_ALL_DATA
    40,  // CHECKSUM_DOESNT_MATCH
    72,  // CANNOT_PARSE_NUMBER
    117, // INCORRECT_DATA
    226, // NO_FILE_IN_DATA_PART
    246, // CORRUPTED_DATA
    271, // CANNOT_DECOMPRESS
    602, // NO_BASE_BACKUP
    603, // WRONG_BASE_BACKUP
    605, // BACKUP_ENTRY_NOT_FOUND
    606, // BACKUP_IS_EMPTY
];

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
    /// Whether a person may stop the run, and what a stop leaves; what the run of one day does (v0.3).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<Stop>,
    /// The backup id.
    pub backup: String,
    pub partitions: Vec<PartitionProof>,
    /// The partitions whose turn it was and that had no room on the disk.
    pub no_room: Vec<NoRoom>,
    pub postgres: Vec<PostgresProof>,
    /// The config files that the manifest names and the target lacks, paths under the backup's folder: the record
    /// restores without them, the settings do not.
    pub config_missing: Vec<String>,
    /// The verify cycle after this run: its number, the partitions of the backup proven in it, and all of them.
    pub cycle: u32,
    pub cycle_done: u64,
    pub cycle_total: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum VerifyFormat {
    #[serde(rename = "bigbrotr.backup.verify/1")]
    V1,
}

/// The proof of one partition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PartitionProof {
    pub table: String,
    pub partition: String,
    /// The piece that the manifest names; `chain` pieces under it.
    pub piece: String,
    pub chain: u64,
    /// `rows` of the manifest, and `count()` of the restored partition; `null` when the restore failed.
    pub rows: u64,
    pub restored: Option<u64>,
    /// The bytes of the restored partition on the disk, as `system.parts` gives them.
    pub bytes: u64,
    /// The rows of `events` whose id and signature were computed again.
    pub sampled: u64,
    pub ok: bool,
    /// The failed step: `restore`, `count`, `checksum`, `id`, `signature`; with what the engine said.
    pub detail: Option<String>,
}

/// A partition that a run did not restore: free space minus its bytes would be at or under the history guard.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoRoom {
    pub table: String,
    pub partition: String,
    pub bytes: u64,
}

/// The load of one PostgreSQL file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PostgresProof {
    pub table: String,
    pub rows: u64,
    /// The rows that the load gave; `null` when the file did not load.
    pub loaded: Option<u64>,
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
    /// After the `RESTORE` of a partition, before its count.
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
    let (all, _) = manifests(target).await?;
    let m = match id {
        Some(id) => named(&all, id, target)?,
        None => all.last().ok_or_else(|| Error::BackupFailed {
            detail: "no complete backup at the target; nothing was restored".to_owned(),
            fix: "bigbrotr backup run makes one".to_owned(),
        })?,
    };
    // Before the lock and the scratch schema: the proof builds its tables from the files of this binary.
    m.same_schema_files()?;
    let lock = Lock::take(
        store,
        v.lock_wait,
        "backup verify",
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
        cycle: 0,
        cycle_done: 0,
        cycle_total: 0,
    };
    let mut waits = None;
    let work = async {
        // Under the lock (`Target::write_collection`). A failed write proves nothing about a chain: no proof row, no
        // mark.
        target.write_collection(store.clickhouse()).await?;
        let scratch = Scratch::clean(store, lock.pg()).await?;
        let started = Instant::now();
        let mut wait = None;
        let before = proofs(lock.pg()).await?;
        'queues: for (queue, least) in queues(&m.tables, &before, scope) {
            let mut proven = 0;
            for e in queue {
                let last = before.get(&(e.table.clone(), e.partition.clone()));
                let waits =
                    last.is_some_and(|p| proven_lately(p, &m.id, unix_ms(SystemTime::now())));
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
                if let Some(room) = space(store, e.bytes, v.disk_free_min).await? {
                    doc.no_room.push(NoRoom {
                        table: e.table.clone(),
                        partition: e.partition.clone(),
                        bytes: e.bytes,
                    });
                    wait.get_or_insert(room);
                    continue;
                }
                let proof = scratch
                    .prove(store, target, m, e, v.sample, &mut hooks)
                    .await?;
                let cycle_now = next_cycle(lock.pg(), m).await?;
                backup_proof::put(
                    lock.pg(),
                    &Proof {
                        tbl: e.table.clone(),
                        partition: e.partition.clone(),
                        backup: m.id.clone(),
                        piece: e.piece.clone(),
                        cycle: i32::try_from(cycle_now).unwrap_or(i32::MAX),
                        proven_at: SystemTime::now(),
                        result: if proof.ok { Outcome::Ok } else { Outcome::Fail },
                        detail: proof.detail.clone(),
                    },
                )
                .await?;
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
        doc.postgres = postgres(lock.pg(), target, m).await?;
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
            still_there(target, m).await?;
        }
        doc.ok &= doc.postgres.iter().all(|p| p.ok) && doc.config_missing.is_empty();
        cycle(lock.pg(), m, &mut doc).await?;
        Ok(None)
    };
    let result = interrupt::until(stop, Box::pin(work)).await;
    let result = result.unwrap_or_else(|| Err(stopped(&doc)));
    let ended = lock
        .end(result.as_ref().err(), waits.as_deref(), &all)
        .await;
    let wait = result?;
    ended?;
    Ok(match wait {
        Some(wait) => Ended::Waits { wait, done: doc },
        None => Ended::Done(doc),
    })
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
    /// The newest backup on which a proof passed.
    passed: Option<String>,
}

type Proofs = BTreeMap<Name, LastProof>;

async fn proofs(pg: &tokio_postgres::Client) -> Result<Proofs, Error> {
    let rows = pg
        .query(
            "SELECT tbl, partition, piece, CASE WHEN proven_at <= now() THEN proven_at ELSE to_timestamp(0) END, cycle, \
               result = 'ok', ok_backup FROM backup_proof",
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
                    passed: r.get(6),
                },
            )
        })
        .collect())
}

/// The last proof `p` of a partition passed, on the backup `id` or on one of the last cycle: the partition waits for its
/// turn, since each proof downloads it whole. An older one is of a time with no proofs or no backups: its turn alone
/// would leave it late for up to a cycle more.
fn proven_lately(p: &LastProof, id: &str, now_ms: i64) -> bool {
    let cycle_ms = i64::try_from(CYCLE_DAYS).unwrap_or(i64::MAX) * DAY_MS;
    p.ok && p.passed.as_deref().is_some_and(|passed| {
        passed >= id || started_ms(passed).is_some_and(|at| now_ms.saturating_sub(at) < cycle_ms)
    })
}

/// The partitions `tables` of a backup in the order in which a run proves them, each queue with the number that it
/// proves at least (docs/spec/deploy.md#backup-verify, step 2). First those whose last proof failed and that got a new piece since: a
/// queue of its own, so a partition that fails each day takes no turn from the others. Then the others, those with no
/// proof first, the newest piece first, and then the oldest proof. `Scope::All` proves each one.
fn queues<'a>(
    tables: &'a [TableEntry],
    proofs: &Proofs,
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
/// the cycle open for ever. A failed partition holds it open until a new base of it passes. A proof on a backup older
/// than each one of `all` counts for none: it can be of another target.
fn standing(all: &[Manifest], proofs: &Proofs, now_ms: i64) -> Option<Cycle> {
    let (oldest, m) = (all.first()?, all.last()?);
    let mut named_since = BTreeMap::new();
    for m in all {
        for (name, _) in m.pieces() {
            named_since.entry(name).or_insert(m.started_ms());
        }
    }
    let current = proofs.values().map(|p| p.cycle).max().unwrap_or(0);
    let (mut done, mut unproven, mut late) = (0, 0, 0);
    let mut oldest_ms = i64::MAX;
    for (name, _) in m.pieces() {
        let proof = proofs.get(&name);
        let passed = proof
            .and_then(|p| p.passed.as_deref())
            .filter(|id| *id >= oldest.id.as_str())
            .and_then(started_ms);
        let failed = proof.filter(|p| !p.ok).map(|p| unix_ms(p.at));
        let since = passed.or(named_since[&name].max(failed)).unwrap_or(now_ms);
        oldest_ms = oldest_ms.min(since);
        if !name.0.starts_with("pg:") {
            late += u64::from(now_ms.saturating_sub(since) / DAY_MS >= LATE_DAYS);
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
    ch: clickhouse::Client,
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

    /// Restores `e` with its chain into the scratch database, with the merges of its table stopped, so the count is
    /// the rows of the piece: a merge of repeat rows (`events`, `sightings`) would lower it. Then the count, the
    /// checksum of every file (`CHECK TABLE`: a changed byte in a data file passes `RESTORE` and `count()`, measured on
    /// 26.8.59.11), and the sample of `events`; then the table is dropped.
    async fn prove(
        &self,
        store: &Store,
        target: &Target,
        m: &Manifest,
        e: &TableEntry,
        sample: u64,
        hooks: &mut Hooks<'_, Point>,
    ) -> Result<PartitionProof, Error> {
        let mut proof = PartitionProof {
            table: e.table.clone(),
            partition: e.partition.clone(),
            piece: e.piece.clone(),
            chain: u64::try_from(e.chain.len()).unwrap_or(u64::MAX),
            rows: e.rows,
            restored: None,
            bytes: 0,
            sampled: 0,
            ok: false,
            detail: None,
        };
        if !safe_segment(&e.table) || !safe_segment(&m.database) {
            proof.detail = Some(format!(
                "restore: the table {:?} of {:?} has a name no restore can take",
                e.table, m.database
            ));
            return Ok(proof);
        }
        let source = format!("`{}`.`{}`", m.database, e.table);
        let into = format!("`{}`.`{}`", self.database, e.table);
        let from = target.clickhouse(&e.piece);
        let tries = format!("backup_restore_s3_retry_attempts = {S3_ATTEMPTS}");
        let ch = store.clickhouse();
        let restore = async {
            self.ids
                .tag(
                    ch.query(&format!(
                        "RESTORE TABLE {source} AS {into} FROM {from} SETTINGS structure_only = 1, {tries}"
                    )),
                    "verify",
                )
                .execute()
                .await?;
            ch.query(&format!("SYSTEM STOP MERGES {into}"))
                .execute()
                .await?;
            self.ids
                .tag(
                    ch.query(&format!(
                        "RESTORE TABLE {source} AS {into} FROM {from} SETTINGS {tries}"
                    )),
                    "verify",
                )
                .execute()
                .await
        };
        if let Err(err) = restore.await {
            self.drop_table(&e.table).await?;
            // Only an answer about the data of the piece is a failed proof. A cancel and a target that does not answer
            // prove nothing: the run ends, with no row and no mark, since the partitions after it would fare the same.
            let name = format!("{}/{}", e.table, e.partition);
            if bulk::cancelled(&err) {
                return Err(ch_error(format!("restore the partition {name}"))(err));
            }
            if !damaged(&err) {
                return Err(Error::BackupFailed {
                    detail: format!(
                        "the restore of {name} failed, and not for its data: {err}; it is not proven, and no backup \
                         chain is marked"
                    ),
                    fix: "bigbrotr backup list reads the target; when it answers, bigbrotr backup verify".to_owned(),
                });
            }
            still_there(target, m).await?;
            proof.detail = Some(format!("restore: {err}"));
            return Ok(proof);
        }
        hooks.reached(|&at| at == Point::Restored).await;
        let at = || {
            ch_error(format!(
                "read the restored partition {}/{}",
                e.table, e.partition
            ))
        };
        let restored: u64 = self
            .ch
            .query(&format!("SELECT count() FROM `{}`", e.table))
            .fetch_one()
            .await
            .map_err(at())?;
        proof.restored = Some(restored);
        proof.bytes = ch
            .query("SELECT sum(bytes_on_disk) FROM system.parts WHERE database = ? AND active")
            .bind(&self.database)
            .fetch_one()
            .await
            .map_err(at())?;
        proof.detail = if restored != e.rows {
            Some(format!(
                "count: {} rows restored, the manifest names {}",
                thousands(restored),
                thousands(e.rows)
            ))
        } else {
            self.checksums(&e.table).await?
        };
        if proof.detail.is_none() && e.table == "events" {
            let checked = scrub::check_in(
                &self.ch,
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

    /// `CHECK TABLE`, one row per part: `None` when every file of every part has its checksum.
    async fn checksums(&self, table: &str) -> Result<Option<String>, Error> {
        let parts: Vec<(String, u8, String)> = self
            .ids
            .tag(
                self.ch.query(&format!(
                    "CHECK TABLE `{table}` SETTINGS check_query_single_value_result = 0"
                )),
                "verify",
            )
            .fetch_all()
            .await
            .map_err(ch_error(format!("CHECK TABLE of the restored {table}")))?;
        let bad: Vec<&(String, u8, String)> = parts.iter().filter(|(_, ok, _)| *ok == 0).collect();
        Ok(bad.first().map(|(part, _, message)| {
            format!(
                "checksum: {} parts fail, first {part}: {message}",
                bad.len()
            )
        }))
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

/// ClickHouse says that the data of the piece is damaged (`DAMAGED`); any other error is of the way to it, or of
/// ClickHouse itself. A file that a bucket does not hold has the code of every error of S3, and the parsers of `.backup`
/// and of `serialization.json` have none of ClickHouse's.
fn damaged(err: &clickhouse::error::Error) -> bool {
    let clickhouse::error::Error::BadResponse(text) = err else {
        return false;
    };
    let code = text
        .strip_prefix("Code: ")
        .and_then(|t| t.split('.').next()?.parse::<u32>().ok());
    match code {
        Some(499) => {
            text.contains("The specified key does not exist") || text.contains("NO_SUCH_KEY")
        }
        Some(code) => DAMAGED.contains(&code),
        None => text.contains("SAXParseException") || text.contains("JSON Exception"),
    }
}

/// The target still holds the backup `m`. A missing file is damage only then: at a disk that is no longer mounted, or
/// a bucket that was emptied, every file is missing.
async fn still_there(target: &Target, m: &Manifest) -> Result<(), Error> {
    if manifest_of(target, &m.id).await?.is_some() {
        return Ok(());
    }
    Err(Error::BackupFailed {
        detail: format!(
            "backup {} is no longer at the target; the partition in hand is not proven, and no backup chain is marked",
            m.id
        ),
        fix: "check that the disk or the bucket of BIGBROTR_BACKUP_URL is there: bigbrotr backup list names its backups"
            .to_owned(),
    })
}

/// docs/spec/deploy.md#backup-verify, step 3: the PostgreSQL files of `m`, each checked by its BLAKE3, loaded into the
/// scratch schema made by the migrations of the backup's schema version, and counted, in one transaction that ends
/// with a rollback: nothing of it stays. A failed file gets a failed proof `pg:<table>`; a passed one clears its mark.
async fn postgres(
    pg: &tokio_postgres::Client,
    target: &Target,
    m: &Manifest,
) -> Result<Vec<PostgresProof>, Error> {
    let mut files = Vec::new();
    for f in &m.postgres {
        files.push((f, target.get(&m.path_of(f)).await?));
    }
    if files.iter().any(|(_, bytes)| bytes.is_none()) {
        still_there(target, m).await?;
    }
    pg.batch_execute("BEGIN")
        .await
        .map_err(pg_error("begin the PostgreSQL proof"))?;
    let loaded = async {
        let live = scratch_schema(pg, m.schema.postgres, PG_SCRATCH).await?;
        copy_files(pg, &live, &files).await
    }
    .await;
    let _ = pg.batch_execute("ROLLBACK").await;
    let loaded = loaded?;
    let mut out = Vec::new();
    for (f, (loaded, detail)) in m.postgres.iter().zip(loaded) {
        let ok = detail.is_none();
        backup_proof::put(
            pg,
            &Proof {
                tbl: format!("pg:{}", f.table),
                partition: String::new(),
                backup: m.id.clone(),
                piece: m.path_of(f),
                cycle: 0,
                proven_at: SystemTime::now(),
                result: if ok { Outcome::Ok } else { Outcome::Fail },
                detail: detail.clone(),
            },
        )
        .await?;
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

/// The file of one PostgreSQL table, as read at the target (`None`: missing).
pub(crate) type PgFile<'a> = (&'a PostgresFile, Option<Vec<u8>>);

/// Inside an open transaction, into the tables of the search path: every table of `files` emptied in one `TRUNCATE`
/// (the rows that a migration seeds go; one statement, since a table that a foreign key names cannot be emptied
/// alone), then each file checked by its BLAKE3 and loaded with `COPY`, the referenced tables first. A table that the
/// search path lacks is made `LIKE <like>.<table>`. Per file, in the order of `files`: the rows loaded and the failed
/// step (`blake3`, `load`, `count`). A file that does not load leaves the others: a savepoint per file.
pub(crate) async fn copy_files(
    pg: &tokio_postgres::Client,
    like: &str,
    files: &[PgFile<'_>],
) -> Result<Vec<(Option<u64>, Option<String>)>, Error> {
    let at = || pg_error("load the PostgreSQL files");
    if let Some(bad) = files.iter().find(|(f, _)| !safe_segment(&f.table)) {
        return Err(failed(format!(
            "the PostgreSQL table {:?} of the manifest has a name no load can take",
            bad.0.table
        )));
    }
    let mut tables = Vec::new();
    for (f, _) in files {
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
        let (f, bytes) = &files[i];
        out[i] = match bytes {
            None => (
                None,
                Some(format!("blake3: {} is missing at the target", f.file)),
            ),
            Some(b) if blake3::hash(b).to_hex().as_str() != f.blake3 => (
                None,
                Some(format!("blake3: {} differs from the manifest", f.file)),
            ),
            Some(b) => match zstd::decode_all(b.as_slice()) {
                Err(e) => (
                    None,
                    Some(format!("load: {} does not decompress: {e}", f.file)),
                ),
                Ok(raw) => {
                    pg.batch_execute("SAVEPOINT f").await.map_err(at())?;
                    let copied = async {
                        let sink = pg
                            .copy_in::<_, bytes::Bytes>(&format!("COPY \"{}\" FROM STDIN", f.table))
                            .await?;
                        let mut sink = std::pin::pin!(sink);
                        sink.send(bytes::Bytes::from(raw)).await?;
                        sink.as_mut().finish().await
                    }
                    .await;
                    match copied {
                        Ok(rows) => {
                            pg.batch_execute("RELEASE SAVEPOINT f")
                                .await
                                .map_err(at())?;
                            (
                                Some(rows),
                                (rows != f.rows).then(|| {
                                    format!(
                                        "count: {} rows loaded, the manifest names {}",
                                        thousands(rows),
                                        thousands(f.rows)
                                    )
                                }),
                            )
                        }
                        Err(e) => {
                            pg.batch_execute("ROLLBACK TO SAVEPOINT f")
                                .await
                                .map_err(at())?;
                            // The message of the server: a foreign key names the table that failed before.
                            let why = e
                                .as_db_error()
                                .map_or_else(|| e.to_string(), |d| d.message().to_owned());
                            (None, Some(format!("load: {why}")))
                        }
                    }
                }
            },
        };
    }
    Ok(out)
}

/// The places in `files` in an order where each table comes after the tables its foreign keys name: a `COPY` checks
/// its foreign keys at its end. A cycle of foreign keys keeps the order of the files for its tables.
async fn referenced_first(
    pg: &tokio_postgres::Client,
    files: &[PgFile<'_>],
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
                from == &files[i].0.table
                    && to != from
                    && left.iter().any(|&j| files[j].0.table == *to)
            })
        };
        let ready = left.iter().position(|&i| !waits(i, &left)).unwrap_or(0);
        order.push(left.remove(ready));
    }
    Ok(order)
}

impl VerifyDoc {
    /// The text of docs/spec/cli.md#backup.
    pub fn render(&self, marks: Marks) -> String {
        let mut s = format!("verify       backup {}\n", self.backup);
        for p in &self.partitions {
            s.push_str(&format!(
                "{:<12} {} · {} + {} pieces under it · rows {} of manifest {} {}{}\n",
                p.table,
                p.partition,
                p.piece,
                p.chain,
                p.restored.map_or_else(|| "none".to_owned(), thousands),
                thousands(p.rows),
                marks.of(p.ok),
                p.detail
                    .as_deref()
                    .map_or_else(String::new, |d| format!(" {d}"))
            ));
        }
        for e in &self.no_room {
            s.push_str(&format!(
                "no room      {} {} needs {} above the history guard\n",
                e.table,
                e.partition,
                gigabytes(e.bytes)
            ));
        }
        let bad: Vec<&PostgresProof> = self.postgres.iter().filter(|p| !p.ok).collect();
        s.push_str(&format!(
            "postgres     {} tables · rows = manifest {}\n",
            self.postgres.len(),
            marks.of(bad.is_empty())
        ));
        for p in bad {
            s.push_str(&format!(
                "             {}: {}\n",
                p.table,
                p.detail.as_deref().unwrap_or_default()
            ));
        }
        for rel in &self.config_missing {
            s.push_str(&format!(
                "config       {rel} is missing at the target {}\n",
                marks.of(false)
            ));
        }
        let record = self.partitions.iter().all(|p| p.ok) && self.postgres.iter().all(|p| p.ok);
        s.push_str(&format!(
            "{} {} · scratch dropped · cycle {} of {} partitions\n",
            marks.of(self.ok),
            if self.ok {
                "restorable"
            } else if record {
                "the record is restorable, its config files are not: the next backup run copies them again"
            } else {
                "not restorable: the next backup run starts a new base"
            },
            self.cycle_done,
            self.cycle_total
        ));
        s
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::{Duration, SystemTime};

    use super::super::manifest::started_ms;
    use super::super::manifest::tests::manifest;
    use super::{
        CYCLE_DAYS, LastProof, PG_SCRATCH, Scope, TableEntry, Wait, damaged, fits, late, queues,
        room_on, scratch_schema, standing,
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
                        passed: None,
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
    // Hostile: with no backup there is nothing to say, and a proof of a partition that left the record says nothing.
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
            passed: passed.map(id),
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

    // Property (docs/spec/deploy.md#backup-verify, "A failed proof"): an error is of the data of the piece, or it is not.
    // Source of truth: what ClickHouse 26.8.73.10 answered to a `RESTORE` after a file of the piece was damaged by hand,
    // in a bucket and in a folder, and with the target away, its key refused, the file system closed to it, too little
    // memory, a cancel. The error of a connection to ClickHouse itself is no answer.
    #[test]
    fn damaged_by_the_answer() {
        use clickhouse::error::Error;
        let said = |text: &str| damaged(&Error::BadResponse(text.to_owned()));
        for text in [
            "Code: 499. DB::Exception: The specified key does not exist: while reading key: x/s.bin, from bucket: b. (S3_ERROR)",
            "Code: 32. DB::Exception: Attempt to read after EOF, left to copy 2008174 bytes. (ATTEMPT_TO_READ_AFTER_EOF)",
            "Code: 599. DB::Exception: Backup S3('http://h/b/x/p1', 'k', '[HIDDEN]') not found. (BACKUP_NOT_FOUND)",
            "Poco::Exception. Code: 1000, e.code() = 0, SAXParseException: Syntax error in line 1 column 0",
            "Code: 601. DB::Exception: Backup S3('http://h/b/x/p1'): Metadata has no <contents>. (BACKUP_DAMAGED)",
            "Code: 27. DB::Exception: Cannot parse input: expected 'checksums format version: ' before: 'garbage'.",
            "Code: 62. DB::Exception: Syntax error (CREATE TABLE or ATTACH TABLE query): failed at position 1. (SYNTAX_ERROR)",
            "Code: 107. DB::ErrnoException: Cannot open file /b/x/s.bin: , errno: 2, strerror: No such file or directory.",
            "Code: 228. DB::Exception: store/x/s.bin has unexpected size: 1000 instead of 4016348.",
            "Code: 26. DB::Exception: Cannot parse quoted string: expected opening quote '`', got 'u': Part contains files: x",
            "Code: 50. DB::Exception: Unknown data type family: Arrty. Maybe you meant: ['Array']: Part contains files: x",
            "Code: 69. DB::Exception: Value 530 for element 'full' exceeds range of Enum8: While creating table x.events.",
            "Code: 115. DB::Exception: Unknown setting 'storagp_policy': for storage ReplacingMergeTree: While creating table",
            "Code: 376. DB::Exception: Cannot parse UUID from String: invalid format. (CANNOT_PARSE_UUID)",
            "Poco::Exception. Code: 1000, e.code() = 0, JSON Exception: JSON parser error. (version 26.8.73.10)",
        ] {
            assert!(said(text), "{text}");
        }
        for text in [
            "Code: 499. DB::Exception: Failed to check existence of key p/.backup in bucket b: Poco::Exception. Code: 1000, \
             e.code() = 111, Connection refused. HTTP response code: 18446744073709551615, error type: NETWORK_CONNECTION.",
            "Code: 499. DB::Exception: Failed to check existence of key p/.backup in bucket b: No response body.. HTTP \
             response code: 403, error type: ACCESS_DENIED. Please check your AWS credentials and permissions. (S3_ERROR)",
            "Code: 499. DB::Exception: Failed to check existence of key p/.backup in bucket b: Code: 198. \
             DB::NetException: Not found address of host: h. (DNS_ERROR),. (S3_ERROR)",
            "Code: 76. DB::ErrnoException: Cannot open file /b/x/s.bin: , errno: 13, strerror: Permission denied.",
            "std::exception. Code: 1001, type: std::__1::filesystem::filesystem_error, e.what() = filesystem error",
            "Code: 241. DB::Exception: (total) memory limit exceeded: would use 3.10 GiB. (MEMORY_LIMIT_EXCEEDED)",
            "Code: 243. DB::Exception: Cannot reserve 85.00 GiB, not enough space. (NOT_ENOUGH_SPACE)",
            "Code: 394. DB::Exception: Query was cancelled. (QUERY_WAS_CANCELLED)",
            "",
        ] {
            assert!(!said(text), "{text}");
        }
        assert!(!damaged(&Error::TimedOut));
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
