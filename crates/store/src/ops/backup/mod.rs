//! `bigbrotr backup run`, `backup verify` (`verify`), `backup list` (`list`) and their target, manifest and lock.
//! `backup run` (docs/spec/deploy.md#backup, docs/spec/cli.md#backup): under the job lock `backup`, expiry,
//! then the PostgreSQL tables from one instant, each changed record partition as a ClickHouse `BACKUP` piece chained on
//! the piece of the newest complete manifest, the config files, `BACKUP.json` last, and expiry again. No step reads or
//! writes a key: the PostgreSQL tables and the config files hold none, and the S3 credentials go to ClickHouse only
//! as the named collection.

mod files;
pub mod list;
pub mod manifest;
pub mod owner;
pub mod piece;
pub mod proof;
mod room;
pub mod target;
pub mod verify;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, Metadata};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use bigbrotr_core::unix_ms;
use futures_util::StreamExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use self::files::List;
use self::list::{ListDoc, Unreadable};
use self::manifest::{Choice, Manifest, ManifestFormat, PostgresFile, TableEntry, part_path};
use self::owner::Own;
use self::piece::{PieceFiles, PieceWritten, Pieces};
use self::proof::Proofs;
use self::target::{BACKUP_TRIES, Target, failed, of_target, s3_tries, safe_segment};
use self::verify::{Scope, Verify, VerifyDoc};
use super::bulk::{self, Ids};
use super::page::Page;
use super::{APPLY, Begin, Facts, Hooks, Plan, restore};
use crate::client::Client;
use crate::governor;
use crate::migrations::secret::{O_NONBLOCK, read_secret};
use crate::pg::lock::{self, JobLock, Key};
use crate::pg::rows::job::{BackupEnd, BackupError, TargetRoom};
use crate::pg::rows::{backup_proof, job, live_journal, repeats};
use crate::{Error, Store, ch_error, disk, interrupt, pg_error};

/// A command waits this long for the job lock `backup`, then exits 1 and names the holder (start value).
pub const LOCK_WAIT: Duration = Duration::from_secs(60);

/// The longest wait for a `BACKUP` of a killed run to end before expiry (start value), and the time between two reads.
const DRAIN_WAIT: Duration = Duration::from_secs(3_600);
const DRAIN_POLL: Duration = Duration::from_secs(1);

/// The record tables in the reverse order of the write chain: a restored backup has no sighting without its event and
/// no session beyond the data. The other record tables follow in name order.
pub(crate) const ORDER: [&str; 5] = ["sessions", "samples", "sightings", "transitions", "events"];

/// The folder of the copies that `config env` makes of the files of the installation, from the install folder
/// (docs/spec/deploy.md#install-files), and its place in the container of maintain, which has no install folder.
pub const COPIES: &str = "deploy/config";
pub const COPIES_MOUNTED: &str = "/etc/bigbrotr/install";
/// The copies: `bigbrotr.toml` as `config env` checked it, and the operator's lines of `.env`.
pub const COPIED: [&str; 2] = ["bigbrotr.toml", "env"];

#[derive(clap::Subcommand, Debug)]
pub enum BackupCmd {
    /// Back up the changed partitions, PostgreSQL and the config files to BIGBROTR_BACKUP_URL
    Run {
        /// A name for this backup; the newest backup with a tag is kept longer than [resources] backups says
        #[arg(long, value_name = "T", value_parser = tag)]
        tag: Option<String>,
        /// Make the target of another installation the one of this: its machine is gone
        #[arg(long)]
        take_over: bool,
        #[arg(skip)]
        facts: Facts,
    },
    /// The complete backups at the target, newest first
    List {
        /// An s3:// backup target, before .env names BIGBROTR_BACKUP_URL
        #[arg(long, value_name = "URL")]
        from: Option<String>,
        #[command(flatten)]
        page: Page,
        #[arg(skip)]
        facts: Facts,
    },
    /// Prove a backup now: the partitions of the newest one, or of <ID>, whose turn it is; every one with --all
    Verify {
        /// The backup id or its tag; the newest backup when absent
        id: Option<String>,
        /// Every partition of the backup, one at a time, in the space of one
        #[arg(long, requires = "id")]
        all: bool,
        #[arg(skip)]
        facts: Facts,
    },
}

pub(crate) fn tag(s: &str) -> Result<String, String> {
    if s.len() <= 64 && safe_segment(s) {
        Ok(s.to_owned())
    } else {
        Err("a tag is 1 to 64 of A-Z, a-z, 0-9, '-', '_' and '.'".to_owned())
    }
}

/// One file of the installation in the backup, one of `COPIED`.
#[derive(Clone, Debug)]
pub struct ConfigFile {
    pub name: &'static str,
    pub bytes: Vec<u8>,
}

/// What one run needs besides the store and the target.
#[derive(Clone, Debug)]
pub struct Run {
    /// The start, unix seconds: the backup id is this time to the minute.
    pub at: i64,
    pub tag: Option<String>,
    pub config: Vec<ConfigFile>,
    /// The days that a backup is kept (`Checked::backup_days`). `None`: the configuration was not read, so none goes for
    /// its age: a run that guessed them could remove what the file keeps.
    pub keep_days: Option<u32>,
    /// The target becomes the one of this installation, whatever one it was of (docs/spec/deploy.md#target-owner).
    pub take_over: bool,
    pub lock_wait: Duration,
    /// The daily run of maintain, which the busy message of another command names.
    pub daily: bool,
    /// How often a `BACKUP` asks an S3 target that does not answer: `BACKUP_TRIES`, and fewer in a test.
    pub s3_tries: u32,
}

impl BackupCmd {
    /// The command of the binary: the target of `Facts`; for `run` also the copies of the files of the installation
    /// (`install_files`), and for `verify` the checked configuration.
    pub async fn run(self, store: &Store, begin: Begin<'_>) -> Result<Report, Error> {
        match self {
            BackupCmd::Run {
                tag,
                take_over,
                facts,
            } => {
                let (target, mut plan) =
                    refused(store, job::BACKUP_RUN, planned(tag, &facts)).await?;
                plan.take_over = take_over;
                let work = Box::pin(act(store, &target, plan, begin, Hooks::default()));
                // maintain ends its own jobs when it stops.
                if facts.daily {
                    return work.await.map(Box::new).map(Report::Run);
                }
                let Some(done) = interrupt::until(interrupt::ctrl_c(), work).await else {
                    end_stopped(store).await;
                    return Err(stopped());
                };
                done.map(Box::new).map(Report::Run)
            }
            BackupCmd::Verify { id, all, facts } => {
                let scope = if all { Scope::All } else { Scope::Next };
                let v = Verify {
                    disk_free_min: facts.config("backup verify")?.disk_free_min,
                    lock_wait: LOCK_WAIT,
                    sample: verify::SAMPLE,
                    time: verify::TIME,
                    daily: facts.daily,
                };
                let target = refused(store, job::BACKUP_VERIFY, facts.target()).await?;
                let stop = verify::stop(scope);
                begin(&Plan::Stop(stop.clone()));
                let hooks = Hooks::default();
                let ctrl_c = interrupt::ctrl_c();
                let mut doc =
                    verify::run_until(store, &target, id.as_deref(), scope, &v, hooks, ctrl_c)
                        .await?
                        .into_doc()?;
                doc.stop = Some(stop);
                Ok(Report::Verify(doc))
            }
            // One page: `--all` is the walk of the binary, which runs this command once a page.
            BackupCmd::List { from, page, facts } => {
                let target = facts.target_from(from.as_deref())?;
                list::page(&target, page.rows(), page.cursor.as_deref())
                    .await
                    .map(Report::List)
            }
        }
    }
}

/// The target and the run of `backup run`, from the target and the copies of `facts`.
fn planned(tag: Option<String>, facts: &Facts) -> Result<(Target, Run), Error> {
    let target = facts.target()?;
    let config = install_files(&facts.copies)?;
    if facts.config.is_none() {
        tracing::warn!(
            "the configuration file was not read or did not pass its check, so this run removes no backup for its age; \
             bigbrotr config check names its errors"
        );
    }
    let at = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let plan = Run {
        at,
        tag,
        config,
        keep_days: facts.config.as_ref().map(|c| c.backup_days),
        take_over: false,
        lock_wait: LOCK_WAIT,
        daily: facts.daily,
        s3_tries: BACKUP_TRIES,
    };
    Ok((target, plan))
}

/// The `result` of a check of the command `by` before the job lock. A refusal gets a row `refused`, so `status backup`
/// names the reason of a daily backup that never starts. An installation with no target has no backup to refuse.
async fn refused<T>(store: &Store, by: &str, result: Result<T, Error>) -> Result<T, Error> {
    if let Err(e) = &result
        && !matches!(e, Error::NoBackupTarget)
        && let Err(e) = job::backup_refused(
            store.postgres(),
            by,
            SystemTime::now(),
            &e.to_string(),
            &e.problem().fix,
        )
        .await
    {
        tracing::warn!(error = %e, "the refusal of the backup was not written: `status backup` does not show it");
    }
    result
}

/// How long the end of the session of a stopped run may take to free the job lock.
const STOP_WAIT: Duration = Duration::from_secs(2);

/// Ends the row of a run that Ctrl-C stopped, so `status backup` does not say that it still runs. Its session is gone, so
/// under the job lock each `running` row is of a run that ended. A command that has the lock by now did this itself.
async fn end_stopped(store: &Store) {
    let ended = async {
        let lock = Lock::bare(store, STOP_WAIT).await?;
        job::fail_running(lock.pg(), job::BACKUP, SystemTime::now()).await
    };
    if let Err(e) = ended.await {
        tracing::info!(error = %e, "the row of the stopped run was not ended: the next command of the backups ends it");
    }
}

/// Ctrl-C in `backup run`: its work is dropped, and the job lock ends with its session.
fn stopped() -> Error {
    Error::Interrupted {
        done: "backup run stopped before its end: only a backup that `bigbrotr backup list` names is complete, and the \
               next run removes the files of one that is not"
            .to_owned(),
        fix: "run it again".to_owned(),
    }
}

/// The document of a backup command.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Report {
    Run(Box<RunDoc>),
    Verify(VerifyDoc),
    List(ListDoc),
}

impl Report {
    /// The command completed and found no problem: for `verify`, every count and check passed.
    pub fn ok(&self) -> bool {
        match self {
            Report::Run(d) => d.ok,
            Report::Verify(d) => d.ok,
            Report::List(d) => d.ok,
        }
    }
}

/// The text of the S3 credentials file of `credentials_file`.
pub(crate) fn credentials() -> Result<String, Error> {
    credentials_in(&credentials_file())
}

/// The S3 credentials file: `BIGBROTR_BACKUP_CREDENTIALS_FILE`, by default where Compose mounts the secret.
pub(crate) fn credentials_file() -> PathBuf {
    std::env::var_os("BIGBROTR_BACKUP_CREDENTIALS_FILE").map_or_else(
        || PathBuf::from("/run/secrets/backup_credentials"),
        PathBuf::from,
    )
}

/// The way on from a refused credentials file.
const FIX_CREDENTIALS: &str = "write secrets/backup_credentials as a regular file of the user that runs bigbrotr, mode \
                               0600: one line <key id> <secret>";

/// The text of the S3 credentials file `path`, read under the file rules of docs/spec/security.md#secrets
/// (`secret::read_secret`): a FIFO there never blocks a command. A refusal names the file and the rule, never a byte of
/// it.
pub(crate) fn credentials_in(path: &Path) -> Result<String, Error> {
    let refused = |rule: String| Error::BackupRefused {
        reason: format!("the backup credentials file {}: {rule}", path.display()),
        fix: FIX_CREDENTIALS.to_owned(),
    };
    let secret = read_secret(path).map_err(|why| refused(why.to_string()))?;
    std::str::from_utf8(secret.bytes())
        .map(str::to_owned)
        .map_err(|_| refused("not UTF-8 text".to_owned()))
}

/// The copies in `folder`. Without both of them there is no backup: a restore would find no configuration in it.
fn install_files(folder: &Path) -> Result<Vec<ConfigFile>, Error> {
    let read = |name| {
        let bytes = read_regular(&folder.join(name))?;
        Ok(ConfigFile { name, bytes })
    };
    COPIED.into_iter().map(read).collect()
}

/// The bytes of the regular file `path`. The open of a FIFO would wait for a writer, and its bytes are gone after one
/// read, so the type is read on the path and again on the opened file (`read_checked`).
fn read_regular(path: &Path) -> Result<Vec<u8>, Error> {
    let checked = std::fs::metadata(path).map_err(|e| no_copy(path, &unreadable(&e)))?;
    read_checked(path, &checked)
}

/// `read_regular` once `checked`, the facts of the path, is read. A FIFO that took the place of the checked file opens
/// at once, with no writer too, and is refused.
fn read_checked(path: &Path, checked: &Metadata) -> Result<Vec<u8>, Error> {
    let cannot = |e: std::io::Error| no_copy(path, &unreadable(&e));
    let not_regular = || no_copy(path, "is not a regular file");
    if !checked.is_file() {
        return Err(not_regular());
    }
    let mut file = open_nonblocking(path).map_err(cannot)?;
    if !file.metadata().map_err(cannot)?.is_file() {
        return Err(not_regular());
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(cannot)?;
    Ok(bytes)
}

/// `path` opened for reading with `O_NONBLOCK`: the open of a FIFO returns at once instead of waiting for a writer.
fn open_nonblocking(path: &Path) -> std::io::Result<File> {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open(path)
}

fn unreadable(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => "is missing".to_owned(),
        kind => format!("cannot be read: {kind}"),
    }
}

/// The refusal of a copy that cannot be read: `config env` writes the file again, whatever is at its place.
fn no_copy(path: &Path, why: &str) -> Error {
    Error::BackupRefused {
        reason: format!(
            "{} {why}: it is the copy of the configuration that a backup holds",
            path.display()
        ),
        fix: "bigbrotr config env".to_owned(),
    }
}

/// `bigbrotr.backup.run/1`: what one `backup run` wrote and removed.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct RunDoc {
    pub format: RunFormat,
    pub ok: bool,
    /// The id of the backup: its start in UTC, to the minute.
    pub id: String,
    /// The tag of the backup; null with none.
    pub tag: Option<String>,
    /// The target without credentials or query.
    pub target: String,
    pub expiry_before: Expired,
    /// The tables of PostgreSQL that were copied.
    pub postgres: PostgresDone,
    /// The record tables in the order they were copied.
    pub tables: Vec<TableDone>,
    /// The config files, paths under the backup's folder.
    pub config: Vec<String>,
    /// The pieces that the manifest names, and how many of them earlier backups wrote.
    pub pieces: u64,
    /// Those of the pieces that earlier backups wrote.
    pub pieces_shared: u64,
    /// The bytes that this run wrote: its own pieces, the PostgreSQL files and the config files.
    pub bytes_written: u64,
    pub expiry_after: Expired,
    /// The backups at the target whose `BACKUP.json` does not read, newest first. Until one is as old as the backups that
    /// expiry removes, no piece of its time or older goes: no one knows which of them it names.
    pub unreadable: Vec<Unreadable>,
    /// What the target holds after the run, and has room for.
    pub room: TargetRoom,
    /// The seconds that the run took.
    pub elapsed_s: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum RunFormat {
    #[serde(rename = "bigbrotr.backup.run/1")]
    V1,
}

/// What one expiry step removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Expired {
    /// Backups outside the kept set.
    pub backups: u64,
    /// Folders of backups that never wrote their manifest.
    pub incomplete: u64,
    /// Pieces that no kept manifest names.
    pub pieces: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PostgresDone {
    /// The tables that were copied.
    pub tables: u64,
    /// The rows that were copied.
    pub rows: u64,
    /// Compressed bytes written.
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TableDone {
    pub table: String,
    /// The partitions that the manifest names for the table.
    pub partitions: u64,
    /// The partitions copied whole, and as an increment on the piece of the newest complete manifest.
    pub bases: Vec<String>,
    /// The partitions that were copied as a difference from an earlier piece.
    pub increments: Vec<String>,
}

/// One backup to `target`. A `file://` target on the file system of the ClickHouse data is refused before the lock.
pub async fn run(store: &Store, target: &Target, run: Run) -> Result<RunDoc, Error> {
    act(store, target, run, &mut |_| {}, Hooks::default()).await
}

/// `run` with the hooks of a test: an `Await` at a `Point` acts in the middle of a run. A backup has no kill point.
pub async fn run_with(
    store: &Store,
    target: &Target,
    run: Run,
    hooks: Hooks<'_, Point>,
) -> Result<RunDoc, Error> {
    act(store, target, run, &mut |_| {}, hooks).await
}

/// A point of a run; only the testkit names one, so a release build constructs no variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Point {
    /// Before the wait for the next minute (`later`), whose bound is `Hooks::bound`.
    NextMinute,
    /// After the parts of this table are read, before the first `BACKUP` of its partitions.
    Listed(&'static str),
    /// After a `BACKUP` of a partition of this table, before the parts of its piece are read.
    Copied(&'static str),
    /// After the second read of the partitions, before the copy of `OF_REMOVALS`.
    Checked,
    /// After the expiry removed a backup.
    Removed,
}

/// How often at most a run writes that it moved (start value).
const MARK_EVERY: Duration = Duration::from_mins(1);

/// A run after its first write: its lock, what it says, and the last sign of life that it wrote. `BackupLate` leaves out
/// a run that moves (docs/spec/flow.md#jobs-wait), and one statement can copy a month for hours, so the bytes that it
/// reads are a sign too, and the time that it takes is none.
struct Going<'a, 'h> {
    lock: &'a Lock,
    begin: Begin<'a>,
    hooks: &'a mut Hooks<'h, Point>,
    /// The last `job::backup_moved`.
    marked: Option<Instant>,
    /// `read_by_backup` at the last `look`.
    read: u64,
    /// `Plan::AfterLive` was said.
    waited: bool,
}

impl Going<'_, '_> {
    fn is_due(&self) -> bool {
        self.marked.is_none_or(|at| at.elapsed() >= MARK_EVERY)
    }

    /// The run ended a step.
    async fn moved(&mut self) {
        let (true, Some(job)) = (self.is_due(), self.lock.job) else {
            return;
        };
        self.marked = Some(Instant::now());
        if let Err(e) = job::backup_moved(self.lock.pg(), job, SystemTime::now()).await {
            tracing::warn!(error = %e, "the backup did not write that it goes on: BackupLate can fire while it does");
        }
    }

    /// Whether the statement that runs read more since the last look.
    async fn look(&mut self, store: &Store) {
        if !self.is_due() {
            return;
        }
        // A read that fails says nothing: the next one is 2 s later.
        let read = read_by_backup(store).await.unwrap_or(self.read);
        if read > self.read {
            self.moved().await;
        }
        self.read = read;
    }

    /// Before a copy, which reads a whole partition from the disk that live writes to.
    async fn after_live(&mut self, store: &Store) {
        if !governor::gives_way(store).await {
            return;
        }
        if !std::mem::replace(&mut self.waited, true) {
            (self.begin)(&Plan::AfterLive);
        }
        governor::after_live(store).await;
    }
}

/// The bytes that the statements of the backup which runs on the record of `store` read from its disk until now.
/// `system.backups` counts them at the end alone (measured on 26.8.73).
pub async fn read_by_backup(store: &Store) -> Result<u64, Error> {
    let ch = store.clickhouse();
    ch.query(
        "SELECT sum(ProfileEvents['ReadBufferFromFileDescriptorReadBytes']) FROM system.processes \
         WHERE user = currentUser() AND startsWith(query_id, ?)",
    )
    .bind(Ids::of(ch).await?.each("backup"))
    .fetch_one()
    .await
    .map_err(ch_error("read how far the backup is"))
}

async fn act(
    store: &Store,
    target: &Target,
    run: Run,
    begin: Begin<'_>,
    mut hooks: Hooks<'_, Point>,
) -> Result<RunDoc, Error> {
    let started = Instant::now();
    if matches!(target, Target::File { .. }) {
        let other = refuse_same_file_system(store).await;
        refused(store, job::BACKUP_RUN, other).await?;
    }
    let whole = sent_again(store.postgres()).await;
    refused(store, job::BACKUP_RUN, whole).await?;
    let mut dates = Dates::of(store, run.at, run.keep_days).await?;
    let lock = Lock::take(
        store,
        run.lock_wait,
        job::BACKUP_RUN,
        run.daily,
        &dates.id,
        run.tag.as_deref(),
    )
    .await?;
    // Before that a failure says nothing of the backup `dates.id`: another run may have made it, whole.
    let mut begun = false;
    let result = async {
        // Before the wait for a minute: a target of another installation is refused at once.
        let own = Own::read(lock.pg()).await?;
        own.claim(target, run.take_over).await?;
        if taken(target, &dates.id).await? {
            dates = later(
                store,
                target,
                (&run, started),
                &lock,
                &mut *begin,
                &mut hooks,
            )
            .await?;
        }
        begun = true;
        let mut going = Going {
            lock: &lock,
            begin,
            hooks: &mut hooks,
            marked: None,
            read: 0,
            waited: false,
        };
        // From here on a run that ends starts again from zero, so each request of its own waits for the target as a
        // `BACKUP` does. Before that a wrong target is refused at once.
        let target = target.patient(run.s3_tries);
        backup(store, &target, &run, &dates, &own, &mut going).await
    }
    .await;
    let id = dates.id;
    let done = result.as_ref();
    let ended = lock
        .end(
            done.err(),
            None,
            done.ok().map(|(doc, _)| doc.room),
            done.map_or(&[], |(_, all)| all),
        )
        .await;
    if let (Err(_), Err(e)) = (&result, &ended) {
        // The error of the run goes to the caller: nothing else says why the row stays `running`.
        tracing::warn!(error = %e, "the job row of this backup got no end; the next backup ends it");
    }
    let (mut doc, _) = result.map_err(|e| match e {
        // A failure after the first write says what is left at the target.
        Error::BackupFailed { detail, fix } if begun && !detail.contains("nothing was") => Error::BackupFailed {
            detail: format!(
                "{detail}; backup {id} is not complete: no manifest was written, and the next run removes what it wrote"
            ),
            fix,
        },
        other => other,
    })?;
    ended?;
    doc.elapsed_s = started.elapsed().as_secs();
    Ok(doc)
}

/// The reads of `system.disks` that the same-file-system check takes. One read is not enough: ClickHouse reads the
/// two disks one after the other, and a write between them makes one file system look like two.
const DISK_READS: usize = 3;

/// Two disks with the same total bytes whose free bytes differ by at most this are one file system. The writes of
/// ClickHouse between the two reads of one query stay far below it (docs/spec/deploy.md#backup); a false refusal is
/// safe, a false pass writes the backup next to the data.
const SAME_FS_SLACK: u64 = 64 << 20;

/// `(total, free)` of the disks `backups` and `default`: one file system, within the writes of one read.
fn one_file_system(backups: (u64, u64), default: (u64, u64)) -> bool {
    backups.0 == default.0 && backups.1.abs_diff(default.1) <= SAME_FS_SLACK
}

/// The disks `backups` and `default` as ClickHouse sees them (docs/spec/deploy.md#backup): refused when any of
/// `DISK_READS` reads shows one file system.
async fn refuse_same_file_system(store: &Store) -> Result<(), Error> {
    for _ in 0..DISK_READS {
        let disks: Vec<(String, u64, u64)> = store
            .clickhouse()
            .query(
                "SELECT name, total_space, free_space FROM system.disks WHERE name IN ('backups', 'default') \
                 ORDER BY name",
            )
            .fetch_all()
            .await
            .map_err(ch_error("read system.disks"))?;
        match disks.as_slice() {
            [(_, bt, bf), (_, dt, df)] if !one_file_system((*bt, *bf), (*dt, *df)) => {}
            [_, _] => {
                return Err(Error::BackupRefused {
                    reason: "this is not a backup: the folder of BIGBROTR_BACKUP_URL is on the file system of the \
                             ClickHouse data"
                        .to_owned(),
                    fix: "set BIGBROTR_BACKUP_URL to a folder on another disk, then bigbrotr config env".to_owned(),
                });
            }
            _ => {
                return Err(Error::BackupRefused {
                    reason: "ClickHouse has no disk backups for the file:// target".to_owned(),
                    fix: APPLY.to_owned(),
                });
            }
        }
    }
    Ok(())
}

/// The ids of the times that a run works with, by the clock of the caller.
struct Dates {
    /// The backup id of the start.
    id: String,
    /// `Run::keep_days` before it: expiry keeps each backup since. Empty, so before each id, with no such days.
    cutoff: String,
    /// The `cutoff` of a run 30 days later.
    cutoff_later: String,
}

/// How far ahead the room of the target is shown.
const ROOM_DAYS: i64 = 30;

impl Dates {
    async fn of(store: &Store, at: i64, keep_days: Option<u32>) -> Result<Dates, Error> {
        let cutoff = at - i64::from(keep_days.unwrap_or(0)) * 86_400;
        let later = cutoff + ROOM_DAYS * 86_400;
        let id =
            |at: i64| format!("formatDateTime(toDateTime({at}, 'UTC'), '%Y-%m-%dT%H%iZ', 'UTC')");
        let sql = format!("SELECT {}, {}, {}", id(at), id(cutoff), id(later));
        let (id, cutoff, cutoff_later) = store
            .clickhouse()
            .query(&sql)
            .fetch_one::<(String, String, String)>()
            .await
            .map_err(ch_error("the backup id"))?;
        let known = |cutoff: String| keep_days.map_or_else(String::new, |_| cutoff);
        Ok(Dates {
            id,
            cutoff: known(cutoff),
            cutoff_later: known(cutoff_later),
        })
    }
}

/// The dates of a run that found a complete backup of its minute: those of the time now, and when that minute has one
/// too, those of the next minute, which it waits for. It waits once, and holds the job lock: no other run of this
/// installation takes that minute. `started`: the `Instant` of the `at` of `run`.
async fn later(
    store: &Store,
    target: &Target,
    (run, started): (&Run, Instant),
    lock: &Lock,
    begin: Begin<'_>,
    hooks: &mut Hooks<'_, Point>,
) -> Result<Dates, Error> {
    let now = run.at + i64::try_from(started.elapsed().as_secs()).unwrap_or(0);
    let dates = Dates::of(store, now, run.keep_days).await?;
    if !taken(target, &dates.id).await? {
        lock.works_on(&dates.id).await?;
        return Ok(dates);
    }
    let next = (now.div_euclid(60) + 1) * 60;
    let dates = Dates::of(store, next, run.keep_days).await?;
    lock.works_on(&dates.id).await?;
    begin(&Plan::NextMinute(next));
    tracing::info!(
        backup = dates.id,
        "a backup of this minute exists: the next one starts with the next minute"
    );
    hooks.reached(|p| *p == Point::NextMinute).await;
    let wait = Duration::from_secs(u64::try_from(next - run.at).unwrap_or(0));
    let wait = wait.saturating_sub(started.elapsed());
    tokio::time::sleep(hooks.bound.unwrap_or(wait)).await;
    Ok(dates)
}

/// The job lock `backup` on a session of its own, and the `job` row of the command that holds it: `backup run`,
/// `backup verify` or `restore` (docs/spec/deploy.md#backup, "One writer at the target").
pub(crate) struct Lock {
    lock: JobLock,
    /// `None` for `restore`: its engines are empty, so there is no `job` table to write the row into yet.
    job: Option<i64>,
}

impl Lock {
    /// `by`: the command, as the busy message of another command names it, and `daily`: maintain runs it; `id`: the
    /// backup it works on.
    pub(crate) async fn take(
        store: &Store,
        wait: Duration,
        by: &str,
        daily: bool,
        id: &str,
        tag: Option<&str>,
    ) -> Result<Lock, Error> {
        let mut lock = Lock::bare(store, wait).await?;
        let pg = lock.pg();
        // Under the lock no restore runs, so a mark is of one that stopped: its record is a part of a backup, and no
        // backup of it may stand at the target as a whole one.
        if let Some(id) = restore::marked(pg).await? {
            return Err(Error::BackupRefused {
                reason: restore::stopped(&id),
                fix: restore::AGAIN.to_owned(),
            });
        }
        // A running row whose lock nobody held belongs to a dead process.
        let now = SystemTime::now();
        job::fail_running(pg, job::BACKUP, now).await?;
        let mut args = serde_json::json!({ "by": by, "id": id, "tag": tag });
        if daily {
            args["daily"] = true.into();
        }
        lock.job = Some(job::start(pg, job::BACKUP, &args, now).await?);
        Ok(lock)
    }

    /// The lock alone, with no `job` row.
    pub(crate) async fn bare(store: &Store, wait: Duration) -> Result<Lock, Error> {
        match JobLock::take_within(store, Key::BACKUP, wait).await? {
            Some(lock) => Ok(Lock { lock, job: None }),
            None => Err(busy(store.postgres(), wait).await),
        }
    }

    /// The backup of the `job` row becomes `id`: the busy message of another command and `status backup` name it.
    async fn works_on(&self, id: &str) -> Result<(), Error> {
        match self.job {
            Some(job) => job::backup_of(self.pg(), job, id).await,
            None => Ok(()),
        }
    }

    /// The session of the lock: the statements of the command that must run while it holds the lock.
    pub(crate) fn pg(&self) -> &tokio_postgres::Client {
        &self.lock.pg
    }

    /// The `job` row of the run gets its end with what `status` shows of it, from PostgreSQL alone: the `error`, what a
    /// verify `waits` for, the `room` of the target, and what the proofs say of the newest backup of `all`, the complete
    /// ones, newest last, which only a holder of this lock changes. The lock ends with the session.
    pub(crate) async fn end(
        self,
        error: Option<&Error>,
        waits: Option<&str>,
        room: Option<TargetRoom>,
        all: &[Manifest],
    ) -> Result<(), Error> {
        let Some(id) = self.job else {
            return Ok(());
        };
        let cycle = verify::cycle_of(self.pg(), all).await?;
        let said = error.map(|e| (e, e.to_string(), e.problem().fix));
        let error = said.as_ref().map(|(e, text, fix)| BackupError {
            text,
            fix,
            refused: matches!(e, Error::BackupRefused { .. }),
        });
        let end = BackupEnd {
            cycle,
            waits,
            room,
            error,
        };
        job::end_backup(self.pg(), id, SystemTime::now(), &end).await
    }
}

/// The holder of the job lock, from its running `job` row (docs/spec/cli.md#backup).
async fn busy(pg: &tokio_postgres::Client, wait: Duration) -> Error {
    let who = match job::holder(pg, job::BACKUP, SystemTime::now())
        .await
        .ok()
        .flatten()
    {
        Some(h) => {
            let by = h.by.as_deref().unwrap_or("a process");
            let (who, what) = if h.daily {
                let what = if by == job::BACKUP_RUN { "backup" } else { by };
                ("maintain", format!("daily {what}"))
            } else {
                (by, "backup".to_owned())
            };
            format!(
                "{who} holds the job lock backup ({what} {}, started {} UTC, {} min ago)",
                h.id.as_deref().unwrap_or_default(),
                h.started.as_deref().unwrap_or("?"),
                h.minutes.unwrap_or(0)
            )
        }
        None => "another process holds the job lock backup".to_owned(),
    };
    Error::BackupFailed {
        detail: format!(
            "the backup target is busy: {who}; waited {} s; nothing was written",
            wait.as_secs()
        ),
        fix: "run the same command again when it ends".to_owned(),
    }
}

/// What stands under `backups/` at the target.
#[derive(Debug, Default)]
pub(crate) struct Backups {
    /// The complete backups that this build reads, newest last (`Manifest::order`).
    pub(crate) all: Vec<Manifest>,
    /// Those whose manifest does not read, by id. They hold back no other backup: a person who restores can need just one
    /// of the others.
    pub(crate) unreadable: BTreeMap<String, Unreadable>,
    /// The folders with no manifest: those of backups that did not end.
    pub(crate) incomplete: Vec<String>,
}

impl Backups {
    pub(crate) async fn read(target: &Target) -> Result<Backups, Error> {
        let mut found = Backups::default();
        for id in target.children("backups").await? {
            match read_manifest(target, &id).await? {
                None => found.incomplete.push(id),
                Some(Ok(m)) => found.all.push(m),
                Some(Err(e)) => drop(found.unreadable.insert(id, e)),
            }
        }
        found.all.sort_by(|a, b| a.order().cmp(&b.order()));
        Ok(found)
    }

    /// The backup that `id` names: the one with this id, else the newest one with this tag (docs/spec/cli.md#backup). With
    /// none, exit 4; one whose manifest does not read is the error of it.
    pub(crate) fn named(&self, id: &str, target: &Target) -> Result<&Manifest, Error> {
        if let Some(e) = self.unreadable.get(id) {
            return Err(e.clone().into());
        }
        let tagged = |m: &&Manifest| m.tag.as_deref() == Some(id);
        self.all
            .iter()
            .find(|m| m.id == id)
            .or_else(|| self.all.iter().rev().find(tagged))
            .ok_or_else(|| Error::BackupNotFound {
                detail: format!("no complete backup {id} at {}", target.shown()),
                fix: "bigbrotr backup list names the complete backups".to_owned(),
            })
    }

    /// Says of each one that does not read that the command goes on without it.
    pub(crate) fn warn(&self) {
        for e in self.unreadable.values() {
            tracing::warn!("a backup is left out: {}", e.what());
        }
    }

    /// Every folder, also of a backup that does not read or did not end: each can have a `PROOF.json`.
    fn folders(&self) -> Vec<&str> {
        let all = self.all.iter().map(|m| m.id.as_str());
        let rest = self.unreadable.keys().chain(&self.incomplete);
        all.chain(rest.map(String::as_str)).collect()
    }
}

/// The folder `backups/<id>` holds a manifest, one that this build reads or another.
async fn taken(target: &Target, id: &str) -> Result<bool, Error> {
    Ok(target.get(&manifest_path(id)).await?.is_some())
}

fn manifest_path(id: &str) -> String {
    format!("backups/{id}/BACKUP.json")
}

/// The manifest of the folder `backups/<id>`; `None` for a folder with none.
async fn manifest_of(target: &Target, id: &str) -> Result<Option<Manifest>, Error> {
    let read = read_manifest(target, id).await?.transpose();
    read.map_err(Error::from)
}

/// `manifest_of`, with a file that is no manifest apart from a target that does not answer.
async fn read_manifest(
    target: &Target,
    id: &str,
) -> Result<Option<Result<Manifest, Unreadable>>, Error> {
    let Some(bytes) = target.get(&manifest_path(id)).await? else {
        return Ok(None);
    };
    let read = serde_json::from_slice(&bytes)
        .ok()
        .filter(|m: &Manifest| m.id == id && m.format == ManifestFormat::V1 && m.checked());
    if let Some(m) = read {
        return Ok(Some(Ok(m)));
    }
    // A build before 1.0.0 can write another form of the same document, and no build reads the form of another.
    let bigbrotr = serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .filter(|m| m["format"] == "bigbrotr.backup/1" && m["id"] == id)
        .and_then(|m| Some(m["bigbrotr"].as_str()?.to_owned()))
        .filter(|build| safe_segment(build));
    let id = id.to_owned();
    Ok(Some(Err(Unreadable { id, bigbrotr })))
}

/// A `BACKUP` of a killed run goes on in ClickHouse after its process and its job lock ended (measured on 26.8.59.11);
/// expiry waits until no `BACKUP` writes to the target, so it never deletes the files of a piece that ClickHouse still
/// writes. At `DRAIN_WAIT` the run stops before any write or delete.
async fn drain(store: &Store, target: &Target) -> Result<(), Error> {
    // `system.backups.name` is the destination as the statement wrote it: `S3(bb_backup, '<prefix>pieces/...')`.
    let head = target.clickhouse("");
    let head = head.trim_end_matches("')");
    let started = Instant::now();
    loop {
        let writing: u64 = store
            .clickhouse()
            .query("SELECT count() FROM system.backups WHERE status = 'CREATING_BACKUP' AND startsWith(name, ?)")
            .bind(head)
            .fetch_one()
            .await
            .map_err(ch_error("read system.backups"))?;
        if writing == 0 {
            return Ok(());
        }
        if started.elapsed() >= DRAIN_WAIT {
            return Err(Error::BackupFailed {
                detail: format!(
                    "{writing} BACKUP statements of an earlier run still write to the target after {} s; nothing was \
                     written or deleted",
                    DRAIN_WAIT.as_secs()
                ),
                fix: "retry when it ends: SELECT name, status FROM system.backups".to_owned(),
            });
        }
        tokio::time::sleep(DRAIN_POLL).await;
    }
}

/// Retention (docs/spec/deploy.md#backup): the manifests outside the kept set first, then the folders of backups that
/// never wrote their manifest, then every piece that no kept manifest names. A backup of the kept time whose manifest does
/// not read holds each piece that it can name.
/// A run whose target went to another installation removes nothing more: the file of the owner is read again before each
/// delete.
async fn expire(
    target: &Target,
    own: &Own,
    cutoff: &str,
    lock: &Lock,
    hooks: &mut Hooks<'_, Point>,
) -> Result<Expired, Error> {
    let found = Backups::read(target).await?;
    let kept = manifest::kept(&found.all, cutoff, &verify::passed(lock.pg()).await?);
    let (stay, go): (Vec<&Manifest>, Vec<&Manifest>) =
        found.all.iter().partition(|m| kept.contains(&m.id));
    // Of a backup that does not read only the time is known, by its id. With none that reads, the last of them stays at any
    // age, as the newest complete one does (`manifest::kept`): the run in hand has no manifest yet, and can fail.
    let last = found.unreadable.keys().last();
    let last = last.filter(|_| found.all.is_empty());
    let (held, old): (Vec<&String>, Vec<&String>) = found
        .unreadable
        .keys()
        .partition(|id| id.as_str() >= cutoff || Some(*id) == last);
    let go: Vec<&String> = go.iter().map(|m| &m.id).chain(old).collect();
    let mut done = Expired::default();
    if !go.is_empty() {
        keep_proofs(target, own, &found, &stay).await?;
    }
    for id in go {
        own.still(target).await?;
        remove_backup(target, id).await?;
        done.backups += 1;
        hooks.reached(|&at| at == Point::Removed).await;
    }
    for id in &found.incomplete {
        own.still(target).await?;
        if target.remove(&format!("backups/{id}")).await? {
            done.incomplete += 1;
        }
    }
    let needed = manifest::needed(stay);
    let unknown = held.last();
    for table in target.children("pieces").await? {
        for partition in target.children(&format!("pieces/{table}")).await? {
            for id in target
                .children(&format!("pieces/{table}/{partition}"))
                .await?
            {
                let piece = manifest::piece_path(&table, &partition, &id);
                // A backup names pieces of its own time and older ones: what a newer one wrote, `unknown` does not name.
                if needed.contains(&piece) || unknown.is_some_and(|unknown| id <= **unknown) {
                    continue;
                }
                own.still(target).await?;
                if target.remove(&piece).await? {
                    done.pieces += 1;
                }
            }
        }
    }
    Ok(done)
}

/// Writes beside each backup that stays (`stay`) what is known of its pieces, before the backups that hold a part of that
/// knowledge go. A target that takes no file does not hold up the expiry, which gives it room: the pieces are proven again
/// at their turn.
async fn keep_proofs(
    target: &Target,
    own: &Own,
    found: &Backups,
    stay: &[&Manifest],
) -> Result<(), Error> {
    let known = Proofs::read(target, &found.folders(), unix_ms(SystemTime::now())).await?;
    own.still(target).await?;
    for m in stay {
        if let Err(e) = known.write(target, m).await {
            tracing::warn!(backup = m.id, error = %e, "the target took no PROOF.json: some proofs are lost with an old backup");
            break;
        }
    }
    Ok(())
}

/// The manifest goes first: a crash after it leaves a folder that the next run sees as incomplete.
async fn remove_backup(target: &Target, id: &str) -> Result<(), Error> {
    let folder = format!("backups/{id}");
    target.delete(&manifest_path(id)).await?;
    target.remove(&folder).await.map(drop)
}

async fn backup(
    store: &Store,
    target: &Target,
    run: &Run,
    Dates {
        id,
        cutoff,
        cutoff_later,
    }: &Dates,
    own: &Own,
    going: &mut Going<'_, '_>,
) -> Result<(RunDoc, Vec<Manifest>), Error> {
    let lock = going.lock;
    let ch = store.clickhouse();
    target.write_collection(ch).await?;
    drain(store, target).await?;
    let record: String = ch
        .query("SELECT currentDatabase()")
        .fetch_one()
        .await
        .map_err(ch_error("read the name of the database"))?;
    let expiry_before = expire(target, own, cutoff, lock, going.hooks).await?;
    let found = Backups::read(target).await?;
    found.warn();
    if taken(target, id).await? {
        return Err(Error::BackupFailed {
            detail: format!(
                "backup {id} exists at the target: one backup per minute; nothing was written"
            ),
            fix: "run it again in a minute".to_owned(),
        });
    }
    let newest = found.all.last();
    let proofs = Proofs::read(target, &found.folders(), unix_ms(SystemTime::now())).await?;

    let (postgres, files, (pg_schema, pg_files), cut) =
        copy_postgres(lock.pg(), target, id).await?;
    going.moved().await;
    // The pieces of the backups before this one, by one listing: a partition whose piece lost a file is copied whole.
    let there = Pieces::read(target).await?;
    let Copied {
        tables,
        entries,
        files: piece_files,
        written,
    } = copy_clickhouse(
        store,
        (target, run.s3_tries),
        &Ids::new(&record),
        id,
        Last {
            newest,
            there: &there,
            proofs: &proofs,
        },
        going,
    )
    .await?;

    let mut config = Vec::new();
    let mut config_bytes = 0;
    for file in &run.config {
        let rel = format!("config/{}", file.name);
        config_bytes += u64::try_from(file.bytes.len()).unwrap_or(u64::MAX);
        target
            .put(&format!("backups/{id}/{rel}"), file.bytes.clone())
            .await?;
        config.push(rel);
    }
    let ch_schema: u32 = ch
        .query("SELECT max(version) FROM schema_migrations")
        .fetch_one()
        .await
        .map_err(ch_error("read the ClickHouse ledger"))?;
    let ch_files: Vec<String> = ch
        .query("SELECT CAST(sha256 AS String) FROM schema_migrations ORDER BY version")
        .fetch_all()
        .await
        .map_err(ch_error("read the ClickHouse ledger"))?;
    let named: BTreeSet<&str> = entries.iter().map(|e| e.piece.as_str()).collect();
    let pieces_shared = entries
        .iter()
        .filter(|e| !e.piece.ends_with(&format!("/{id}")))
        .count();
    let manifest = Manifest {
        format: ManifestFormat::V1,
        id: id.to_owned(),
        number: newest.map_or(1, |m| m.number.saturating_add(1)),
        tag: run.tag.clone(),
        installation: own.id.clone(),
        bigbrotr: env!("CARGO_PKG_VERSION").to_owned(),
        database: record,
        bytes_written: written + postgres.bytes + config_bytes,
        rebuilt_bytes: disk::rebuilt_bytes(store).await?,
        schema: manifest::SchemaVersions {
            clickhouse: ch_schema,
            postgres: pg_schema,
        },
        schema_files: manifest::SchemaFiles {
            clickhouse: ch_files,
            postgres: pg_files,
        },
        epoch: cut,
        tables: entries.clone(),
        files: piece_files,
        postgres: files,
        config: config.clone(),
    };
    // The pieces that this backup shares are proven as they were, also once the backup that proved them is gone.
    own.still(target).await?;
    proofs.write(target, &manifest).await?;
    let json = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| failed(format!("the manifest cannot be written: {e}")))?;
    target.put(&manifest_path(id), json).await?;

    // After the manifest: a run that stops before it leaves the marks, and the next one starts the new bases again.
    let (names, partitions): (Vec<&str>, Vec<&str>) = entries
        .iter()
        .map(|e| (e.table.as_str(), e.partition.as_str()))
        .unzip();
    backup_proof::end_marks(lock.pg(), (&names, &partitions)).await?;
    going.moved().await;
    let expiry_after = expire(target, own, cutoff, lock, going.hooks).await?;
    let mut existing = found.all;
    existing.push(manifest.clone());
    let proven = verify::passed(lock.pg()).await?;
    let times = (cutoff_later.as_str(), run.keep_days);
    let room = room::of(store, target, &existing, times, &proven).await?;
    let doc = RunDoc {
        format: RunFormat::V1,
        ok: true,
        id: id.to_owned(),
        tag: run.tag.clone(),
        target: target.shown().to_owned(),
        expiry_before,
        postgres,
        tables,
        config,
        pieces: u64::try_from(named.len()).unwrap_or(u64::MAX),
        pieces_shared: u64::try_from(pieces_shared).unwrap_or(u64::MAX),
        bytes_written: manifest.bytes_written,
        expiry_after,
        unreadable: found.unreadable.into_values().rev().collect(),
        room,
        elapsed_s: 0,
    };
    Ok((doc, existing))
}

/// Returns when each epoch that the journal of live holds now has left it. A stop of the host can have taken their rows from
/// ClickHouse, and collect, which alone writes them again, holds its lock long before it has done so; a copy of `batch` made
/// meanwhile would say for good that the record has them. Refused with no collect, and after `SENT_AGAIN`.
async fn sent_again(pg: &tokio_postgres::Client) -> Result<(), Error> {
    let started = Instant::now();
    let held = live_journal::list(pg).await?;
    let Some(last) = held.last().map(|h| h.epoch) else {
        return Ok(());
    };
    loop {
        let oldest = live_journal::unsynced(pg).await?.oldest;
        // Later epochs have higher numbers.
        if oldest.is_none_or(|n| u64::try_from(n).is_ok_and(|n| n > last)) {
            return Ok(());
        }
        if !lock::held(pg, &Key::COLLECT).await? {
            return Err(Error::BackupRefused {
                reason: "collect has stopped with events that only PostgreSQL has for certain: its next start writes \
                         them to ClickHouse again"
                    .to_owned(),
                fix: "docker compose up -d --no-recreate collect".to_owned(),
            });
        }
        if started.elapsed() >= SENT_AGAIN {
            return Err(Error::BackupRefused {
                reason: format!(
                    "collect has not put every event of before on the disk of ClickHouse after {} s: it writes them \
                     again after a stop of the host, or the disk is slow",
                    SENT_AGAIN.as_secs()
                ),
                fix: "run the same command again when bigbrotr status shows no problem of the disk"
                    .to_owned(),
            });
        }
        tokio::time::sleep(DRAIN_POLL).await;
    }
}

/// The longest wait for live to put its epochs on the disk (start value): six times what its journal holds on a good disk.
const SENT_AGAIN: Duration = Duration::from_secs(60);

/// The PostgreSQL tables that no backup holds. `part_snapshot`: its block ranges are those of this ClickHouse, and
/// `RESTORE` gives each part new block numbers, so on another host `doctor` would take every range for a lost part.
/// `live_journal`: what a sync of this disk has not covered yet; the pieces of the backup have those rows, as each backup
/// waits until collect has written what a stop can have taken (`sent_again`).
const NOT_COPIED: [&str; 2] = ["part_snapshot", "live_journal"];

/// The text of a table that goes into one part of its file (start value). maintain, whose part of the memory is 64 MiB,
/// holds one of them, whatever the rows of the table.
const COPY_PART: usize = 4 << 20;

/// What a backup has of PostgreSQL, all from one instant.
type PostgresCopy = (
    PostgresDone,
    Vec<PostgresFile>,
    // the version of the ledger, and its fingerprints by version
    (u32, Vec<String>),
    manifest::Cut,
);

/// `copy_tables` in one `REPEATABLE READ READ ONLY` transaction. It ends on an error too: the end of the run writes its
/// `job` row in this session, the one of the lock.
async fn copy_postgres(
    pg: &tokio_postgres::Client,
    target: &Target,
    id: &str,
) -> Result<PostgresCopy, Error> {
    pg.batch_execute("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
        .map_err(pg_error("begin the PostgreSQL copy"))?;
    let copied = copy_tables(pg, target, id).await;
    // A broken transaction ends with COMMIT as with ROLLBACK, and nothing was written.
    let ended = pg.batch_execute("COMMIT").await;
    let copied = copied?;
    ended.map_err(pg_error("end the PostgreSQL copy"))?;
    Ok(copied)
}

/// Every table of the PostgreSQL database but `NOT_COPIED`, `COPY ... TO STDOUT` in text format, with the ledger and the
/// last acknowledged epoch.
async fn copy_tables(
    pg: &tokio_postgres::Client,
    target: &Target,
    id: &str,
) -> Result<PostgresCopy, Error> {
    let tables: Vec<String> = pg
        .query(
            "SELECT tablename::text FROM pg_tables WHERE schemaname = current_schema() AND tablename <> ALL($1) ORDER BY 1",
            &[&NOT_COPIED.as_slice()],
        )
        .await
        .map_err(pg_error("list the PostgreSQL tables"))?
        .iter()
        .map(|r| r.get(0))
        .collect();
    let schema: i32 = pg
        .query_one(
            "SELECT coalesce(max(version), 0) FROM schema_migrations",
            &[],
        )
        .await
        .map_err(pg_error("read the PostgreSQL ledger"))?
        .get(0);
    let schema_files: Vec<String> = pg
        .query(
            "SELECT sha256::text FROM schema_migrations ORDER BY version",
            &[],
        )
        .await
        .map_err(pg_error("read the PostgreSQL ledger"))?
        .iter()
        .map(|r| r.get(0))
        .collect();
    // A lane can have an epoch with no journal row in this copy, that is sealed on the day of its last `batch` row, while
    // the other lane is a day ahead: it has no number yet, or, in `bulk`, its number and not yet the row. The bodies of
    // that epoch are repaired only from the older day on.
    let cut = pg
        .query_opt(
            "SELECT epoch, least(ins, ( \
               SELECT min(top.ins) FROM unnest(ARRAY['live', 'bulk']) AS lane (name), LATERAL \
                 (SELECT b.ins FROM batch AS b WHERE b.writer = lane.name ORDER BY b.epoch DESC LIMIT 1) AS top \
               WHERE NOT (SELECT clean FROM collect_stop WHERE id = 1))) \
             FROM batch ORDER BY epoch DESC LIMIT 1",
            &[],
        )
        .await
        .map_err(pg_error("read the last acknowledged epoch"))?;
    let mut done = PostgresDone::default();
    let mut files = Vec::new();
    for table in tables {
        if !safe_segment(&table) {
            return Err(failed(format!(
                "the PostgreSQL table {table:?} has a name no file can take"
            )));
        }
        let at = format!("copy the PostgreSQL table {table}");
        let stream = pg
            .copy_out(&format!("COPY \"{table}\" TO STDOUT"))
            .await
            .map_err(pg_error(at.clone()))?;
        let mut stream = std::pin::pin!(stream);
        let mut copy = PostgresFile {
            file: format!("postgres/{table}.copy.zst"),
            table,
            rows: 0,
            parts: 0,
            bytes: 0,
            blake3: String::new(),
        };
        let path = format!("backups/{id}/{}", copy.file);
        let mut hash = blake3::Hasher::new();
        let mut raw = Vec::new();
        let mut is_end = false;
        while !is_end {
            match stream.next().await {
                Some(chunk) => raw.extend_from_slice(&chunk.map_err(pg_error(at.clone()))?),
                None => is_end = true,
            }
            if !is_end && raw.len() < COPY_PART {
                continue;
            }
            // The text format ends each row with a newline and writes a newline in a value as \n.
            let rows = raw.iter().filter(|b| **b == b'\n').count();
            let packed = zstd::encode_all(raw.as_slice(), 0)
                .map_err(|e| failed(format!("compress the copy of {}: {e}", copy.table)))?;
            raw.clear();
            hash.update(&packed);
            copy.rows += u64::try_from(rows).unwrap_or(u64::MAX);
            copy.bytes += u64::try_from(packed.len()).unwrap_or(u64::MAX);
            copy.parts += 1;
            target.put(&part_path(&path, copy.parts), packed).await?;
        }
        copy.blake3 = hash.finalize().to_hex().to_string();
        done.tables += 1;
        done.rows += copy.rows;
        done.bytes += copy.bytes;
        files.push(copy);
    }
    let cut = manifest::Cut {
        last_acked: cut.as_ref().map(|r| r.get(0)),
        insert_day: cut.as_ref().map(|r| r.get(1)),
    };
    Ok((
        done,
        files,
        (u32::try_from(schema).unwrap_or(0), schema_files),
        cut,
    ))
}

/// One active partition of a record table now.
#[derive(Debug, clickhouse::Row, Deserialize)]
struct Partition {
    partition_id: String,
    /// The highest block number of its parts.
    top: i64,
    /// `hash_of_all_files` of each of its parts.
    parts: Vec<String>,
}

/// What a new backup knows of those at the target.
struct Last<'a> {
    /// The newest complete backup.
    newest: Option<&'a Manifest>,
    there: &'a Pieces,
    proofs: &'a Proofs,
}

/// What the copy of the record tables did.
struct Copied {
    tables: Vec<TableDone>,
    /// The manifest entries.
    entries: Vec<TableEntry>,
    /// The files of each piece that the entries name.
    files: BTreeMap<String, PieceWritten>,
    /// The bytes that the `BACKUP`s of this run wrote.
    written: u64,
}

/// The active parts of the record tables: those on the storage policy record, and the ledger, so a restore brings its
/// migrations. Not the `<table>_next` of a removal of months (`prune::present`), which is no table of the record.
const RECORD_PARTS: &str = "FROM system.parts \
     WHERE database = currentDatabase() AND active AND table IN ( \
         SELECT name FROM system.tables WHERE database = currentDatabase() \
         AND (storage_policy = 'record' AND NOT endsWith(name, '_next') OR name = 'schema_migrations'))";

/// What a removal of months writes before it takes the first row (docs/spec/data.md#prune-stats): copied last, as it is
/// after the second read of the partitions. So a backup without the month has its row of `prune_log` and the copy of its
/// statistics. The row first: a removal writes it after the copy.
const OF_REMOVALS: [&str; 2] = ["prune_log", "prune_stats"];

/// The tables of the record that hold a part, in the order of the copy (`ORDER`), then `OF_REMOVALS`: a removal can write
/// their first row while the run copies.
async fn tables_in_order(ch: &Client) -> Result<Vec<String>, Error> {
    let mut tables: Vec<String> = ch
        .query(&format!(
            "SELECT DISTINCT table {RECORD_PARTS} ORDER BY table"
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the tables of system.parts"))?;
    tables.retain(|table| !OF_REMOVALS.contains(&table.as_str()));
    tables.sort_by_key(|table| ORDER.iter().position(|t| t == table).unwrap_or(ORDER.len()));
    tables.extend(OF_REMOVALS.map(str::to_owned));
    Ok(tables)
}

/// The second read of the partitions: the lowest block number of the parts of each one, by its table and its id.
async fn lowest_blocks(ch: &Client) -> Result<BTreeMap<(String, String), i64>, Error> {
    let read: Vec<(String, String, i64)> = ch
        .query(&format!(
            "SELECT table, partition_id, min(min_block_number) {RECORD_PARTS} GROUP BY table, partition_id"
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the partitions of system.parts again"))?;
    let key = |(table, partition, low)| ((table, partition), low);
    Ok(read.into_iter().map(key).collect())
}

/// What the parts of a partition hold, by the hash of the files of each (`hash_of_all_files`): the same for the same
/// parts under other names, on another host, and at another time (docs/spec/deploy.md#backup-changed).
fn content<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    let mut parts: Vec<&str> = parts.into_iter().collect();
    parts.sort_unstable();
    let mut hash = blake3::Hasher::new();
    for part in parts {
        hash.update(part.as_bytes()).update(b"\n");
    }
    hash.finalize().to_hex().to_string()
}

/// Each partition of each record table: the same piece as the newest complete manifest, or a `BACKUP` as a base or an
/// increment on that manifest's piece. A piece of that manifest that lacks a file at the target (`there`) is no part of
/// this backup: its partition gets a new base (docs/spec/deploy.md#backup, "The files of a piece").
///
/// `rows` of a copied partition is the rows of the parts that its piece holds (`copy_piece`), never a count of the
/// table: the table changes under the run, in both directions. An uncopied partition keeps the entry it names again.
///
/// `prune` and `keep` hold another lock, so a partition can go while the run copies: after the read of the parts of its
/// table (its `BACKUP` then passes and copies nothing, measured, or, unchanged, its old piece holds a pruned month). So
/// the partitions are read again after their last `BACKUP`, and an entry stays only when a part that the first read saw, or
/// a merge or mutation of one, is still active. A drop takes every part, and a part written after it has a higher block
/// number (measured: 1 to 3 before, 6 after), so a partition that was dropped and got a row again leaves this manifest
/// too; the next run copies it as a base. A drop after the second read leaves a named piece that holds its rows.
/// `OF_REMOVALS` come after that read.
async fn copy_clickhouse(
    store: &Store,
    to @ (target, _): (&Target, u32),
    ids: &Ids,
    id: &str,
    Last {
        newest,
        there,
        proofs,
    }: Last<'_>,
    going: &mut Going<'_, '_>,
) -> Result<Copied, Error> {
    let ch = store.clickhouse();
    // By partition, whether it is the record that is bad there: a new base would be a copy of the same damage, each day.
    let bad: BTreeMap<(String, String), bool> = store
        .postgres()
        .query(
            "SELECT tbl, partition, record_bad AND NOT chain_bad FROM backup_proof WHERE chain_bad OR record_bad",
            &[],
        )
        .await
        .map_err(pg_error("read backup_proof"))?
        .iter()
        .map(|r| ((r.get(0), r.get(1)), r.get(2)))
        .collect();
    // Before the parts are read: a compaction that ends after this read is one for the next backup.
    let compacted: BTreeMap<(String, String), i64> = repeats::list(store.postgres())
        .await?
        .into_iter()
        .filter_map(|r| {
            let at = unix_ms(r.compacted_at?);
            Some(((r.table.as_str().to_owned(), r.part.to_string()), at))
        })
        .collect();
    let last = manifest::entries(newest);
    let mut files = newest.map_or_else(BTreeMap::new, |m| m.files.clone());
    let mut tops: BTreeMap<(String, String), i64> = BTreeMap::new();

    let mut tables = Vec::new();
    let mut entries = Vec::new();
    let mut written = 0;
    let mut lowest = BTreeMap::new();
    for table in tables_in_order(ch).await? {
        if table == OF_REMOVALS[0] {
            lowest = lowest_blocks(ch).await?;
            going.hooks.reached(|&at| at == Point::Checked).await;
        }
        let parts: Vec<Partition> = ch
            .query(
                "SELECT partition_id, max(max_block_number) AS top, groupArray(hash_of_all_files) AS parts \
                 FROM system.parts WHERE database = currentDatabase() AND active AND table = ? \
                 GROUP BY partition_id ORDER BY partition_id",
            )
            .bind(&table)
            .fetch_all()
            .await
            .map_err(ch_error(format!("read the parts of {table}")))?;
        going
            .hooks
            .reached(|at| matches!(at, Point::Listed(t) if *t == table))
            .await;
        if parts.is_empty() {
            continue;
        }
        let mut done = TableDone {
            table: table.clone(),
            partitions: 0,
            bases: Vec::new(),
            increments: Vec::new(),
        };
        for p in parts {
            if !safe_segment(&table) || !safe_segment(&p.partition_id) {
                return Err(failed(format!(
                    "the partition {:?} of {table:?} has a name no folder can take",
                    p.partition_id
                )));
            }
            let key = (table.clone(), p.partition_id.clone());
            tops.insert(key.clone(), p.top);
            let of = Of {
                table: &table,
                partition: &p.partition_id,
            };
            let piece = manifest::piece_path(&table, &p.partition_id, id);
            let compacted_ms = compacted.get(&key).copied();
            let named = last.get(&key);
            let missing = named.zip(newest).and_then(|(e, m)| there.missing(m, e));
            if let Some(what) = &missing {
                tracing::warn!(
                    table,
                    partition = p.partition_id,
                    "the newest backup lost a part of this partition, which this backup copies whole: {what}"
                );
            }
            let same =
                named.is_some_and(|e| e.content == content(p.parts.iter().map(String::as_str)));
            let failed = match bad.get(&key) {
                Some(of_the_record) => !of_the_record,
                None => named.is_some_and(|e| proofs.doubted(e)),
            };
            let leaves_chain = failed
                || missing.is_some()
                || named.is_some_and(|e| e.compacted_ms != compacted_ms);
            let choice = manifest::choose(named, same, leaves_chain);
            let (base, chain) = match choice {
                // Not copied: the entry of the newest manifest again, with the rows of its piece.
                Choice::Same => {
                    entries.extend(named.cloned());
                    continue;
                }
                Choice::Increment { base, chain } => match newest {
                    Some(m) if files::list_is_whole(target, m, &base).await? => (Some(base), chain),
                    _ => (None, Vec::new()),
                },
                Choice::Base => (None, Vec::new()),
            };
            going.after_live(store).await;
            let copied = match copy_piece(store, to, ids, of, &piece, base.as_deref(), going).await
            {
                // The named base is gone at the target: a piece that cannot chain starts a new base.
                Err(Error::ClickHouse { source, .. })
                    if base.is_some() && source.to_string().contains("BACKUP_NOT_FOUND") =>
                {
                    target.remove(&piece).await?;
                    None
                }
                copied => Some(copied?),
            };
            let (copied, chain) = match copied {
                Some(copied) => (copied, chain),
                None => {
                    let base = copy_piece(store, to, ids, of, &piece, None, going).await?;
                    (base, Vec::new())
                }
            };
            if chain.is_empty() {
                done.bases.push(p.partition_id.clone());
            } else {
                done.increments.push(p.partition_id.clone());
            }
            going.moved().await;
            written += copied.written;
            files.insert(piece.clone(), copied.files);
            entries.push(TableEntry {
                table: table.clone(),
                partition: p.partition_id,
                rows: copied.rows,
                bytes: copied.bytes,
                content: copied.content,
                compacted_ms,
                piece,
                chain,
            });
        }
        tables.push(done);
    }

    let stays = |table: &str, partition: &str| {
        let key = (table.to_owned(), partition.to_owned());
        OF_REMOVALS.contains(&table)
            || matches!((lowest.get(&key), tops.get(&key)), (Some(low), Some(top)) if low <= top)
    };
    entries.retain(|e| stays(&e.table, &e.partition));
    let named: BTreeSet<&String> = manifest::pieces_of(&entries).collect();
    files.retain(|piece, _| named.contains(piece));
    for done in &mut tables {
        done.bases.retain(|p| stays(&done.table, p));
        done.increments.retain(|p| stays(&done.table, p));
        let named = entries.iter().filter(|e| e.table == done.table).count();
        done.partitions = u64::try_from(named).unwrap_or(u64::MAX);
    }
    Ok(Copied {
        tables,
        entries,
        files,
        written,
    })
}

/// The partition that a statement copies.
#[derive(Clone, Copy)]
struct Of<'a> {
    table: &'a str,
    partition: &'a str,
}

/// How often a partition is copied before the run gives up, when its parts change so fast that the rows of one part
/// of the piece are not known (`Parts`).
const COPY_TRIES: usize = 3;

/// How often the parts are read while a `BACKUP` runs (start value): far below the time that a replaced part stays in
/// `system.parts`, the `old_parts_lifetime` of the engine (8 min).
const PARTS_EVERY: Duration = Duration::from_secs(2);

/// What one partition gave.
struct Piece {
    /// The rows that a restore of the piece with its chain gives.
    rows: u64,
    /// What its parts hold (`content`).
    content: String,
    /// The bytes of the partition, its chain included.
    bytes: u64,
    /// The bytes that its `BACKUP`s wrote at the target.
    written: u64,
    /// The files that the target holds of the piece.
    files: PieceWritten,
}

/// One partition copied to `piece`, chained on `base`, with the rows of the piece, and nothing of it restored
/// (docs/spec/deploy.md#backup, "The rows of a piece"): `.backup` of the piece names its parts, and a part never
/// changes, so its rows are those that ClickHouse gives for that part before, during or after the `BACKUP`. A part that
/// is in no read was written and replaced between two of them: the partition is copied again.
async fn copy_piece(
    store: &Store,
    to @ (target, _): (&Target, u32),
    ids: &Ids,
    p: Of<'_>,
    piece: &str,
    base: Option<&str>,
    going: &mut Going<'_, '_>,
) -> Result<Piece, Error> {
    let mut written = 0;
    for _ in 0..COPY_TRIES {
        let mut parts = Parts::default();
        parts.read(store, ids, p).await?;
        let mut copy = Box::pin(backup_piece(store, to, ids, p, piece, base));
        let sizes = loop {
            match tokio::time::timeout(PARTS_EVERY, &mut copy).await {
                Ok(sizes) => break sizes?,
                // A read that fails ends no copy: the next one, or the one after the copy, gives the same parts.
                Err(_) => {
                    drop(parts.read(store, ids, p).await);
                    going.look(store).await;
                }
            }
        };
        written += sizes.compressed_size;
        going
            .hooks
            .reached(|at| matches!(at, Point::Copied(t) if *t == p.table))
            .await;
        let (list, hash) = List::new(target, piece).await?;
        let named: BTreeSet<String> = list.parts().map(str::to_owned).collect();
        let mut whole_of = parts.of(&named);
        if whole_of.is_none() {
            parts.read(store, ids, p).await?;
            whole_of = parts.of(&named);
        }
        if let Some((rows, content)) = whole_of {
            return Ok(Piece {
                rows,
                content,
                bytes: sizes.total_size,
                written,
                files: PieceWritten {
                    files: whole(target, piece, sizes).await?,
                    list: hash,
                },
            });
        }
        target.remove(piece).await?;
    }
    Err(failed(format!(
        "the partition {} of {} was copied {COPY_TRIES} times, and each time a part of it was replaced before its rows \
         were read",
        p.partition, p.table
    )))
}

/// The files of the piece that `BACKUP` just wrote, once the target lists every one of them: their number and their bytes
/// are those that ClickHouse says it wrote. A target that kept less took the backup and lost it.
async fn whole(target: &Target, piece: &str, sizes: Sizes) -> Result<PieceFiles, Error> {
    let there = Pieces::one(target, piece).await?;
    // `.backup`, the list of the files, is no entry.
    let entries = sizes.num_entries + 1;
    there
        .filter(|f| (f.files, f.bytes) == (entries, sizes.compressed_size))
        .ok_or_else(|| {
            failed(format!(
                "the target did not keep what ClickHouse wrote as {piece}: {entries} files of {} bytes together",
                sizes.compressed_size
            ))
        })
}

/// The rows that a query sees of each part of a partition, and `hash_of_all_files` of it, by the name of the part. The
/// name of a part is that of one content for ever: a merge, a mutation and a lightweight `DELETE` write a part of another
/// name.
#[derive(Default)]
struct Parts(BTreeMap<String, (u64, String)>);

impl Parts {
    /// Adds the parts of `p` that `system.parts` has now. An inactive part counts too: ClickHouse keeps a part that a
    /// `BACKUP` reads until it has copied that part, and any for `old_parts_lifetime`. The rows of a part under a
    /// lightweight `DELETE` still count the hidden ones, so its mask is read, which only an active part allows.
    async fn read(&mut self, store: &Store, ids: &Ids, p: Of<'_>) -> Result<(), Error> {
        let ch = store.clickhouse();
        let at = || {
            ch_error(format!(
                "read the parts of {} partition {}",
                p.table, p.partition
            ))
        };
        let parts: Vec<(String, u64, String, bool, bool)> = ch
            .query(
                "SELECT name, rows, hash_of_all_files, active = 1, has_lightweight_delete = 1 FROM system.parts \
                 WHERE database = currentDatabase() AND table = ? AND partition_id = ?",
            )
            .bind(p.table)
            .bind(p.partition)
            .fetch_all()
            .await
            .map_err(at())?;
        let mut masked = BTreeMap::new();
        for (name, rows, hash, active, hides) in parts {
            if !hides {
                self.0.insert(name, (rows, hash));
            } else if active && !self.0.contains_key(&name) {
                masked.insert(name, hash);
            }
        }
        if masked.is_empty() {
            return Ok(());
        }
        // The mask is a column of the part. Without `apply_deleted_mask = 0` a part whose every row is hidden gives no
        // row here, as a part that is gone.
        let mask = bulk::limited(ch).query(&format!(
            "SELECT _part, countIf(_row_exists) FROM {} WHERE _part IN ? GROUP BY _part \
             SETTINGS apply_deleted_mask = 0",
            p.table
        ));
        let seen: Vec<(String, u64)> = ids
            .tag(mask, "backup")
            .bind(masked.keys().collect::<Vec<_>>())
            .fetch_all()
            .await
            .map_err(at())?;
        for (name, rows) in seen {
            if let Some(hash) = masked.remove(&name) {
                self.0.insert(name, (rows, hash));
            }
        }
        Ok(())
    }

    /// The rows of the parts `named` together, and their content; `None` when one of them was not read.
    fn of(&self, named: &BTreeSet<String>) -> Option<(u64, String)> {
        let parts: Vec<&(u64, String)> = named
            .iter()
            .map(|name| self.0.get(name))
            .collect::<Option<_>>()?;
        let rows = parts.iter().map(|(rows, _)| rows).sum();
        Some((rows, content(parts.iter().map(|(_, hash)| hash.as_str()))))
    }
}

/// The sizes of one `BACKUP` as `system.backups` gives them.
#[derive(Clone, Copy, Debug, Default, clickhouse::Row, Deserialize)]
struct Sizes {
    /// Every file that a restore of the piece reads, the files of its base included: the bytes of the partition.
    total_size: u64,
    /// The bytes that this `BACKUP` wrote at the target.
    compressed_size: u64,
    /// The files that it wrote, `.backup` not counted.
    num_entries: u64,
}

/// One `BACKUP` of the partition `p` to `piece`, chained on `base`, with a bulk id (`ids`), so maintain can cancel it.
async fn backup_piece(
    store: &Store,
    (target, tries): (&Target, u32),
    ids: &Ids,
    p: Of<'_>,
    piece: &str,
    base: Option<&str>,
) -> Result<Sizes, Error> {
    let base = base.map_or_else(String::new, |b| {
        format!(", base_backup = {}", target.clickhouse(b))
    });
    let at = || ch_error(format!("BACKUP of {} partition {}", p.table, p.partition));
    let destination = target.clickhouse(piece);
    let ch = store.clickhouse();
    ids.tag(
        ch.query(&format!(
            "BACKUP TABLE {} PARTITION ID '{}' TO {destination} SETTINGS {}{base}",
            p.table,
            p.partition,
            s3_tries(tries)
        )),
        "backup",
    )
    .execute()
    .await
    .map_err(|source| {
        if of_target(&source) {
            Error::BackupFailed {
                detail: format!(
                    "the target did not take the partition {}/{}: {source}",
                    p.table, p.partition
                ),
                fix: "bigbrotr backup list: it reads the target; when it answers, run the same command again"
                    .to_owned(),
            }
        } else {
            at()(source)
        }
    })?;
    // The piece folder holds the backup id of this run, so the newest created row of its name is this `BACKUP`.
    ch.query(
        "SELECT total_size, compressed_size, num_entries FROM system.backups WHERE name = ? AND status = 'BACKUP_CREATED' \
         ORDER BY end_time DESC LIMIT 1",
    )
    .bind(&destination)
    .fetch_one::<Sizes>()
    .await
    .map_err(at())
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{
        O_NONBLOCK, SAME_FS_SLACK, Target, credentials_in, install_files, one_file_system,
        open_nonblocking, read_checked,
    };
    use crate::Error;

    /// Credentials of the right form, whose secret is a marker that no refusal may hold.
    const MARKED: &[u8] = b"key-id s3cret-marker\n";

    /// A new empty folder of the test `name`.
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "bigbrotr-credentials-{}-{name}",
            std::process::id()
        ));
        // A folder of an earlier process with the same id, which failed before its end.
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// `bytes` as the file `name` of `dir`, with `mode`.
    fn file(dir: &Path, name: &str, bytes: &[u8], mode: u32) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        std::fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
        path
    }

    /// A FIFO at `path`, made by mkfifo(1): std makes none, and the workspace forbids the unsafe of a `libc` call.
    fn mkfifo(path: &Path) {
        let made = std::process::Command::new("mkfifo")
            .arg(path)
            .status()
            .unwrap();
        assert!(made.success(), "mkfifo: {made}");
    }

    /// The rule of the refusal `read` of the credentials file `path`: exit 2, a text that names the file and holds no
    /// byte of it. Text that was used is never printed.
    fn rule(path: &Path, read: Result<String, Error>) -> String {
        let Err(e) = read else {
            panic!("{}: used", path.display())
        };
        assert_eq!(e.exit_code(), 2, "{e}");
        let text = e.to_string();
        assert!(
            !text.contains("s3cret") && !format!("{e:?}").contains("s3cret"),
            "{}: the error holds a byte of the file",
            path.display()
        );
        let head = format!("the backup credentials file {}: ", path.display());
        text.strip_prefix(&head)
            .and_then(|rest| rest.strip_suffix("; nothing was written"))
            .unwrap_or_else(|| panic!("{text}"))
            .to_owned()
    }

    fn refused(path: &Path) -> String {
        rule(path, credentials_in(path))
    }

    /// The text of the credentials file `path`, which passes the rules.
    fn used(path: &Path) -> String {
        credentials_in(path).unwrap_or_else(|e| panic!("{e}"))
    }

    // Property (hostile; `key_file_rules` for the backup credentials, docs/spec/security.md#secrets "File rules"):
    // the credentials file is read under the file rules. A link is held to the file it names: a link to a file of mode
    // 0600 is used, a link to a file of mode 0644 is refused. Non-UTF-8 bytes, a device, a file of another uid (root's
    // /etc/passwd), a link to a FIFO (never opened: with no writer an open would never return) and a sparse file of
    // 1 GiB (at most 4097 bytes read) are refused. Each refusal is exit 2, names the file and the rule, and holds no byte
    // of the file. An empty file gives no text, which the target refuses: no line `<key id> <secret>`. Before the fix
    // the link to the 0644 file was used. Source of truth: the rules of the spec, the modes and types of the files made
    // here, and the owner that the kernel gives a new file. Not as root, which owns /etc/passwd.
    #[test]
    fn credentials_hostile_files() {
        let dir = folder("hostile");
        let link = |name: &str, target: &Path| {
            let path = dir.join(name);
            symlink(target, &path).unwrap();
            path
        };
        let good = file(&dir, "good", MARKED, 0o600);
        assert!(used(&link("to-good", &good)).as_bytes() == MARKED);
        let world = refused(&link("to-world", &file(&dir, "world", MARKED, 0o644)));
        assert!(world.starts_with("mode 0644: "), "{world}");
        let text = file(&dir, "not-text", b"key-id s3cret\xff\xfe\n", 0o600);
        assert_eq!(refused(&text), "not UTF-8 text");
        let null = Path::new("/dev/null");
        assert_eq!(refused(null), "a device, not a regular file");
        let uid = std::fs::metadata(&good).unwrap().uid();
        assert_ne!(uid, 0, "run the tests as a user that is not root");
        let passwd = Path::new("/etc/passwd");
        assert_eq!(std::fs::metadata(passwd).unwrap().uid(), 0);
        assert_eq!(
            refused(passwd),
            format!("owned by uid 0, not by uid {uid}, which runs bigbrotr")
        );
        let fifo = dir.join("fifo");
        mkfifo(&fifo);
        std::fs::set_permissions(&fifo, Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            refused(&link("to-fifo", &fifo)),
            "a FIFO, not a regular file"
        );
        let sparse = file(&dir, "sparse", b"", 0o600);
        std::fs::File::options()
            .write(true)
            .open(&sparse)
            .unwrap()
            .set_len(1 << 30)
            .unwrap();
        assert_eq!(refused(&sparse), "more than 4096 bytes");
        let empty = file(&dir, "empty", b"", 0o600);
        assert_eq!(used(&empty), "");
        let e = Target::parse("s3://bucket", || credentials_in(&empty))
            .err()
            .unwrap();
        assert_eq!(e.exit_code(), 2);
        assert!(e.to_string().contains("holds one line"), "{e}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // Property (restricted): a credentials file of mode 0000 is refused by its mode, and a file of mode 0600 in a
    // folder of mode 0000 with the error of the system, each with exit 2, the name of the file and no byte of it; with
    // the folder 0700 the file is used. Source of truth: docs/spec/security.md#secrets ("File rules") and the
    // permissions set here. Not as root, which may open any file.
    #[test]
    fn credentials_unreadable_files() {
        let dir = folder("closed");
        let path = file(&dir, "backup_credentials", MARKED, 0o000);
        let mode = refused(&path);
        assert!(mode.starts_with("mode 0000: "), "{mode}");
        std::fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        std::fs::set_permissions(&dir, Permissions::from_mode(0o000)).unwrap();
        let inside = credentials_in(&path);
        std::fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
        assert_eq!(rule(&path, inside), "Permission denied (os error 13)");
        assert!(used(&path).as_bytes() == MARKED);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Sets its flag when dropped, also when the reads of the test panic: the swapper then ends, and the scope returns.
    struct Stop<'a>(&'a AtomicBool);

    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    // Property (race): another thread puts, again and again, a file of mode 0600 and a group-readable file (0640) at
    // the path of the credentials file, each by the atomic rename of a hard link. Every read gives the text of the 0600
    // file, or a refusal: of the mode, or of a file replaced between the check of the path and the open. The bytes of
    // the 0640 file are never used; before the fix they were. The reads go on until 1,000 are done and both the 0600
    // file and the 0640 file were seen: no time decides it. Source of truth: the two files made here, and rename(2),
    // which replaces the path at once.
    #[test]
    fn credentials_swapped_while_read() {
        let dir = folder("swap");
        let right = b"key-id right-secret\n";
        let good = file(&dir, "good", right, 0o600);
        let bad = file(&dir, "bad", MARKED, 0o640);
        let path = dir.join("backup_credentials");
        std::fs::hard_link(&good, &path).unwrap();
        let done = AtomicBool::new(false);
        std::thread::scope(|s| {
            let swapper = s.spawn(|| {
                let next = dir.join("next");
                while !done.load(Ordering::Relaxed) {
                    for from in [&bad, &good] {
                        std::fs::hard_link(from, &next).unwrap();
                        std::fs::rename(&next, &path).unwrap();
                    }
                }
            });
            let _stop = Stop(&done);
            let (mut reads, mut used, mut mode) = (0, 0, 0);
            while reads < 1_000 || used == 0 || mode == 0 {
                assert!(!swapper.is_finished(), "the swapper ended");
                reads += 1;
                match credentials_in(&path) {
                    Ok(text) => {
                        assert!(
                            text.as_bytes() == right,
                            "the bytes of the 0640 file were used"
                        );
                        used += 1;
                    }
                    Err(e) => match rule(&path, Err(e)) {
                        r if r.starts_with("mode 0640: ") => mode += 1,
                        r => assert_eq!(r, "replaced while it was read"),
                    },
                }
            }
        });
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // Property (hostile and race; review of #1882, finding on #607): a FIFO with no writer, or a device, put in place
    // of the checked file after its type was read on the path is refused with exit 2 and the text that names the path,
    // and its open never waits: `read_checked` gets the facts of a regular file, as the path gave them before the
    // swap, while the FIFO, then the device, is at the path. The open sets O_NONBLOCK: the `flags:` line of
    // /proc/self/fdinfo of the opened file holds the bit 04000. Before the fix the open of the FIFO waited for a writer
    // with no bound; with the check of the opened file removed, the empty read of the FIFO, or of the device, is
    // copied. Source of truth: fifo(7) (an open for reading with O_NONBLOCK returns at once), proc(5) (`flags`, in
    // octal), and the files made here.
    #[test]
    fn fifo_after_the_check_is_refused_at_once() {
        let dir = folder("swapped");
        let right = b"[collect]\n";
        let regular = file(&dir, "bigbrotr.toml", right, 0o600);
        let checked = std::fs::metadata(&regular).unwrap();
        let opened = open_nonblocking(&regular).unwrap();
        let fdinfo =
            std::fs::read_to_string(format!("/proc/self/fdinfo/{}", opened.as_raw_fd())).unwrap();
        let flags = fdinfo
            .lines()
            .find_map(|line| line.strip_prefix("flags:"))
            .and_then(|octal| i32::from_str_radix(octal.trim(), 8).ok())
            .unwrap_or_else(|| panic!("no flags line: {fdinfo}"));
        assert_eq!(flags & O_NONBLOCK, O_NONBLOCK, "flags {flags:o}");
        drop(opened);
        assert!(read_checked(&regular, &checked).unwrap() == right);
        let fifo = dir.join("fifo");
        mkfifo(&fifo);
        for swapped in [fifo.as_path(), Path::new("/dev/null")] {
            let e = read_checked(swapped, &checked).unwrap_err();
            assert_eq!(e.exit_code(), 2, "{e}");
            let head = format!("{} is not a regular file: ", swapped.display());
            assert!(e.to_string().starts_with(&head), "{e}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // Property: a run takes the bytes of the two copies, and neither is left out: with one missing, a FIFO or a device
    // in its place, or no right to read it, the run is refused with exit 2, the path and the command that writes the
    // copy again. Hostile: a writer waits on the FIFO, and still waits after the refusal, so it was never opened.
    // Sources of truth: the bytes and the file types made here, and fifo(7): the open of a writer returns only once a
    // reader opens the FIFO.
    #[test]
    fn install_files_are_both_there() {
        let dir = folder("copies");
        let texts = [("bigbrotr.toml", &b"[collect]\n"[..]), ("env", b"X=1\n")];
        for (name, bytes) in texts {
            file(&dir, name, bytes, 0o600);
        }
        let read: Vec<_> = install_files(&dir)
            .unwrap()
            .into_iter()
            .map(|f| (f.name, f.bytes))
            .collect();
        assert_eq!(read, texts.map(|(name, bytes)| (name, bytes.to_vec())));

        let refused = |name: &str, why: &str| {
            let Err(Error::BackupRefused { reason, fix }) = install_files(&dir) else {
                panic!("{name} {why}: the run was not refused");
            };
            let head = format!("{} {why}: ", dir.join(name).display());
            assert!(reason.starts_with(&head), "{reason}");
            assert_eq!(fix, "bigbrotr config env");
        };
        for (name, bytes) in texts {
            let path = dir.join(name);
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
            refused(name, "cannot be read: permission denied");
            std::fs::remove_file(&path).unwrap();
            refused(name, "is missing");
            symlink("/dev/null", &path).unwrap();
            refused(name, "is not a regular file");
            std::fs::remove_file(&path).unwrap();
            mkfifo(&path);
            let writer = std::thread::spawn({
                let path = path.clone();
                move || std::fs::write(path, b"later")
            });
            refused(name, "is not a regular file");
            assert_eq!(
                std::fs::read(&path).unwrap(),
                b"later",
                "the writer still waits"
            );
            writer.join().unwrap().unwrap();
            std::fs::remove_file(&path).unwrap();
            file(&dir, name, bytes, 0o600);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // Property: one file system is found although a write between the two disk reads moved its free bytes, and two
    // file systems of different size are never one. Source of truth: the reads of system.disks measured on one file
    // system under a loop of inserts (equal totals, free bytes up to 624 KiB apart; docs/spec/deploy.md#backup).
    #[test]
    fn one_file_system_within_the_writes_of_a_read() {
        let total = 1_000_000_000_000;
        assert!(one_file_system(
            (total, 500_000_000_000),
            (total, 500_000_000_000)
        ));
        assert!(one_file_system(
            (total, 500_000_000_000),
            (total, 499_999_000_000)
        ));
        assert!(one_file_system(
            (total, 500_000_000_000),
            (total, 500_000_000_000 + SAME_FS_SLACK)
        ));
        assert!(!one_file_system(
            (total, 500_000_000_000),
            (total, 500_000_000_000 + SAME_FS_SLACK + 1)
        ));
        assert!(!one_file_system(
            (total, 500_000_000_000),
            (total + 4096, 500_000_000_000)
        ));
    }
}
